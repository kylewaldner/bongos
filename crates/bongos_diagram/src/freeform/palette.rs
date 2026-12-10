//! The tool palette of a freeform diagram: a column of buttons down the left edge, one per tool,
//! with the active tool marked. `diagram.palette` says whether it shows at first; the toggle
//! action flips it per tab. The tool actions work with it hidden.

use gpui::{
    AnyElement, App, Context, Div, InteractiveElement as _, IntoElement as _, MouseButton,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, div, px,
};
use settings::Settings as _;
use theme::ActiveTheme as _;

use super::tools::{self, Tool};
use crate::DiagramSettings;
use crate::actions::TogglePalette;
use crate::view::DiagramView;

/// What every freeform tab keeps for this part.
#[derive(Default)]
pub struct State {
    /// Set by the toggle; until then the setting decides.
    visible: Option<bool>,
}

/// Registers this part at start-up.
pub fn register(_cx: &mut App) {}

/// Adds this part's actions and listeners to the root `div` of a freeform tab.
pub fn bind(root: Div, cx: &Context<DiagramView>) -> Div {
    root.on_action(cx.listener(|this, _: &TogglePalette, _, cx| toggle(this, cx)))
}

/// Whether the palette shows.
pub fn visible(view: &DiagramView, cx: &App) -> bool {
    view.freeform
        .palette
        .visible
        .unwrap_or_else(|| DiagramSettings::get_global(cx).palette)
}

/// Shows the palette when hidden and hides it when shown.
pub fn toggle(view: &mut DiagramView, cx: &mut Context<DiagramView>) {
    let shown = visible(view, cx);
    view.freeform.palette.visible = Some(!shown);
    cx.notify();
}

/// Each tool of the palette, with whether it is the active one.
pub fn entries(view: &DiagramView) -> Vec<(Tool, bool)> {
    let active = tools::active(view);
    Tool::ALL
        .into_iter()
        .map(|tool| (tool, tool == active))
        .collect()
}

/// What this part adds to the paint of a freeform tab: the palette, when it shows.
pub fn overlay(view: &DiagramView, cx: &Context<DiagramView>) -> Option<AnyElement> {
    if !visible(view, cx) {
        return None;
    }
    let colors = cx.theme().colors();
    let buttons = entries(view).into_iter().map(|(tool, active)| {
        div()
            .id(("freeform-tool", tool as usize))
            .px_2()
            .py_1()
            .cursor_pointer()
            .text_sm()
            .text_color(colors.text)
            .bg(if active {
                colors.element_selected
            } else {
                colors.element_background
            })
            .child(tool.label())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, _, cx| tools::activate(this, tool, cx)))
    });
    Some(
        div()
            .absolute()
            .top(px(8.0))
            .left(px(8.0))
            .flex()
            .flex_col()
            .gap_1()
            .children(buttons)
            .into_any_element(),
    )
}
