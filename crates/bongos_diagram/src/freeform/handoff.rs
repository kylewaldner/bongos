//! Send to chat for a sketch: the prompt and the chat pick. A stub: a later step fills this file.

use gpui::{AnyElement, App, Context, Div, Window};
use workspace::Workspace;

use crate::store::ActiveDiagram;
use crate::view::DiagramView;

/// What every freeform tab keeps for this part.
#[derive(Default)]
pub struct State;

/// Registers this part at start-up.
pub fn register(_cx: &mut App) {}

/// Adds this part's actions and listeners to the root `div` of a freeform tab.
pub fn bind(root: Div, _cx: &Context<DiagramView>) -> Div {
    root
}

/// What this part adds to the paint of a freeform tab.
pub fn overlay(_view: &DiagramView, _cx: &Context<DiagramView>) -> Option<AnyElement> {
    None
}

/// `diagram: send to chat` on the freeform diagram `active`. True when this part took the send;
/// false leaves it to the send of review diagrams.
pub fn send(
    _workspace: &mut Workspace,
    _active: &ActiveDiagram,
    _window: &mut Window,
    _cx: &mut Context<Workspace>,
) -> bool {
    false
}
