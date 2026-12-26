//! Replacing from quick project search.

use std::rc::Rc;

use gpui::{Context, Window};
use workspace::Workspace;

use crate::registry::SessionHandle;

/// Shows or hides the replacement field of the open session.
pub fn toggle(
    _workspace: &mut Workspace,
    _session: Rc<dyn SessionHandle>,
    _window: &mut Window,
    _cx: &mut Context<Workspace>,
) {
}

/// Replaces every match of the open session.
pub fn replace_all(
    _workspace: &mut Workspace,
    _session: Rc<dyn SessionHandle>,
    _window: &mut Window,
    _cx: &mut Context<Workspace>,
) {
}
