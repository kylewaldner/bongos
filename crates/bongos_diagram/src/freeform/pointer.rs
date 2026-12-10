//! Pointer gestures of a freeform diagram, dispatched on the active tool through
//! [`ToolGesture`](super::ToolGesture). A stub: a later step fills this file. Each function says
//! whether the freeform mode took the event; false leaves it to the review canvas.

use gpui::{AnyElement, App, Context, Div, MouseDownEvent, MouseMoveEvent, MouseUpEvent};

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

/// A press of the left button; true when the active tool took it.
pub fn press(
    _view: &mut DiagramView,
    _event: &MouseDownEvent,
    _cx: &mut Context<DiagramView>,
) -> bool {
    false
}

/// The pointer moved; true when a gesture is going on and took it.
pub fn drag(
    _view: &mut DiagramView,
    _event: &MouseMoveEvent,
    _cx: &mut Context<DiagramView>,
) -> bool {
    false
}

/// The button was released; true when a gesture was going on and took it.
pub fn release(
    _view: &mut DiagramView,
    _event: &MouseUpEvent,
    _cx: &mut Context<DiagramView>,
) -> bool {
    false
}
