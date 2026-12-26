//! The include and exclude patterns and the directory scope.

use std::rc::Rc;

use gpui::{Context, Window};
use workspace::Workspace;

use crate::registry::SessionHandle;

/// Asks for an include pattern, then opens a session or sets it on the open one.
pub fn include(_workspace: &mut Workspace, _window: &mut Window, _cx: &mut Context<Workspace>) {}

/// Asks for an exclude pattern, then opens a session or sets it on the open one.
pub fn exclude(_workspace: &mut Workspace, _window: &mut Window, _cx: &mut Context<Workspace>) {}

/// Asks for the include pattern of the open session.
pub fn set_include(
    _workspace: &mut Workspace,
    _session: Rc<dyn SessionHandle>,
    _window: &mut Window,
    _cx: &mut Context<Workspace>,
) {
}

/// Asks for the exclude pattern of the open session.
pub fn set_exclude(
    _workspace: &mut Workspace,
    _session: Rc<dyn SessionHandle>,
    _window: &mut Window,
    _cx: &mut Context<Workspace>,
) {
}

/// Asks for the directory the open session is limited to.
pub fn scope_directory(
    _workspace: &mut Workspace,
    _session: Rc<dyn SessionHandle>,
    _window: &mut Window,
    _cx: &mut Context<Workspace>,
) {
}
