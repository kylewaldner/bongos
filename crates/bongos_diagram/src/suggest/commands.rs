//! `diagram: toggle suggestions`: turns the suggestions of the diagram shown off, or on again
//! (which also ends a pause for suggestions not being accepted). The diagram tab handles it while it
//! has focus; the switch is kept per diagram, see [`super::schedule`].

use gpui::Context;

use super::schedule;
use crate::view::DiagramView;

/// What the tab says after suggestions were turned on.
pub const ON_NOTICE: &str = "Suggestions are on for this diagram";
/// What the tab says after suggestions were turned off.
pub const OFF_NOTICE: &str = "Suggestions are off for this diagram";

/// Toggles the suggestions of the diagram of `view`: off when they are on, else on. A paused
/// diagram counts as off, so the toggle turns it on and ends the pause. Returns whether they are on.
pub fn toggle(view: &mut DiagramView, cx: &mut Context<DiagramView>) -> bool {
    let on = !schedule::is_on(view, cx) || schedule::is_paused(view, cx);
    schedule::set_on(view, on, cx);
    view.notice = Some(if on { ON_NOTICE } else { OFF_NOTICE }.to_string());
    cx.notify();
    on
}
