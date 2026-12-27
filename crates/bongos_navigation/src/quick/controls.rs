//! The clickable controls of the modal.

use gpui::{AnyElement, App, IntoElement as _, Window, div};

/// Builds the controls row of the modal. Empty until the controls exist.
pub fn controls(_window: &mut Window, _cx: &mut App) -> AnyElement {
    div().into_any_element()
}
