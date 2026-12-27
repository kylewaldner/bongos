//! The include and exclude patterns and the directory scope. Each closes the open session keeping
//! its state, asks in the style of the session, and opens it again with the answer; `C-g` opens
//! it again unchanged.

use std::rc::Rc;

use bongos_minibuffer::{Outcome, Session, Source};
use bongos_navigation_model::quick::{Mode, QuickQuery};
use gpui::{App, Context, Window};
use workspace::{MinibufferStyle, Workspace};

use crate::quick::matches::directories;
use crate::quick::session::{self, QuickSession};
use crate::registry::{self, SessionHandle};

/// The name the include and exclude prompts are routed by.
pub const PATTERN_HOST: &str = "project_search_pattern";
/// The name the directory prompt is routed by.
pub const DIRECTORY_HOST: &str = "project_search_directory";

#[derive(Clone, Copy)]
enum Pattern {
    Include,
    Exclude,
}

impl Pattern {
    fn prompt(self) -> &'static str {
        match self {
            Pattern::Include => "Include files: ",
            Pattern::Exclude => "Exclude files: ",
        }
    }

    fn mode(self, pattern: String) -> Mode {
        match self {
            Pattern::Include => Mode::Include(pattern),
            Pattern::Exclude => Mode::Exclude(pattern),
        }
    }

    fn current(self, query: &QuickQuery) -> String {
        match self {
            Pattern::Include => query.include.clone(),
            Pattern::Exclude => query.exclude.clone(),
        }
    }
}

/// Asks for an include pattern, then opens a session or sets it on the open one.
pub fn include(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    ask_or_open(Pattern::Include, workspace, window, cx)
}

/// Asks for an exclude pattern, then opens a session or sets it on the open one.
pub fn exclude(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    ask_or_open(Pattern::Exclude, workspace, window, cx)
}

/// Asks for the include pattern of the open session.
pub fn set_include(
    workspace: &mut Workspace,
    session: Rc<dyn SessionHandle>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    ask_session(Pattern::Include, workspace, &session, window, cx)
}

/// Asks for the exclude pattern of the open session.
pub fn set_exclude(
    workspace: &mut Workspace,
    session: Rc<dyn SessionHandle>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    ask_session(Pattern::Exclude, workspace, &session, window, cx)
}

/// Asks for the directory the open session is limited to.
pub fn scope_directory(
    workspace: &mut Workspace,
    session: Rc<dyn SessionHandle>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((query, style)) = close(&session, window, cx) else {
        return;
    };
    let reopen_query = query.clone();
    let this = cx.entity();
    let prompt = Session::completing_read(DIRECTORY_HOST, "Directory: ")
        .style(style)
        .no_history()
        .source(Source::Fixed(directories(workspace, cx)))
        .on_confirm({
            let this = this.clone();
            move |outcome, window, cx| {
                let mut query = query;
                if let Outcome::Candidate(value) = outcome {
                    if let Some(dir) = value.downcast_ref::<String>() {
                        query.dir = Some(dir.clone());
                    }
                }
                reopen(&this, query, window, cx);
            }
        })
        .on_cancel(move |window, cx| reopen(&this, reopen_query, window, cx));
    bongos_minibuffer::open(workspace, prompt, window, cx);
}

/// Sets `pattern` on the open session of the workspace after asking, or asks and opens a session
/// with it.
fn ask_or_open(
    pattern: Pattern,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(session) = registry::current(cx, cx.entity_id()) {
        if session.as_any().is::<QuickSession>() {
            ask_session(pattern, workspace, &session, window, cx);
            return;
        }
    }
    let this = cx.entity();
    let style = quick_style(cx);
    let prompt = pattern_prompt(pattern, "", style).on_confirm(move |outcome, window, cx| {
        let Outcome::Input(input) = outcome else {
            return;
        };
        let mode = pattern.mode(input.trim().to_string());
        this.update(cx, |workspace, cx| {
            session::open_with(vec![mode], workspace, window, cx);
        });
    });
    bongos_minibuffer::open(workspace, prompt, window, cx);
}

/// Closes the open session, asks for its `pattern` and opens it again.
fn ask_session(
    pattern: Pattern,
    workspace: &mut Workspace,
    session: &Rc<dyn SessionHandle>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((query, style)) = close(session, window, cx) else {
        return;
    };
    let this = cx.entity();
    let prompt = pattern_prompt(pattern, &pattern.current(&query), style)
        .on_confirm({
            let this = this.clone();
            let mut query = query.clone();
            move |outcome, window, cx| {
                if let Outcome::Input(input) = outcome {
                    query.set(pattern.mode(input.trim().to_string()));
                }
                reopen(&this, query, window, cx);
            }
        })
        .on_cancel(move |window, cx| reopen(&this, query, window, cx));
    bongos_minibuffer::open(workspace, prompt, window, cx);
}

fn pattern_prompt(pattern: Pattern, current: &str, style: MinibufferStyle) -> Session {
    Session::string(PATTERN_HOST, pattern.prompt())
        .style(style)
        .no_history()
        .initial_input(current)
        .select_initial_input()
}

/// The style a session opened now has.
fn quick_style(cx: &App) -> MinibufferStyle {
    use settings::Settings as _;
    crate::ProjectSearchQuickSettings::get_global(cx).quick_style
}

/// Closes the quick session `session`, and returns its state with the input it holds, and its
/// style. `None` when it is another kind of session.
fn close(
    session: &Rc<dyn SessionHandle>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Option<(QuickQuery, MinibufferStyle)> {
    let quick = session.as_any().downcast_ref::<QuickSession>()?;
    let mut query = quick.query();
    let handle = quick.handle();
    if let Some(handle) = &handle {
        if let Some(input) = handle.input(cx) {
            query.text = input;
        }
    }
    let style = quick.style();
    if let Some(handle) = handle {
        handle.close(window, cx);
    }
    Some((query, style))
}

fn reopen(this: &gpui::Entity<Workspace>, query: QuickQuery, window: &mut Window, cx: &mut App) {
    this.update(cx, |workspace, cx| {
        session::open_query(query, workspace, window, cx);
    });
}

#[cfg(test)]
#[path = "patterns_tests.rs"]
mod tests;
