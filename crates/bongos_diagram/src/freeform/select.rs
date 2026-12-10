//! The multi-selection of a freeform diagram: an ordered set of boxes and arrows with a primary. A stub: a later step fills this file, so `view.rs` and `freeform.rs` do not change.

use gpui::{AnyElement, App, Context, Div};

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
