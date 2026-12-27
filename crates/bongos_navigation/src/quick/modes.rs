//! The regex, case and whole word modes and the open buffers scope.

use std::rc::Rc;

use bongos_emacs::prefix_arg;
use bongos_navigation_model::quick::{Mode, QuickQuery};
use gpui::{Context, Window};
use workspace::Workspace;

use crate::quick::session::{self, QuickSession};
use crate::registry::{self, SessionHandle};

/// Opens a session; a prefix argument sets modes on it (C-u regex, C-u C-u case sensitive,
/// C-u C-u C-u both). Without one the session is plain.
pub fn open(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let value = prefix_arg::take(window, cx).map(|arg| arg.value());
    open_prefixed(value, workspace, window, cx);
}

/// Opens a session with the modes of the prefix argument `value`, or a plain one without it.
pub fn open_prefixed(
    value: Option<i32>,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let modes = value.map(QuickQuery::from_prefix).unwrap_or_default();
    session::open_with(modes, workspace, window, cx);
}

/// Sets regex mode on the open session, or opens one with it.
pub fn regex(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    set_or_open(Mode::Regex, workspace, window, cx);
}

/// Sets case sensitive mode on the open session, or opens one with it.
pub fn case_sensitive(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    set_or_open(Mode::CaseSensitive, workspace, window, cx);
}

/// Sets whole word mode on the open session, or opens one with it.
pub fn whole_word(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    set_or_open(Mode::WholeWord, workspace, window, cx);
}

fn set_or_open(
    mode: Mode,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let current = registry::current(cx, cx.entity_id());
    let open = current
        .as_ref()
        .and_then(|handle| handle.as_any().downcast_ref::<QuickSession>())
        .is_some_and(|session| session.handle().is_some());
    if open {
        change(current, window, cx, move |query| query.set(mode));
    } else {
        session::open_with(vec![mode], workspace, window, cx);
    }
}

/// Switches regex mode of the open session.
pub fn toggle_regex(
    _workspace: &mut Workspace,
    session: Rc<dyn SessionHandle>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    change(Some(session), window, cx, |query| query.toggle(Mode::Regex));
}

/// Switches case sensitivity of the open session.
pub fn toggle_case_sensitive(
    _workspace: &mut Workspace,
    session: Rc<dyn SessionHandle>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    change(Some(session), window, cx, |query| {
        query.toggle(Mode::CaseSensitive)
    });
}

/// Switches whole word mode of the open session.
pub fn toggle_whole_word(
    _workspace: &mut Workspace,
    session: Rc<dyn SessionHandle>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    change(Some(session), window, cx, |query| {
        query.toggle(Mode::WholeWord)
    });
}

/// Limits the open session to the open buffers, or lifts the limit.
pub fn scope_open_buffers(
    _workspace: &mut Workspace,
    session: Rc<dyn SessionHandle>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    change(Some(session), window, cx, |query| {
        query.open_buffers = !query.open_buffers
    });
}

/// Edits the query of the open session and searches again. The search reads the workspace, which
/// is being updated while an action runs, so it runs right after.
fn change(
    session: Option<Rc<dyn SessionHandle>>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    edit: impl FnOnce(&mut QuickQuery) + 'static,
) {
    let Some(session) = session else {
        return;
    };
    window.defer(cx, move |window, cx| {
        let Some(session) = session.as_any().downcast_ref::<QuickSession>() else {
            return;
        };
        let mut query = session.query();
        edit(&mut query);
        session.set_query(query, window, cx);
    });
}

#[cfg(test)]
#[path = "modes_tests.rs"]
mod tests;
