//! Arranging boxes of a freeform diagram: align, distribute, auto-layout, the snap toggle and
//! resizing from the keyboard. Each command that changes boxes is one step of the history, through
//! [`commit`](super::commit::commit), as a batch of [`DiagramEdit::Place`].
//!
//! * The five aligns work on the selected boxes (two or more); `center` lines up their horizontal
//!   centers. The two distributes spread three or more selected boxes into equal gaps and leave the
//!   two outermost where they are. With too few boxes a toast says so and nothing changes.
//! * `auto-layout` lays out the whole sketch, or only the selected boxes as a graph of their own
//!   (put back where the selection was). It does nothing while a pointer gesture is going on.
//! * `toggle snap` turns snapping of this tab on or off; until then `diagram.snap` decides.
//! * The resize commands move the bottom-right corner of every selected box: right and down grow
//!   the box, left and up shrink it, one grid step (`diagram.grid_size`) at a time, or one unit for
//!   the fine ones, times the count. A box never gets smaller than the minimum size.
//!
//! The keys are not bound here; the actions are.

use bongos_diagram_model::geometry::{self, Align, Axis, Handle};
use bongos_diagram_model::layout::{DugongEngine, Point, Rect};
use bongos_diagram_model::route::layout_subset;
use bongos_diagram_model::{Diagram, Node};
use gpui::{AnyElement, App, Context, Div, Window};
use settings::Settings as _;
use workspace::Workspace;

use super::{commit, pointer, select as selection};
use crate::DiagramSettings;
use crate::actions::{
    AlignBottom, AlignCenter, AlignLeft, AlignRight, AlignTop, AutoLayout, DistributeHorizontal,
    DistributeVertical, FineResizeDown, FineResizeLeft, FineResizeRight, FineResizeUp, ResizeDown,
    ResizeLeft, ResizeRight, ResizeUp, ToggleSnap, show_toast,
};
use crate::layout_run::{direction_of, layout_edits};
use crate::store::edit::DiagramEdit;
use crate::view::DiagramView;

/// What an align says when fewer than two boxes are selected.
pub const ALIGN_NEEDS_TWO: &str = "Select two or more boxes to align";

/// What a distribute says when fewer than three boxes are selected.
pub const DISTRIBUTE_NEEDS_THREE: &str = "Select three or more boxes to distribute";

/// What every freeform tab keeps for this part.
#[derive(Default)]
pub struct State {
    /// Set by the toggle; until then the setting decides.
    snap: Option<bool>,
    /// The last thing said to the person (also shown as a toast).
    notice: Option<String>,
}

/// Registers this part at start-up.
pub fn register(_cx: &mut App) {}

/// Adds this part's actions and listeners to the root `div` of a freeform tab.
pub fn bind(root: Div, cx: &Context<DiagramView>) -> Div {
    use gpui::InteractiveElement as _;
    root.on_action(cx.listener(|this, _: &AlignLeft, window, cx| {
        align_selection(this, Align::Left, "align left", window, cx);
    }))
    .on_action(cx.listener(|this, _: &AlignRight, window, cx| {
        align_selection(this, Align::Right, "align right", window, cx);
    }))
    .on_action(cx.listener(|this, _: &AlignTop, window, cx| {
        align_selection(this, Align::Top, "align top", window, cx);
    }))
    .on_action(cx.listener(|this, _: &AlignBottom, window, cx| {
        align_selection(this, Align::Bottom, "align bottom", window, cx);
    }))
    .on_action(cx.listener(|this, _: &AlignCenter, window, cx| {
        align_selection(this, Align::CenterX, "align center", window, cx);
    }))
    .on_action(cx.listener(|this, _: &DistributeHorizontal, window, cx| {
        distribute_selection(this, Axis::X, "distribute horizontally", window, cx);
    }))
    .on_action(cx.listener(|this, _: &DistributeVertical, window, cx| {
        distribute_selection(this, Axis::Y, "distribute vertically", window, cx);
    }))
    // The tab's own `auto-layout` handler (the review canvas's) is registered first, so this one
    // takes the action in the capture phase and keeps it from getting there.
    .capture_action(cx.listener(|this, _: &AutoLayout, window, cx| {
        cx.stop_propagation();
        let _ = bongos_emacs::prefix_arg::take(window, cx);
        auto_layout(this, cx);
    }))
    .on_action(cx.listener(|this, _: &ToggleSnap, window, cx| toggle_snap(this, window, cx)))
    .on_action(cx.listener(|this, action: &ResizeUp, _, cx| {
        resize_selection(this, (0.0, -1.0), grid_step(cx), action.count, cx);
    }))
    .on_action(cx.listener(|this, action: &ResizeDown, _, cx| {
        resize_selection(this, (0.0, 1.0), grid_step(cx), action.count, cx);
    }))
    .on_action(cx.listener(|this, action: &ResizeLeft, _, cx| {
        resize_selection(this, (-1.0, 0.0), grid_step(cx), action.count, cx);
    }))
    .on_action(cx.listener(|this, action: &ResizeRight, _, cx| {
        resize_selection(this, (1.0, 0.0), grid_step(cx), action.count, cx);
    }))
    .on_action(cx.listener(|this, action: &FineResizeUp, _, cx| {
        resize_selection(this, (0.0, -1.0), 1.0, action.count, cx);
    }))
    .on_action(cx.listener(|this, action: &FineResizeDown, _, cx| {
        resize_selection(this, (0.0, 1.0), 1.0, action.count, cx);
    }))
    .on_action(cx.listener(|this, action: &FineResizeLeft, _, cx| {
        resize_selection(this, (-1.0, 0.0), 1.0, action.count, cx);
    }))
    .on_action(cx.listener(|this, action: &FineResizeRight, _, cx| {
        resize_selection(this, (1.0, 0.0), 1.0, action.count, cx);
    }))
}

/// What this part adds to the paint of a freeform tab.
pub fn overlay(_view: &DiagramView, _cx: &Context<DiagramView>) -> Option<AnyElement> {
    None
}

/// The last message this part said to the person, if any.
pub fn notice(view: &DiagramView) -> Option<&str> {
    view.freeform.arrange.notice.as_deref()
}

/// Whether dragging snaps in this tab: the toggle, else `diagram.snap`.
pub fn snap_enabled(view: &DiagramView, cx: &App) -> bool {
    view.freeform
        .arrange
        .snap
        .unwrap_or_else(|| DiagramSettings::get_global(cx).snap)
}

/// Says `message` to the person: a toast, and kept for [`notice`].
fn say(view: &mut DiagramView, message: &str, window: &mut Window, cx: &mut Context<DiagramView>) {
    view.freeform.arrange.notice = Some(message.to_string());
    if let Some(workspace) = Workspace::for_window(window, cx) {
        let message = message.to_string();
        workspace.update(cx, |workspace, cx| show_toast(workspace, message, cx));
    }
    cx.notify();
}

/// `toggle snap`: snapping of this tab goes on or off.
pub fn toggle_snap(view: &mut DiagramView, window: &mut Window, cx: &mut Context<DiagramView>) {
    let on = !snap_enabled(view, cx);
    view.freeform.arrange.snap = Some(on);
    say(
        view,
        if on { "Snap is on" } else { "Snap is off" },
        window,
        cx,
    );
}

fn grid_step(cx: &App) -> f64 {
    f64::from(DiagramSettings::get_global(cx).grid_size)
}

fn rect_of(node: &Node) -> Rect {
    Rect {
        x: node.x(),
        y: node.y(),
        width: node.width(),
        height: node.height(),
    }
}

/// The selected boxes that exist, with their rectangles, in selection order.
fn selected_rects(view: &DiagramView) -> Vec<(String, Rect)> {
    let Some(shown) = view.shown() else {
        return Vec::new();
    };
    selection::node_ids(view)
        .into_iter()
        .filter_map(|id| {
            let node = shown.nodes.iter().find(|node| node.id == id)?;
            Some((id, rect_of(node)))
        })
        .collect()
}

/// A [`DiagramEdit::Place`] of the box `id` at `rect`, unless the box is there already.
fn place_edit(shown: &Diagram, id: &str, rect: Rect) -> Option<DiagramEdit> {
    let node = shown.nodes.iter().find(|node| node.id == id)?;
    let target = (
        rect.x.round() as i64,
        rect.y.round() as i64,
        rect.width.round() as i64,
        rect.height.round() as i64,
    );
    let current = rect_of(node);
    let now = (
        current.x.round() as i64,
        current.y.round() as i64,
        current.width.round() as i64,
        current.height.round() as i64,
    );
    (target != now).then(|| DiagramEdit::Place {
        id: id.to_string(),
        x: target.0,
        y: target.1,
        width: target.2,
        height: target.3,
    })
}

/// Commits `edits` as one step named `label`; nothing when there are none.
fn commit_places(
    view: &mut DiagramView,
    label: &str,
    edits: Vec<DiagramEdit>,
    cx: &mut Context<DiagramView>,
) -> bool {
    !edits.is_empty() && commit::commit(view, label, edits, cx).is_ok()
}

/// Puts the boxes at `points`, keeping their sizes, as one step named `label`.
fn move_boxes(
    view: &mut DiagramView,
    label: &str,
    points: &[(String, Point)],
    cx: &mut Context<DiagramView>,
) -> bool {
    let Some(shown) = view.shown().cloned() else {
        return false;
    };
    let edits = points
        .iter()
        .filter_map(|(id, point)| {
            let node = shown.nodes.iter().find(|node| &node.id == id)?;
            let rect = Rect {
                x: point.x,
                y: point.y,
                ..rect_of(node)
            };
            place_edit(&shown, id, rect)
        })
        .collect();
    commit_places(view, label, edits, cx)
}

/// An align of the selected boxes, as one step. A toast says so when fewer than two are selected.
pub fn align_selection(
    view: &mut DiagramView,
    how: Align,
    label: &str,
    window: &mut Window,
    cx: &mut Context<DiagramView>,
) {
    let rects = selected_rects(view);
    if rects.len() < 2 {
        say(view, ALIGN_NEEDS_TWO, window, cx);
        return;
    }
    move_boxes(view, label, &geometry::align(&rects, how), cx);
}

/// A distribute of the selected boxes along `axis`, as one step. A toast says so when fewer than
/// three are selected.
pub fn distribute_selection(
    view: &mut DiagramView,
    axis: Axis,
    label: &str,
    window: &mut Window,
    cx: &mut Context<DiagramView>,
) {
    let rects = selected_rects(view);
    if rects.len() < 3 {
        say(view, DISTRIBUTE_NEEDS_THREE, window, cx);
        return;
    }
    move_boxes(view, label, &geometry::distribute(&rects, axis), cx);
}

/// `auto-layout`: lays out the whole sketch, or only the selected boxes as a graph of their own,
/// as one step. Nothing happens while a pointer gesture is going on.
pub fn auto_layout(view: &mut DiagramView, cx: &mut Context<DiagramView>) {
    if pointer::is_active(view) {
        return;
    }
    let Some(shown) = view.shown().cloned() else {
        return;
    };
    let selected = selection::node_ids(view);
    let edits = if selected.is_empty() {
        layout_edits(&shown, direction_of(&shown), false).map(|edits| {
            edits
                .into_iter()
                .filter(|edit| !is_in_place(&shown, edit))
                .collect::<Vec<_>>()
        })
    } else {
        layout_subset(&shown, &selected, &DugongEngine).map(|placed| {
            shown
                .nodes
                .iter()
                .filter_map(|node| place_edit(&shown, &node.id, *placed.get(&node.id)?))
                .collect::<Vec<_>>()
        })
    };
    match edits {
        Ok(edits) => {
            commit_places(view, "auto-layout", edits, cx);
        }
        Err(error) => {
            view.error = Some(format!("Could not lay out the diagram: {error}"));
            cx.notify();
        }
    }
}

/// Whether `edit` puts a box where it is already.
fn is_in_place(shown: &Diagram, edit: &DiagramEdit) -> bool {
    match edit {
        DiagramEdit::Place {
            id,
            x,
            y,
            width,
            height,
        } => {
            let rect = Rect {
                x: *x as f64,
                y: *y as f64,
                width: *width as f64,
                height: *height as f64,
            };
            place_edit(shown, id, rect).is_none()
        }
        _ => false,
    }
}

/// Moves the bottom-right corner of every selected box by `direction` (`-1`, `0` or `1` along each
/// axis) times `step` times `count` (1 when absent), as one step. Boxes keep the minimum size.
pub fn resize_selection(
    view: &mut DiagramView,
    direction: (f64, f64),
    step: f64,
    count: Option<u32>,
    cx: &mut Context<DiagramView>,
) {
    let Some(shown) = view.shown().cloned() else {
        return;
    };
    let by = step * f64::from(count.unwrap_or(1).max(1));
    let delta = Point::new(direction.0 * by, direction.1 * by);
    let handle = match (direction.0 != 0.0, direction.1 != 0.0) {
        (true, true) => Handle::SouthEast,
        (true, false) => Handle::East,
        _ => Handle::South,
    };
    let edits = selected_rects(view)
        .into_iter()
        .filter_map(|(id, rect)| {
            let resized = geometry::resize(rect, handle, delta, &[], step, 1.0, false);
            place_edit(&shown, &id, resized.rect)
        })
        .collect();
    commit_places(view, "resize", edits, cx);
}
