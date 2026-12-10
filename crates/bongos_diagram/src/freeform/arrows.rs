//! Arrows of a freeform diagram: drawing, connecting, disconnecting, labeling, styling and
//! reversing. Each is one step of the history, through [`commit`](super::commit::commit). An arrow
//! keeps no geometry: its route is computed from the boxes it joins, so it stays attached when a
//! box moves.
//!
//! * The arrow tool: a drag from a box to the box under the pointer when the button goes up draws
//!   an arrow; a drop on empty canvas draws nothing.
//! * `connect` (`a` or `c` with a box selected): the arrow keys choose the target, RET draws the
//!   arrow, Esc leaves. `disconnect` (`C`, or the action) removes the arrows between two selected
//!   boxes.
//! * `edit label` asks for the text in the minibuffer (also a double click on an arrow), `arrow
//!   style` picks solid, dashed or dotted (written as `call`, `async` and `data`) and `reverse
//!   arrow` swaps the two ends.
//!
//! The keys are handled here, in the freeform key context, and not bound in a keymap.

use bongos_diagram_model::layout::Point;
use bongos_diagram_model::nav::NavDirection;
use bongos_diagram_model::{Diagram, Edge, EdgeStyle};
use bongos_minibuffer::{Candidate, Outcome, Session, Source};
use gpui::{
    AnyElement, App, Context, Div, Focusable as _, KeyDownEvent, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Window,
};
use workspace::Workspace;

use super::select as selection;
use super::{ToolGesture, commit, pointer, title_edit};
use crate::actions::{ArrowStyle, Connect, Disconnect, EditLabel, ReverseArrow};
use crate::select::{self, Move};
use crate::store::edit::DiagramEdit;
use crate::view::DiagramView;

/// How close, in pixels, a click must be to an arrow to take it.
const HIT_PIXELS: f64 = 6.0;

/// The styles of the pick: the name shown and the style written.
const STYLES: [(&str, EdgeStyle); 3] = [
    ("solid", EdgeStyle::Call),
    ("dashed", EdgeStyle::Async),
    ("dotted", EdgeStyle::Data),
];

/// What every freeform tab keeps for this part.
#[derive(Default)]
pub struct State {
    /// The box a connect started from, while the target is being chosen.
    connecting: Option<String>,
}

/// Registers this part at start-up.
pub fn register(_cx: &mut App) {}

/// Adds this part's actions and listeners to the root `div` of a freeform tab.
pub fn bind(root: Div, cx: &Context<DiagramView>) -> Div {
    use gpui::InteractiveElement as _;
    root.on_action(cx.listener(|this, _: &Connect, _, cx| {
        begin_connect(this, cx);
    }))
    .on_action(cx.listener(|this, _: &Disconnect, _, cx| disconnect(this, cx)))
    .on_action(cx.listener(|this, _: &EditLabel, window, cx| {
        if let Some(edge) = target_edge(this) {
            edit_label(this, &edge, window, cx);
        }
    }))
    .on_action(cx.listener(|this, _: &ArrowStyle, window, cx| {
        if let Some(edge) = target_edge(this) {
            pick_style(this, &edge, window, cx);
        }
    }))
    .on_action(cx.listener(|this, _: &ReverseArrow, _, cx| {
        if let Some(edge) = target_edge(this) {
            reverse(this, &edge, cx);
        }
    }))
    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
        key_down(this, event, window, cx);
    }))
}

/// What this part adds to the paint of a freeform tab.
pub fn overlay(_view: &DiagramView, _cx: &Context<DiagramView>) -> Option<AnyElement> {
    None
}

/// Whether a target is being chosen for a connect.
pub fn is_connecting(view: &DiagramView) -> bool {
    view.freeform.arrows.connecting.is_some()
}

/// RET (`diagram::EditTitle`) while a connect is in progress finishes it. False when none is.
pub fn finish_pending(view: &mut DiagramView, cx: &mut Context<DiagramView>) -> bool {
    let Some(source) = view.freeform.arrows.connecting.clone() else {
        return false;
    };
    finish_connect(view, &source, cx);
    true
}

/// Esc (`diagram::ClearSelection`) while a connect is in progress cancels it and selects its
/// source again. False when none is.
pub fn cancel_pending(view: &mut DiagramView, cx: &mut Context<DiagramView>) -> bool {
    let Some(source) = view.freeform.arrows.connecting.take() else {
        return false;
    };
    view.select_box(Some(source), true, cx);
    true
}

fn key_down(
    view: &mut DiagramView,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<DiagramView>,
) {
    let modifiers = event.keystroke.modifiers;
    if modifiers.control
        || modifiers.alt
        || modifiers.platform
        || modifiers.function
        || title_edit::is_editing(view)
        || !view.focus_handle(cx).contains_focused(window, cx)
    {
        return;
    }
    let key = event.keystroke.key.as_str();
    if let Some(source) = view.freeform.arrows.connecting.clone() {
        let direction = match key {
            "up" => Some(NavDirection::Up),
            "down" => Some(NavDirection::Down),
            "left" => Some(NavDirection::Left),
            "right" => Some(NavDirection::Right),
            _ => None,
        };
        if let Some(direction) = direction {
            if let Some(shown) = view.shown().cloned()
                && let Some(next) = select::step(&shown, view.selected(), Move::Toward(direction))
            {
                view.select_box(Some(next), true, cx);
            }
        } else if key == "enter" {
            finish_connect(view, &source, cx);
        } else if key == "escape" {
            cancel_pending(view, cx);
        } else {
            return;
        }
        cx.stop_propagation();
        return;
    }
    match key {
        "a" | "c" if !modifiers.shift => {
            if begin_connect(view, cx) {
                cx.stop_propagation();
            }
        }
        "c" if modifiers.shift => {
            disconnect(view, cx);
            cx.stop_propagation();
        }
        _ => {}
    }
}

/// `connect`: starts choosing a target from the selected box. False without a selection.
pub fn begin_connect(view: &mut DiagramView, cx: &mut Context<DiagramView>) -> bool {
    let Some(source) = view.selected().map(str::to_string) else {
        return false;
    };
    view.freeform.arrows.connecting = Some(source);
    cx.notify();
    true
}

/// RET of a connect: draws the arrow from `source` to the selected box, as one step.
fn finish_connect(view: &mut DiagramView, source: &str, cx: &mut Context<DiagramView>) {
    view.freeform.arrows.connecting = None;
    if let Some(target) = view.selected().map(str::to_string) {
        connect(view, source, &target, cx);
    }
}

/// Draws an arrow from the box `from` to the box `to`, as one step. False when it was not drawn.
pub fn connect(
    view: &mut DiagramView,
    from: &str,
    to: &str,
    cx: &mut Context<DiagramView>,
) -> bool {
    let Some(shown) = view.shown().cloned() else {
        return false;
    };
    let has = |id: &str| shown.nodes.iter().any(|node| node.id == id);
    if from == to || !has(from) || !has(to) {
        return false;
    }
    let edge = Edge::new(fresh_edge_id(&shown), from, to);
    commit::commit(view, "add arrow", vec![DiagramEdit::AddEdge(edge)], cx).is_ok()
}

/// `disconnect`: removes every arrow between the two selected boxes, as one step.
pub fn disconnect(view: &mut DiagramView, cx: &mut Context<DiagramView>) {
    let nodes = selection::node_ids(view);
    let [a, b] = nodes.as_slice() else {
        return;
    };
    let Some(shown) = view.shown().cloned() else {
        return;
    };
    let edits: Vec<DiagramEdit> = shown
        .edges
        .iter()
        .filter(|edge| {
            (edge.from_node == *a && edge.to_node == *b)
                || (edge.from_node == *b && edge.to_node == *a)
        })
        .map(|edge| DiagramEdit::RemoveEdge {
            id: edge.id.clone(),
        })
        .collect();
    if !edits.is_empty() {
        commit::commit(view, "remove arrow", edits, cx).ok();
    }
}

/// An id no arrow of `diagram` has: `e1`, `e2` and so on.
fn fresh_edge_id(diagram: &Diagram) -> String {
    (1..)
        .map(|n| format!("e{n}"))
        .find(|id| diagram.edges.iter().all(|edge| &edge.id != id))
        .unwrap_or_default()
}

/// The arrow the commands work on: the one selected arrow, else the first one between two selected
/// boxes.
pub fn target_edge(view: &DiagramView) -> Option<String> {
    let shown = view.shown()?;
    if let [only] = selection::edge_ids(view).as_slice() {
        return Some(only.clone());
    }
    let nodes = selection::node_ids(view);
    let [a, b] = nodes.as_slice() else {
        return None;
    };
    shown
        .edges
        .iter()
        .find(|edge| {
            (edge.from_node == *a && edge.to_node == *b)
                || (edge.from_node == *b && edge.to_node == *a)
        })
        .map(|edge| edge.id.clone())
}

/// `reverse arrow`: swaps the two ends of `edge` and their sides, as one step.
pub fn reverse(view: &mut DiagramView, edge: &str, cx: &mut Context<DiagramView>) {
    commit::commit(
        view,
        "reverse arrow",
        vec![DiagramEdit::ReverseEdge {
            id: edge.to_string(),
        }],
        cx,
    )
    .ok();
}

/// Sets the label of `edge` (none when `text` is empty), as one step; nothing when it is the same.
pub fn set_label(view: &mut DiagramView, edge: &str, text: &str, cx: &mut Context<DiagramView>) {
    let Some(current) = view
        .shown()
        .and_then(|shown| shown.edges.iter().find(|e| e.id == edge))
        .map(|e| e.label.clone())
    else {
        return;
    };
    let label = (!text.is_empty()).then(|| text.to_string());
    if label != current {
        let edit = DiagramEdit::SetLabel {
            id: edge.to_string(),
            label,
        };
        commit::commit(view, "edit label", vec![edit], cx).ok();
    }
}

/// Sets the style of `edge`, as one step; nothing when it is the same.
pub fn set_style(
    view: &mut DiagramView,
    edge: &str,
    style: EdgeStyle,
    cx: &mut Context<DiagramView>,
) {
    let Some(current) = view
        .shown()
        .and_then(|shown| shown.edges.iter().find(|e| e.id == edge))
        .map(|e| e.bongos.as_ref().and_then(|meta| meta.style.clone()))
    else {
        return;
    };
    let same = current.as_ref().unwrap_or(&EdgeStyle::Call) == &style;
    if !same {
        let edit = DiagramEdit::SetEdgeStyle {
            id: edge.to_string(),
            style: Some(style),
        };
        commit::commit(view, "arrow style", vec![edit], cx).ok();
    }
}

/// `edit label`: asks for the text of `edge` in the minibuffer.
pub fn edit_label(
    view: &mut DiagramView,
    edge: &str,
    window: &mut Window,
    cx: &mut Context<DiagramView>,
) {
    let Some(current) = view
        .shown()
        .and_then(|shown| shown.edges.iter().find(|e| e.id == edge))
        .map(|e| e.label.clone().unwrap_or_default())
    else {
        return;
    };
    let Some(workspace) = Workspace::for_window(window, cx) else {
        return;
    };
    let (this, edge) = (cx.entity().downgrade(), edge.to_string());
    let session = Session::string("diagram", "Arrow label: ")
        .initial_input(current)
        .select_initial_input()
        .no_history()
        .on_confirm(move |outcome, _, cx| {
            if let Outcome::Input(text) = outcome {
                this.update(cx, |this, cx| set_label(this, &edge, &text, cx))
                    .ok();
            }
        });
    workspace.update(cx, |workspace, cx| {
        bongos_minibuffer::open(workspace, session, window, cx);
    });
}

/// `arrow style`: asks solid, dashed or dotted for `edge` in the minibuffer.
pub fn pick_style(
    view: &mut DiagramView,
    edge: &str,
    window: &mut Window,
    cx: &mut Context<DiagramView>,
) {
    let _ = view;
    let Some(workspace) = Workspace::for_window(window, cx) else {
        return;
    };
    let (this, edge) = (cx.entity().downgrade(), edge.to_string());
    let candidates = STYLES
        .iter()
        .enumerate()
        .map(|(index, (name, _))| Candidate::new(*name, index))
        .collect();
    let session = Session::completing_read("diagram", "Arrow style: ")
        .source(Source::Fixed(candidates))
        .no_history()
        .on_confirm(move |outcome, _, cx| {
            if let Outcome::Candidate(value) = outcome
                && let Some(&index) = value.downcast_ref::<usize>()
                && let Some((_, style)) = STYLES.get(index)
            {
                let style = style.clone();
                this.update(cx, |this, cx| set_style(this, &edge, style, cx))
                    .ok();
            }
        });
    workspace.update(cx, |workspace, cx| {
        bongos_minibuffer::open(workspace, session, window, cx);
    });
}

/// The arrow under `position` (in the window), if any.
pub fn edge_at(view: &DiagramView, position: gpui::Point<Pixels>) -> Option<String> {
    let at = pointer::world(view, position);
    let within = HIT_PIXELS / view.transform().zoom;
    view.scene
        .edges
        .iter()
        .find(|edge| {
            edge.points
                .windows(2)
                .any(|pair| distance_to_segment(at, pair[0], pair[1]) <= within)
        })
        .map(|edge| edge.id.to_string())
}

fn distance_to_segment(p: Point, a: Point, b: Point) -> f64 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let length = dx * dx + dy * dy;
    let t = if length == 0.0 {
        0.0
    } else {
        (((p.x - a.x) * dx + (p.y - a.y) * dy) / length).clamp(0.0, 1.0)
    };
    ((p.x - (a.x + t * dx)).powi(2) + (p.y - (a.y + t * dy)).powi(2)).sqrt()
}

/// A double click at `position` on an arrow: selects it and asks for its label. True when it was on
/// an arrow.
pub fn double_click(
    view: &mut DiagramView,
    position: gpui::Point<Pixels>,
    window: &mut Window,
    cx: &mut Context<DiagramView>,
) -> bool {
    let Some(edge) = edge_at(view, position) else {
        return false;
    };
    selection::select_edge(view, &edge, cx);
    edit_label(view, &edge, window, cx);
    true
}

/// The arrow tool: a drag from a box to another box.
#[derive(Default)]
pub struct ArrowGesture {
    source: Option<(String, gpui::Point<Pixels>)>,
    moved: bool,
}

impl ToolGesture for ArrowGesture {
    fn press(
        &mut self,
        view: &mut DiagramView,
        event: &MouseDownEvent,
        _window: &mut Window,
        _cx: &mut Context<DiagramView>,
    ) -> bool {
        let Some(id) = view.box_at(event.position) else {
            return false;
        };
        self.source = Some((id, event.position));
        true
    }

    fn drag(
        &mut self,
        _view: &mut DiagramView,
        event: &MouseMoveEvent,
        _cx: &mut Context<DiagramView>,
    ) {
        if let Some((_, start)) = self.source
            && pointer::past_threshold(start, event.position)
        {
            self.moved = true;
        }
    }

    fn release(
        &mut self,
        view: &mut DiagramView,
        event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<DiagramView>,
    ) {
        let Some((source, _)) = self.source.take() else {
            return;
        };
        if !self.moved {
            return;
        }
        if let Some(target) = view.box_at(event.position) {
            let id = view.shown().map(|shown| fresh_edge_id(shown));
            // The arrow drawn is the one selected, so `l` and the rest act on it.
            if connect(view, &source, &target, cx)
                && let Some(id) = id
            {
                selection::select_edge(view, &id, cx);
            }
        }
    }

    fn cancel(&mut self, _view: &mut DiagramView, _cx: &mut Context<DiagramView>) {
        self.source = None;
    }
}
