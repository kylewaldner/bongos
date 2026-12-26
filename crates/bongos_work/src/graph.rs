//! Seams for reading the Work view from another crate: the lines of a group drawn as a graph, the
//! drawing of one line, and what RET does on a task.

use gpui::{
    AnyElement, App, ClickEvent, ElementId, Entity, InteractiveElement as _, IntoElement as _,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div,
};
use ui::{
    Clickable as _, Color, Label, LabelCommon as _, LabelSize, ListItem, ListItemSpacing, Tooltip,
    h_flex, prelude::*,
};
use workspace::Workspace;

use crate::focus::focus_task;
use crate::panel::{detail_text, title_row};
use crate::view::{self, Inputs, Key, Level, Line, LineKind};

/// The level of the group `top_id` drawn as a graph: what the Work panel shows after drilling
/// into the group with the graph view on. `inputs.graph` is ignored (it is taken as true).
pub fn level_lines(top_id: &str, inputs: &Inputs) -> Level {
    let inputs = Inputs {
        graph: true,
        ..*inputs
    };
    view::build(&[Key::Task(top_id.to_string())], &inputs)
}

/// What RET does on the task `id`: switches the window to it, like `task: focus`. Deferred by
/// the caller when the workspace may be busy.
pub fn activate_task(id: &str, workspace: &Entity<Workspace>, window: &mut Window, cx: &mut App) {
    workspace.update(cx, |workspace, cx| focus_task(id, workspace, window, cx));
}

/// One line of a level as a list row. `on_click` is the row's click handler, none for a line with
/// no key.
pub fn render_line(
    index: usize,
    line: &Line,
    selected: bool,
    graph: bool,
    on_click: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>>,
    cx: &mut App,
) -> AnyElement {
    let id = ElementId::NamedInteger("work-line".into(), index as u64);
    let title_color = if line.faded {
        Color::Disabled
    } else {
        Color::Default
    };
    let quiet_color = if line.faded {
        Color::Disabled
    } else {
        Color::Muted
    };
    let content = match line.kind {
        LineKind::Title if graph => div()
            .w_full()
            .child(
                Label::new(line.text.clone())
                    .size(LabelSize::Small)
                    .buffer_font(cx)
                    .color(title_color),
            )
            .into_any_element(),
        LineKind::Title => title_row(index, line, selected, quiet_color, cx),
        LineKind::Detail => h_flex()
            .pl_3()
            .w_full()
            .min_h(LIST_ROW_HEIGHT)
            .child(detail_text(line, quiet_color))
            .into_any_element(),
        LineKind::Graph => div()
            .w_full()
            .child(
                Label::new(line.text.clone())
                    .size(LabelSize::Small)
                    .buffer_font(cx)
                    .color(quiet_color),
            )
            .into_any_element(),
        LineKind::Edge => div()
            .pl_2()
            .w_full()
            .child(
                Label::new(line.text.clone())
                    .size(LabelSize::XSmall)
                    .color(Color::Muted)
                    .italic()
                    .truncate(),
            )
            .into_any_element(),
        LineKind::Extra => {
            let label = Label::new(line.text.clone())
                .size(LabelSize::Small)
                .truncate();
            let element = div().pl_6().w_full().child(label);
            match line.full.clone() {
                Some(full) => element
                    .id(ElementId::NamedInteger("work-full".into(), index as u64))
                    .tooltip(Tooltip::text(full))
                    .into_any_element(),
                None => element.into_any_element(),
            }
        }
    };
    let item = ListItem::new(id)
        .inset(true)
        .spacing(ListItemSpacing::Dense)
        .toggle_state(selected)
        .child(content);
    match on_click {
        Some(on_click) => item
            .on_click(move |event, window, cx| on_click(event, window, cx))
            .into_any_element(),
        None => item.into_any_element(),
    }
}
