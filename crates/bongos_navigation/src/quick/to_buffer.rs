//! Quick to buffer: opens the results of the open session in a project search buffer.

use std::rc::Rc;

use bongos_minibuffer::HistoryStore;
use gpui::{App, Context, Window};
use search::ProjectSearchView;
use workspace::{MinibufferMessageKind, MinibufferRouting, Workspace};

use crate::quick::history;
use crate::quick::session::{HISTORY, QuickSession};
use crate::registry::SessionHandle;

/// What the echo area says when the input of the session is empty.
pub const NOTHING_TO_SEARCH: &str = "Nothing to search";

/// Hands the results of the open session over to a project search buffer, without searching
/// again. Empty text echoes [`NOTHING_TO_SEARCH`] and an invalid query opens nothing; the session
/// stays open in both cases.
pub fn to_buffer(
    workspace: &mut Workspace,
    session: Rc<dyn SessionHandle>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(session) = session.as_any().downcast_ref::<QuickSession>() else {
        return;
    };
    let query = session.query();
    if query.text.is_empty() {
        MinibufferRouting::message(
            window,
            cx,
            NOTHING_TO_SEARCH,
            MinibufferMessageKind::Message,
        );
        return;
    }
    // No hand-off means no search was started (an invalid query, whose status says why).
    let Some(handoff) = session
        .collector()
        .and_then(|collector| collector.take_handoff())
    else {
        return;
    };
    let kvp = HistoryStore::global(cx).kvp().clone();
    history::record(&kvp, &query, cx);
    // Closing is a cancel, which does not push the minibuffer ring.
    HistoryStore::global(cx).push(HISTORY, &query.text, cx);
    if let Some(handle) = session.handle() {
        handle.close(window, cx);
    }
    ProjectSearchView::adopt_results(workspace, handoff.into(), window, cx)
        .1
        .detach();
}

/// Runs when RET is pressed on the row that counts the matches past the row cap, which asks for
/// all of them to be opened in a buffer. The confirm has already ended the session and recorded
/// its query.
pub fn confirm_more(session: &QuickSession, window: &mut Window, cx: &mut App) {
    let Some(workspace) = Workspace::for_window(window, cx) else {
        return;
    };
    let Some(handoff) = session
        .collector()
        .and_then(|collector| collector.take_handoff())
    else {
        return;
    };
    workspace.update(cx, |workspace, cx| {
        ProjectSearchView::adopt_results(workspace, handoff.into(), window, cx)
            .1
            .detach();
    });
}

#[cfg(test)]
#[path = "to_buffer_tests.rs"]
mod tests;
