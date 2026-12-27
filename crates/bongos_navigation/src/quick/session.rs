//! The quick project search session: a completing read whose rows are the matches of
//! [`engine::search`] for the state of a [`QuickQuery`], previewed in the pane a confirm would
//! open in, and opened with the match selected.

use std::{
    any::Any,
    cell::{Cell, RefCell},
    rc::Rc,
};

use bongos_emacs::item_editor::item_editor;
use bongos_minibuffer::{
    HistoryStore, Outcome, Preview as SessionPreview, Session, SessionHandle, Source, Value,
};
use bongos_navigation_model::quick::{Mode, PromptStyle, QuickQuery};
use editor::Editor;
use futures::channel::mpsc;
use gpui::{App, AppContext as _, Context, Entity, WeakEntity, Window};
use settings::Settings as _;
use workspace::{MinibufferStyle, Pane, Workspace};

use crate::ProjectSearchQuickSettings;
use crate::quick::matches::{match_preview_target, open_buffers, open_match, seed};
use crate::preview::{Preview, PreviewSession};
use crate::quick::engine::{self, Collector, EngineRequest, QuickRow, QuickStatus};
use crate::quick::{controls, history, replace, to_buffer};
use crate::registry;
use crate::target;

/// The name the session is routed by (`minibuffer.enabled_for`).
pub const HOST: &str = "project_search_quick";
/// The key context of the session, under `Minibuffer`.
pub const KEY_CONTEXT: &str = "ProjectSearchQuick";
/// The name of the history of the input.
pub const HISTORY: &str = "project-search-quick";

/// One open quick project search session.
pub struct QuickSession {
    workspace: WeakEntity<Workspace>,
    /// The editor that was active when the session opened: a confirm pushes its mark and its
    /// place on the goto stack.
    origin: Option<WeakEntity<Editor>>,
    /// Where the session opened, read from `project_search.quick_style` when it opened.
    style: MinibufferStyle,
    /// What the input held when the session opened.
    seed: String,
    state: RefCell<QuickQuery>,
    /// The collector of the latest pass.
    collector: RefCell<Option<Rc<Collector>>>,
    /// Whether the search of the current query has ended, so its rows are all there.
    settled: Cell<bool>,
    /// Whether the session is in replace mode: RET asks for a replacement of every match.
    replace: Cell<bool>,
    /// Made at the first preview: the workspace cannot be read while it opens the session.
    preview: RefCell<Option<Entity<PreviewSession>>>,
    /// The open session; taken when it ends.
    handle: RefCell<Option<SessionHandle>>,
}

impl registry::SessionHandle for QuickSession {
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl QuickSession {
    /// The state the searches run with.
    pub fn query(&self) -> QuickQuery {
        self.state.borrow().clone()
    }

    /// Replaces the state, shows it in the prompt and searches again.
    pub fn set_query(&self, query: QuickQuery, window: &mut Window, cx: &mut App) {
        let text = query.text.clone();
        let prompt = self.prompt_for(&query);
        self.state.replace(query);
        let Some(handle) = self.handle() else {
            return;
        };
        handle.set_prompt(prompt, window, cx);
        if handle.input(cx).as_deref() == Some(text.as_str()) {
            handle.refresh(window, cx);
        } else {
            handle.set_input(&text, window, cx);
        }
    }

    /// The collector of the latest pass, which holds the matches it found.
    pub fn collector(&self) -> Option<Rc<Collector>> {
        self.collector.borrow().clone()
    }

    /// The style the session opened in.
    pub fn style(&self) -> MinibufferStyle {
        self.style
    }

    /// The input the session opened with.
    pub fn seed(&self) -> &str {
        &self.seed
    }

    /// The open session, until it ends.
    pub fn handle(&self) -> Option<SessionHandle> {
        self.handle.borrow().clone()
    }

    /// The preview session, once a row was previewed.
    pub fn preview(&self) -> Option<Entity<PreviewSession>> {
        self.preview.borrow().clone()
    }

    /// Whether the search of the current query has ended (or never started), so a session without
    /// a row has no match.
    pub fn settled(&self) -> bool {
        self.settled.get()
    }

    /// Whether the session is in replace mode.
    pub fn replace_mode(&self) -> bool {
        self.replace.get()
    }

    /// Switches replace mode and shows it in the prompt.
    pub fn set_replace_mode(&self, replace: bool, window: &mut Window, cx: &mut App) {
        self.replace.set(replace);
        if let Some(handle) = self.handle() {
            handle.set_prompt(self.prompt_for(&self.state.borrow()), window, cx);
        }
    }

    /// The prompt of `query`, with the replace mark before the colon in replace mode.
    fn prompt_for(&self, query: &QuickQuery) -> String {
        let prompt = query.prompt(self.prompt_style());
        if !self.replace.get() {
            return prompt;
        }
        match prompt.strip_suffix(": ") {
            Some(head) => format!("{head} {}: ", replace::PROMPT_MARK),
            None => format!("{prompt} {}", replace::PROMPT_MARK),
        }
    }

    fn prompt_style(&self) -> PromptStyle {
        match self.style {
            MinibufferStyle::Minibuffer => PromptStyle::Minibuffer,
            MinibufferStyle::Modal => PromptStyle::Modal,
        }
    }

    fn preview_session(&self, cx: &mut App) -> Option<Entity<PreviewSession>> {
        if let Some(preview) = self.preview() {
            return Some(preview);
        }
        let workspace = self.workspace.upgrade()?;
        let preview = cx.new(|cx| PreviewSession::new(&workspace, cx));
        self.preview.replace(Some(preview.clone()));
        Some(preview)
    }

    fn set_status(&self, status: QuickStatus, cx: &mut App) {
        self.settled.set(!matches!(status, QuickStatus::Searching));
        if let Some(handle) = self.handle() {
            handle.set_status(status.label(), cx);
        }
    }

    fn on_preview(self: &Rc<Self>, event: SessionPreview, window: &mut Window, cx: &mut App) {
        let preview = match event {
            SessionPreview::Highlight(value) => self
                .preview_target(&value, cx)
                .map_or(Preview::NoCandidate, Preview::Highlight),
            SessionPreview::NoCandidate => Preview::NoCandidate,
            SessionPreview::Confirmed => {
                self.end(cx);
                Preview::Confirmed
            }
            SessionPreview::Cancelled => {
                self.end(cx);
                Preview::Cancelled
            }
        };
        let session = match preview {
            Preview::Highlight(_) => self.preview_session(cx),
            _ => self.preview(),
        };
        if let Some(session) = session {
            session.update(cx, |session, cx| session.update(preview, window, cx));
        }
    }

    fn preview_target(&self, value: &Value, cx: &App) -> Option<crate::preview::PreviewTarget> {
        let QuickRow::Match { buffer, range, .. } = value.downcast_ref::<QuickRow>()? else {
            return None;
        };
        let workspace = self.workspace.upgrade()?;
        match_preview_target(&workspace, buffer, range, cx)
    }

    /// Forgets the session: it is no longer the workspace's open one.
    fn end(self: &Rc<Self>, cx: &mut App) {
        self.handle.borrow_mut().take();
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let id = workspace.entity_id();
        let is_current = registry::current(cx, id)
            .is_some_and(|current| std::ptr::addr_eq(Rc::as_ptr(&current), Rc::as_ptr(self)));
        if is_current {
            registry::unregister(cx, id);
        }
    }

    /// Opens the match of `value` in `pane`, or in the default pane when `None`. Any other row
    /// opens nothing.
    fn open_row(
        &self,
        value: Value,
        pane: Option<Entity<Pane>>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(QuickRow::Match { buffer, range, .. }) = value.downcast_ref::<QuickRow>() else {
            return;
        };
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        open_match(
            self.origin.as_ref(),
            &workspace,
            buffer,
            range,
            pane,
            window,
            cx,
        );
    }
}

/// Opens a session with the plain state plus `modes`, seeded from the active editor's region,
/// else the word at its cursor, else nothing.
pub fn open_with(
    modes: Vec<Mode>,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Rc<QuickSession> {
    let editor = workspace
        .active_item(cx)
        .and_then(|item| item_editor(item.as_ref(), cx));
    let mut query = QuickQuery::plain();
    for mode in modes {
        query.set(mode);
    }
    query.text = seed(editor.as_ref(), window, cx);
    open_query(query, workspace, window, cx)
}

/// Opens a session on `query`, whose text is the input.
pub fn open_query(
    query: QuickQuery,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Rc<QuickSession> {
    let editor = workspace
        .active_item(cx)
        .and_then(|item| item_editor(item.as_ref(), cx));
    let style = ProjectSearchQuickSettings::get_global(cx).quick_style;
    let this = cx.entity();
    let seed = query.text.clone();
    let session = Rc::new(QuickSession {
        workspace: this.downgrade(),
        origin: editor.as_ref().map(Entity::downgrade),
        style,
        seed: seed.clone(),
        state: RefCell::new(query),
        collector: RefCell::new(None),
        settled: Cell::new(false),
        replace: Cell::new(false),
        preview: RefCell::new(None),
        handle: RefCell::new(None),
    });
    let prompt = session.prompt_for(&session.state.borrow());

    let project = workspace.project().clone();
    let source = {
        let session = Rc::downgrade(&session);
        move |text: String, cancel, cx: &mut App| {
            let Some(session) = session.upgrade() else {
                return mpsc::channel(1).1;
            };
            // A new search starts: its rows are not all there until it reports its end.
            session.settled.set(false);
            let query = {
                let mut state = session.state.borrow_mut();
                state.text = text;
                state.clone()
            };
            let buffers = match session.workspace.upgrade() {
                Some(workspace) if query.open_buffers => open_buffers(workspace.read(cx), cx),
                _ => Vec::new(),
            };
            let (rows, collector) = engine::search(
                &project,
                EngineRequest::from_query(&query, buffers),
                cancel,
                {
                    let session = Rc::downgrade(&session);
                    move |status, cx| {
                        if let Some(session) = session.upgrade() {
                            session.set_status(status, cx);
                        }
                    }
                },
                cx,
            );
            session.collector.replace(Some(collector));
            rows
        }
    };
    let built = Session::completing_read(HOST, prompt)
        .style(style)
        .history(HISTORY)
        .key_context(KEY_CONTEXT)
        .source(Source::Dynamic(Box::new(source)))
        .initial_input(seed)
        .select_initial_input()
        .dialog_controls(controls::controls(Rc::downgrade(&session)))
        .on_input({
            let session = Rc::downgrade(&session);
            move |text, _, _, _| {
                if let Some(session) = session.upgrade() {
                    session.state.borrow_mut().text = text.to_string();
                }
            }
        })
        .on_history_entry({
            let session = Rc::downgrade(&session);
            move |entry, _, window, cx| {
                if let Some(session) = session.upgrade() {
                    history::on_entry(&session, entry, window, cx);
                }
            }
        })
        .on_preview({
            let session = session.clone();
            move |event, window, cx| session.on_preview(event, window, cx)
        })
        .on_confirm({
            let session = session.clone();
            move |outcome, window, cx| {
                let kvp = HistoryStore::global(cx).kvp().clone();
                history::record(&kvp, &session.query(), cx);
                if session.replace_mode() {
                    replace::confirm(&session, window, cx);
                } else if let Outcome::Candidate(value) = outcome {
                    if matches!(
                        value.downcast_ref::<QuickRow>(),
                        Some(QuickRow::More { .. })
                    ) {
                        to_buffer::confirm_more(&session, window, cx);
                    } else {
                        session.open_row(value, None, window, cx);
                    }
                }
            }
        });
    let built = target::add_pane_choices(built, this.downgrade(), {
        let session = session.clone();
        move |value, pane, window, cx| session.open_row(value, Some(pane), window, cx)
    });
    let handle = bongos_minibuffer::open(workspace, built, window, cx);
    session.handle.replace(Some(handle));
    registry::register(cx, this.entity_id(), session.clone());
    session
}

/// Opens a quick project search session.
pub fn open(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    open_with(Vec::new(), workspace, window, cx);
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
