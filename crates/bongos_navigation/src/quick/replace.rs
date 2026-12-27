//! Replacing from quick project search. `M-%` marks the prompt `[replace]`; RET then asks for the
//! replacement, hands the session's matches over to a project search item without searching
//! again and, once every handed match is in the item, starts a query replace over the whole
//! results multibuffer, asking at each match. `C-c C-r` asks for the replacement and then how many
//! matches in how many files it is about to replace, and replaces them all on `y`. The matches
//! are found again on the results as they are when the replace starts, so a file edited meanwhile
//! is replaced as it is now. The edits are the query replace's own: one undo step per buffer,
//! buffers left modified and unsaved. An item closed before it holds every match, or a new search
//! in it, starts no replace. The code that starts the replace is shared with find in files.

use std::rc::Rc;

use bongos_isearch_model::CaseMode as SearchCase;
use bongos_minibuffer::{HistoryStore, Outcome, Session};
use bongos_navigation_model::quick::QuickQuery;
use bongos_query_replace::prompts::to_history;
use bongos_query_replace::starters::{ScopedReplace, start_in_scope};
use editor::{Editor, MultiBufferOffset, SelectionEffects};
use gpui::{App, Context, Entity, Focusable as _, Window};
use search::ProjectSearchView;
use search::project_search::ProjectSearch;
use workspace::Workspace;

use crate::quick::engine::{Collector, Handoff};
use crate::quick::history;
use crate::quick::session::{HISTORY, HOST, QuickSession};
use crate::registry::SessionHandle;

/// The mark replace mode adds to the prompt, after the flags.
pub const PROMPT_MARK: &str = "[replace]";
/// The message when there is no match to replace.
pub const NOTHING_TO_REPLACE: &str = "Nothing to replace";

/// The prompt that asks for the replacement of `text`.
pub fn replacement_prompt(text: &str) -> String {
    format!("Replace {text} with: ")
}

/// The question `C-c C-r` asks before it replaces every match.
pub fn count_prompt(matches: usize, files: usize) -> String {
    let matches_word = if matches == 1 { "match" } else { "matches" };
    let files_word = if files == 1 { "file" } else { "files" };
    format!("Replace {matches} {matches_word} in {files} {files_word}? ")
}

/// What a replace over a results multibuffer looks for and puts in its place.
pub(crate) struct Job {
    pub from: String,
    pub regexp: bool,
    /// Whether the search that listed the matches was case sensitive.
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub to: String,
    /// The name the count question is routed by.
    pub host: &'static str,
}

/// Shows or hides replace mode of the open session.
pub fn toggle(
    _workspace: &mut Workspace,
    session: Rc<dyn SessionHandle>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(session) = session.as_any().downcast_ref::<QuickSession>() else {
        return;
    };
    session.set_replace_mode(!session.replace_mode(), window, cx);
}

/// Asks for a replacement and how many matches it replaces, then replaces every match. Empty text
/// or no match echoes [`NOTHING_TO_REPLACE`]; an invalid query asks nothing and the session stays.
pub fn replace_all(
    workspace: &mut Workspace,
    session: Rc<dyn SessionHandle>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(session) = session.as_any().downcast_ref::<QuickSession>() else {
        return;
    };
    let query = session.query();
    let collector = session.collector();
    if collector.as_ref().is_some_and(|c| c.query().is_none()) && !query.text.is_empty() {
        return;
    }
    if !has_matches(&query, collector.as_deref()) {
        bongos_minibuffer::message(window, cx, NOTHING_TO_REPLACE);
        return;
    }
    // Taken before the session closes: closing stops a search that still runs.
    let Some(handoff) = collector.and_then(|collector| collector.take_handoff()) else {
        bongos_minibuffer::message(window, cx, NOTHING_TO_REPLACE);
        return;
    };
    let kvp = HistoryStore::global(cx).kvp().clone();
    history::record(&kvp, &query, cx);
    // Closing is a cancel, which does not push the minibuffer ring.
    HistoryStore::global(cx).push(HISTORY, &query.text, cx);
    if let Some(handle) = session.handle() {
        handle.close(window, cx);
    }
    ask(query, handoff, true, workspace, window, cx);
}

/// Runs when RET is pressed in replace mode. The confirm has already ended the session and
/// recorded its query.
pub fn confirm(session: &QuickSession, window: &mut Window, cx: &mut App) {
    let Some(workspace) = Workspace::for_window(window, cx) else {
        return;
    };
    let query = session.query();
    let collector = session.collector();
    if !has_matches(&query, collector.as_deref()) {
        bongos_minibuffer::message(window, cx, NOTHING_TO_REPLACE);
        return;
    }
    // Taken now, while the pass still runs: ending the session stops it.
    let Some(handoff) = collector.and_then(|collector| collector.take_handoff()) else {
        bongos_minibuffer::message(window, cx, NOTHING_TO_REPLACE);
        return;
    };
    workspace.update(cx, |workspace, cx| {
        ask(query, handoff, false, workspace, window, cx)
    });
}

/// Whether there can be a match: text, and no ended search without one.
fn has_matches(query: &QuickQuery, collector: Option<&Collector>) -> bool {
    !query.text.is_empty()
        && collector.is_some_and(|c| c.match_count() > 0 || !c.has_ended())
        && collector.is_some_and(|c| c.query().is_some())
}

/// Asks for the replacement of `query`, then adopts the matches of `handoff` and replaces; `all`
/// replaces every match after a confirmation, else the decision view asks at each one. Cancelling
/// the prompt drops the hand-off, which stops the search it still holds.
fn ask(
    query: QuickQuery,
    handoff: Handoff,
    all: bool,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let weak = cx.entity().downgrade();
    let session = Session::string(HOST, replacement_prompt(&query.text))
        .history(to_history(query.regex))
        .on_confirm(move |outcome, window, cx| {
            let Outcome::Input(to) = outcome else {
                return;
            };
            let Some(workspace) = weak.upgrade() else {
                return;
            };
            workspace.update(cx, |workspace, cx| {
                hand_over_and_replace(query, handoff, to, all, workspace, window, cx)
            });
        });
    bongos_minibuffer::open(workspace, session, window, cx);
}

/// Hands the matches over without searching again and, once the item holds every one, replaces.
fn hand_over_and_replace(
    query: QuickQuery,
    handoff: Handoff,
    to: String,
    all: bool,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let adopted = ProjectSearchView::adopt_results(workspace, handoff.into(), window, cx).1;
    let job = Job {
        from: query.text.clone(),
        regexp: query.regex,
        case_sensitive: query.case_for_search(),
        whole_word: query.whole_word,
        to,
        host: HOST,
    };
    cx.spawn_in(window, async move |workspace, cx| {
        // `None`: the item was closed, or searched anew, before it held every match.
        let Some(search) = adopted.await else {
            return;
        };
        cx.update(|window, cx| {
            if let Some(workspace) = workspace.upgrade() {
                ended(&workspace, &search, job, all, window, cx);
            }
        })
        .ok();
    })
    .detach();
}

/// The results are all in: asks at each match, or asks once and replaces them all.
pub(crate) fn ended(
    workspace: &Entity<Workspace>,
    search: &Entity<ProjectSearch>,
    job: Job,
    all: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(editor) = results_editor(workspace, search, cx) else {
        return;
    };
    let (matches, files) = {
        let search = search.read(cx);
        (
            search.match_ranges.len(),
            search.excerpts.read(cx).all_buffers().len(),
        )
    };
    if matches == 0 {
        bongos_minibuffer::message(window, cx, NOTHING_TO_REPLACE);
        return;
    }
    if !all {
        start(&editor, &job, true, window, cx);
        return;
    }
    let editor = editor.downgrade();
    let host = job.host;
    workspace.update(cx, |workspace, cx| {
        bongos_minibuffer::yes_or_no(
            workspace,
            host,
            count_prompt(matches, files),
            false,
            move |yes, window, cx| {
                if yes && let Some(editor) = editor.upgrade() {
                    start(&editor, &job, false, window, cx);
                }
            },
            window,
            cx,
        )
    });
}

/// The results editor of the project search item that shows `search`.
fn results_editor(
    workspace: &Entity<Workspace>,
    search: &Entity<ProjectSearch>,
    cx: &App,
) -> Option<Entity<Editor>> {
    let excerpts = &search.read(cx).excerpts;
    workspace
        .read(cx)
        .items_of_type::<ProjectSearchView>(cx)
        .map(|view| view.read(cx).results_editor().clone())
        .find(|editor| editor.read(cx).buffer() == excerpts)
}

/// Selects the whole results multibuffer and starts the replace in it, on its text as it is now.
fn start(editor: &Entity<Editor>, job: &Job, interactive: bool, window: &mut Window, cx: &mut App) {
    let scope = {
        let snapshot = editor.read(cx).buffer().read(cx).snapshot(cx);
        snapshot.anchor_before(MultiBufferOffset(0))..snapshot.anchor_after(snapshot.len())
    };
    window.focus(&editor.focus_handle(cx), cx);
    editor.update(cx, |editor, cx| {
        editor.change_selections(SelectionEffects::no_scroll(), window, cx, |selections| {
            selections.select_anchor_ranges([scope.clone()])
        })
    });
    // Smart case decided as the search decided it, so the replace finds the matches it listed.
    let case = if job.case_sensitive {
        SearchCase::Sensitive
    } else {
        SearchCase::Insensitive
    };
    start_in_scope(
        editor,
        ScopedReplace {
            from: job.from.clone(),
            regexp: job.regexp,
            case,
            whole_word: job.whole_word,
            scope,
            to: job.to.clone(),
            interactive,
        },
        window,
        cx,
    );
}

#[cfg(test)]
#[path = "replace_tests.rs"]
mod tests;
