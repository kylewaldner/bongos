//! The tools of a freeform diagram: select, box, text, arrow, group and note. A tool is sticky: it
//! stays active after use until another is chosen or Esc (the diagram's clear-selection action)
//! goes back to select. Holding space pans with any tool.
//!
//! The group tool is the `Group` action's, which a later step may also use to group the selection;
//! for now it only activates the tool.

use gpui::{AnyElement, App, Context, Div, MouseDownEvent};

use crate::actions::{ArrowTool, BoxTool, Group, NoteTool, SelectTool, TextTool};
use crate::view::DiagramView;

/// A tool of the palette.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tool {
    #[default]
    Select,
    Box,
    Text,
    Arrow,
    Group,
    Note,
}

impl Tool {
    /// Every tool, in the order of the palette.
    pub const ALL: [Tool; 6] = [
        Tool::Select,
        Tool::Box,
        Tool::Text,
        Tool::Arrow,
        Tool::Group,
        Tool::Note,
    ];

    /// The name shown in the palette.
    pub fn label(self) -> &'static str {
        match self {
            Tool::Select => "Select",
            Tool::Box => "Box",
            Tool::Text => "Text",
            Tool::Arrow => "Arrow",
            Tool::Group => "Group",
            Tool::Note => "Note",
        }
    }
}

/// What every freeform tab keeps for this part.
#[derive(Default)]
pub struct State {
    active: Tool,
    space_held: bool,
}

/// Registers this part at start-up.
pub fn register(_cx: &mut App) {}

/// Adds this part's actions and listeners to the root `div` of a freeform tab.
pub fn bind(root: Div, cx: &Context<DiagramView>) -> Div {
    use gpui::InteractiveElement as _;
    root.on_action(cx.listener(|this, _: &SelectTool, _, cx| activate(this, Tool::Select, cx)))
        .on_action(cx.listener(|this, _: &BoxTool, _, cx| activate(this, Tool::Box, cx)))
        .on_action(cx.listener(|this, _: &TextTool, _, cx| activate(this, Tool::Text, cx)))
        .on_action(cx.listener(|this, _: &ArrowTool, _, cx| activate(this, Tool::Arrow, cx)))
        .on_action(cx.listener(|this, _: &Group, _, cx| activate(this, Tool::Group, cx)))
        .on_action(cx.listener(|this, _: &NoteTool, _, cx| activate(this, Tool::Note, cx)))
        .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
            if event.keystroke.key == "space" {
                set_space_held(this, true, cx);
            }
        }))
        .on_key_up(cx.listener(|this, event: &gpui::KeyUpEvent, _, cx| {
            if event.keystroke.key == "space" {
                set_space_held(this, false, cx);
            }
        }))
}

/// What this part adds to the paint of a freeform tab: nothing, the palette shows the tool.
pub fn overlay(_view: &DiagramView, _cx: &Context<DiagramView>) -> Option<AnyElement> {
    None
}

/// The active tool.
pub fn active(view: &DiagramView) -> Tool {
    view.freeform.tools.active
}

/// Makes `tool` the active tool.
pub fn activate(view: &mut DiagramView, tool: Tool, cx: &mut Context<DiagramView>) {
    if view.freeform.tools.active != tool {
        view.freeform.tools.active = tool;
        cx.notify();
    }
}

/// A tool was used. Tools are sticky, so nothing changes: the tool stays until Esc or `v`.
pub fn after_use(_view: &mut DiagramView, _cx: &mut Context<DiagramView>) {}

/// Esc: back to the select tool.
pub fn cancel(view: &mut DiagramView, cx: &mut Context<DiagramView>) {
    super::pointer::cancel(view, cx);
    activate(view, Tool::Select, cx);
}

/// Whether space is held down.
pub fn space_held(view: &DiagramView) -> bool {
    view.freeform.tools.space_held
}

fn set_space_held(view: &mut DiagramView, held: bool, cx: &mut Context<DiagramView>) {
    if view.freeform.tools.space_held != held {
        view.freeform.tools.space_held = held;
        cx.notify();
    }
}

/// A press of the left button while space is held starts a pan with any tool, the same drag that
/// pans on empty canvas; true when it did.
pub fn pan_with_space(
    view: &mut DiagramView,
    event: &MouseDownEvent,
    cx: &mut Context<DiagramView>,
) -> bool {
    if !space_held(view) {
        return false;
    }
    view.begin_pan(event.position, cx);
    true
}
