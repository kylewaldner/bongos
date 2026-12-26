//! The regex, case and whole word modes and the open buffers scope.

use std::rc::Rc;

use gpui::{Context, Window};
use workspace::Workspace;

use crate::registry::SessionHandle;

/// Sets regex mode on the open session, or opens one with it.
pub fn regex(_workspace: &mut Workspace, _window: &mut Window, _cx: &mut Context<Workspace>) {}

/// Sets case sensitive mode on the open session, or opens one with it.
pub fn case_sensitive(
    _workspace: &mut Workspace,
    _window: &mut Window,
    _cx: &mut Context<Workspace>,
) {
}

/// Sets whole word mode on the open session, or opens one with it.
pub fn whole_word(_workspace: &mut Workspace, _window: &mut Window, _cx: &mut Context<Workspace>) {}

/// Switches regex mode of the open session.
pub fn toggle_regex(
    _workspace: &mut Workspace,
    _session: Rc<dyn SessionHandle>,
    _window: &mut Window,
    _cx: &mut Context<Workspace>,
) {
}

/// Switches case sensitivity of the open session.
pub fn toggle_case_sensitive(
    _workspace: &mut Workspace,
    _session: Rc<dyn SessionHandle>,
    _window: &mut Window,
    _cx: &mut Context<Workspace>,
) {
}

/// Switches whole word mode of the open session.
pub fn toggle_whole_word(
    _workspace: &mut Workspace,
    _session: Rc<dyn SessionHandle>,
    _window: &mut Window,
    _cx: &mut Context<Workspace>,
) {
}

/// Limits the open session to the open buffers, or lifts the limit.
pub fn scope_open_buffers(
    _workspace: &mut Workspace,
    _session: Rc<dyn SessionHandle>,
    _window: &mut Window,
    _cx: &mut Context<Workspace>,
) {
}
