//! Quick to buffer: opens the results of the open session in a project search buffer.

use std::rc::Rc;

use gpui::{Context, Window};
use workspace::Workspace;

use crate::registry::SessionHandle;

/// Hands the results of the open session over to a project search buffer.
pub fn to_buffer(
    _workspace: &mut Workspace,
    _session: Rc<dyn SessionHandle>,
    _window: &mut Window,
    _cx: &mut Context<Workspace>,
) {
}
