//! Keyboard creation: new box, new connected box, branch, sibling and back to the source.
//!
//! `new box` makes a box at the center of the view, or beside the selected box, edits its title
//! and makes the box tool active (tools are sticky, so a drag that follows draws a box too). The
//! connected box (Tab) goes beside the current box in the flow direction of the diagram and gets
//! an arrow from the current box; the branch (C-Tab) goes across the flow; a sibling (Up and Down
//! from a title being edited) goes across the flow and is connected from the source of the current
//! box. Back (S-Tab) selects the box the current one was made from and edits its title. Each creation is one step of
//! the commit funnel, and an open title edit is committed first.
//!
//! A [`TabHook`] lets another part accept a suggestion before Tab creates a box.

use std::collections::HashMap;
use std::rc::Rc;

use bongos_diagram_model::geometry::{self, Size};
use bongos_diagram_model::layout::Rect;
use bongos_diagram_model::{Diagram, Direction, Edge, Node, NodeType};
use gpui::{AnyElement, App, Context, Div, Global, Window};

use super::tools::{self, Tool};
use super::{select, title_edit};
use crate::actions::{
    NewBox, NewBranchBox, NewConnectedBox, NewSiblingDown, NewSiblingUp, ReturnToSource,
};
use crate::store::edit::DiagramEdit;
use crate::view::DiagramView;

/// The size of a box made from the keyboard, in diagram units.
const NEW_BOX_SIZE: (f64, f64) = (160.0, 60.0);

/// The space between a box and the one made beside it, in diagram units.
const GAP: f64 = 48.0;

/// What a [`TabHook`] runs: true when it took the Tab, so no box is made.
pub type TabHookFn = dyn Fn(&mut DiagramView, &mut Window, &mut Context<DiagramView>) -> bool;

/// Runs before Tab creates a box, so a ghost suggestion can be accepted first. When it returns
/// true it consumed the Tab and nothing is created. None is registered by default.
#[derive(Clone)]
pub struct TabHook(pub Rc<TabHookFn>);

impl Global for TabHook {}

impl TabHook {
    /// Registers `hook`, replacing the one registered before.
    pub fn set(
        cx: &mut App,
        hook: impl Fn(&mut DiagramView, &mut Window, &mut Context<DiagramView>) -> bool + 'static,
    ) {
        cx.set_global(TabHook(Rc::new(hook)));
    }

    /// Removes the registered hook.
    pub fn clear(cx: &mut App) {
        cx.remove_global::<TabHook>();
    }
}

/// What every freeform tab keeps for this part.
#[derive(Default)]
pub struct State {
    /// For a box made from another, the box it was made from.
    trail: HashMap<String, String>,
}

/// Registers this part at start-up.
pub fn register(_cx: &mut App) {}

/// Adds this part's actions and listeners to the root `div` of a freeform tab.
pub fn bind(root: Div, cx: &Context<DiagramView>) -> Div {
    use gpui::InteractiveElement as _;
    root.on_action(cx.listener(|this, _: &NewBox, window, cx| new_box(this, window, cx)))
        .on_action(cx.listener(|this, _: &NewConnectedBox, window, cx| {
            let hook = cx.try_global::<TabHook>().map(|hook| hook.0.clone());
            if let Some(hook) = hook
                && hook(this, window, cx)
            {
                return;
            }
            connected(this, Flow::Along, window, cx);
        }))
        .on_action(cx.listener(|this, _: &NewBranchBox, window, cx| {
            connected(this, Flow::Across, window, cx);
        }))
        .on_action(cx.listener(|this, _: &NewSiblingUp, window, cx| {
            // Up inside a multi-line title moves the cursor; on the first line it makes a sibling.
            if !title_edit::move_inside(this, true, window, cx) {
                sibling(this, window, cx);
            }
        }))
        .on_action(cx.listener(|this, _: &NewSiblingDown, window, cx| {
            if !title_edit::move_inside(this, false, window, cx) {
                sibling(this, window, cx);
            }
        }))
        .on_action(cx.listener(|this, _: &ReturnToSource, window, cx| {
            return_to_source(this, window, cx);
        }))
}

/// What this part adds to the paint of a freeform tab.
pub fn overlay(_view: &DiagramView, _cx: &Context<DiagramView>) -> Option<AnyElement> {
    None
}

/// Which way from the current box a new one goes.
#[derive(Clone, Copy)]
enum Flow {
    Along,
    Across,
}

/// The direction of the diagram; right when it says nothing.
fn direction(diagram: &Diagram) -> Direction {
    diagram
        .bongos
        .as_ref()
        .and_then(|meta| meta.direction.clone())
        .unwrap_or(Direction::Right)
}

fn rect_of(node: &Node) -> Rect {
    Rect {
        x: node.x(),
        y: node.y(),
        width: node.width(),
        height: node.height(),
    }
}

/// An arrow id no arrow of `diagram` has: `e1`, `e2` and so on.
fn fresh_edge_id(diagram: &Diagram) -> String {
    (1..)
        .map(|n| format!("e{n}"))
        .find(|id| diagram.edges.iter().all(|edge| &edge.id != id))
        .unwrap_or_default()
}

/// The box `id` was made from: the trail of this tab, else the start of its first incoming arrow.
fn source_of(view: &DiagramView, id: &str) -> Option<String> {
    let shown = view.shown()?;
    let exists = |candidate: &str| shown.nodes.iter().any(|node| node.id == candidate);
    if let Some(source) = view.freeform.keyflow.trail.get(id)
        && exists(source)
    {
        return Some(source.clone());
    }
    shown
        .edges
        .iter()
        .find(|edge| edge.to_node == id && exists(&edge.from_node))
        .map(|edge| edge.from_node.clone())
}

/// The box the keys act on: the one being edited, else the selected one.
fn current(view: &DiagramView) -> Option<String> {
    title_edit::editing(view)
        .or_else(|| view.selected())
        .map(str::to_string)
}

/// Adds the box `node` (and `arrow_from`'s arrow to it), selects it and edits its title, as one
/// step.
fn create(
    view: &mut DiagramView,
    node: Node,
    arrow_from: Option<String>,
    window: &mut Window,
    cx: &mut Context<DiagramView>,
) -> bool {
    let Some(shown) = view.shown().cloned() else {
        return false;
    };
    let id = node.id.clone();
    let mut edits = vec![DiagramEdit::AddNode(node)];
    if let Some(from) = &arrow_from {
        edits.push(DiagramEdit::AddEdge(Edge::new(
            fresh_edge_id(&shown),
            from.clone(),
            id.clone(),
        )));
    }
    let label = if arrow_from.is_some() {
        "add connected box"
    } else {
        "add box"
    };
    if super::commit::commit(view, label, edits, cx).is_err() {
        return false;
    }
    match arrow_from {
        Some(from) => {
            view.freeform.keyflow.trail.insert(id.clone(), from);
        }
        None => {
            view.freeform.keyflow.trail.remove(&id);
        }
    }
    select::select(view, &id, cx);
    tools::after_use(view, cx);
    title_edit::begin(view, &id, window, cx);
    true
}

fn new_node(shown: &Diagram, x: f64, y: f64) -> Node {
    Node::new(
        title_edit::fresh_id(shown),
        NodeType::Text,
        x.round() as i64,
        y.round() as i64,
        NEW_BOX_SIZE.0 as i64,
        NEW_BOX_SIZE.1 as i64,
    )
}

fn slot_size() -> Option<Size> {
    Some(Size {
        width: NEW_BOX_SIZE.0,
        height: NEW_BOX_SIZE.1,
    })
}

/// A box at the center of the view, in diagram units.
fn center_node(view: &DiagramView, shown: &Diagram) -> Node {
    let transform = view.transform();
    let size = view.viewport.get().size;
    let (x, y) = (
        transform.pan.x + f64::from(size.width) / transform.zoom / 2.0,
        transform.pan.y + f64::from(size.height) / transform.zoom / 2.0,
    );
    new_node(shown, x - NEW_BOX_SIZE.0 / 2.0, y - NEW_BOX_SIZE.1 / 2.0)
}

/// `diagram: new box`: a box at the center of the view, or beside the selected box, with its title
/// in edit mode. The box tool becomes the active tool.
pub fn new_box(view: &mut DiagramView, window: &mut Window, cx: &mut Context<DiagramView>) {
    let beside = current(view);
    title_edit::commit_edit(view, cx);
    tools::activate(view, Tool::Box, cx);
    place_new(view, beside, window, cx);
}

/// A box beside `beside` when it is a box of the diagram, else at the center of the view.
fn place_new(
    view: &mut DiagramView,
    beside: Option<String>,
    window: &mut Window,
    cx: &mut Context<DiagramView>,
) {
    let Some(shown) = view.shown().cloned() else {
        return;
    };
    let from = beside.and_then(|id| shown.nodes.iter().find(|node| node.id == id));
    let node = match from {
        Some(from) => {
            let occupied: Vec<Rect> = shown.nodes.iter().map(rect_of).collect();
            let at = geometry::place_beside(
                rect_of(from),
                direction(&shown),
                GAP,
                &occupied,
                slot_size(),
            );
            new_node(&shown, at.x, at.y)
        }
        None => center_node(view, &shown),
    };
    create(view, node, None, window, cx);
}

/// Tab and C-Tab: a box along or across the flow from the current box, with an arrow from it.
fn connected(
    view: &mut DiagramView,
    flow: Flow,
    window: &mut Window,
    cx: &mut Context<DiagramView>,
) {
    let from = current(view);
    title_edit::commit_edit(view, cx);
    let Some(shown) = view.shown().cloned() else {
        return;
    };
    let Some(from) = from.and_then(|id| shown.nodes.iter().find(|node| node.id == id)) else {
        place_new(view, None, window, cx);
        return;
    };
    let occupied: Vec<Rect> = shown.nodes.iter().map(rect_of).collect();
    let place = match flow {
        Flow::Along => geometry::place_beside,
        Flow::Across => geometry::place_across,
    };
    let at = place(
        rect_of(from),
        direction(&shown),
        GAP,
        &occupied,
        slot_size(),
    );
    let node = new_node(&shown, at.x, at.y);
    create(view, node, Some(from.id.clone()), window, cx);
}

/// Up and Down from a title being edited: a box across the flow from the current box, with an
/// arrow from the source of the current box when it has one.
fn sibling(view: &mut DiagramView, window: &mut Window, cx: &mut Context<DiagramView>) {
    let from = current(view);
    title_edit::commit_edit(view, cx);
    let Some(shown) = view.shown().cloned() else {
        return;
    };
    let Some(from) = from.and_then(|id| shown.nodes.iter().find(|node| node.id == id)) else {
        place_new(view, None, window, cx);
        return;
    };
    let source = source_of(view, &from.id);
    let occupied: Vec<Rect> = shown.nodes.iter().map(rect_of).collect();
    let at = geometry::place_across(
        rect_of(from),
        direction(&shown),
        GAP,
        &occupied,
        slot_size(),
    );
    let node = new_node(&shown, at.x, at.y);
    create(view, node, source, window, cx);
}

/// S-Tab: selects the box the current one was made from and edits its title. False when it has
/// none.
pub fn return_to_source(
    view: &mut DiagramView,
    window: &mut Window,
    cx: &mut Context<DiagramView>,
) -> bool {
    let from = current(view);
    title_edit::commit_focus(view, window, cx);
    let Some(source) = from.and_then(|id| source_of(view, &id)) else {
        return false;
    };
    select::select(view, &source, cx);
    view.select_box(Some(source.clone()), true, cx);
    // The source's title is edited, so Up and Down make a sibling of it, as after Tab.
    title_edit::begin(view, &source, window, cx);
    true
}
