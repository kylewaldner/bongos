//! Quick to buffer: opens the results of the open session in a project search buffer.

use std::rc::Rc;

use gpui::{App, Context, Window};
use workspace::Workspace;

use crate::quick::session::QuickSession;
use crate::registry::SessionHandle;

/// Hands the results of the open session over to a project search buffer.
pub fn to_buffer(
    _workspace: &mut Workspace,
    _session: Rc<dyn SessionHandle>,
    _window: &mut Window,
    _cx: &mut Context<Workspace>,
) {
}

/// Runs when RET is pressed on the row that counts the matches past the row cap, which asks for
/// all of them to be opened in a buffer. Does nothing yet.
pub fn confirm_more(_session: &QuickSession, _window: &mut Window, _cx: &mut App) {}
