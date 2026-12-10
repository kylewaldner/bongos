//! The multi-selection of a freeform diagram: an ordered set of boxes and arrows with a primary.
//!
//! The primary is always the box the view has selected ([`DiagramView::selected`]), and it is first
//! in the set. The view's own selection commands (Tab, the arrows, following arrows) move only the
//! view's selection; the set notices that the primary is not the one it was made for and then is
//! just that box. The set changes the view's selection through
//! [`DiagramView::select_box`], so the two never disagree.

use gpui::{AnyElement, App, Context, Div};

use crate::actions::{DeleteSelection, SelectAll};
use crate::store::edit::DiagramEdit;
use crate::view::DiagramView;

use super::commit::commit;

/// What every freeform tab keeps for this part.
#[derive(Default)]
pub struct State {
    /// The selected boxes, the primary first.
    nodes: Vec<String>,
    /// The selected arrows.
    edges: Vec<String>,
    /// The primary the set was made for; when the view's selection is another, the set is stale.
    anchor: Option<String>,
}

/// Registers this part at start-up.
pub fn register(_cx: &mut App) {}

/// Adds this part's actions and listeners to the root `div` of a freeform tab.
pub fn bind(root: Div, cx: &Context<DiagramView>) -> Div {
    use gpui::InteractiveElement as _;
    root.on_action(cx.listener(|this, _: &SelectAll, _, cx| select_all(this, cx)))
        .on_action(cx.listener(|this, _: &DeleteSelection, _, cx| delete_selection(this, cx)))
}

/// What this part adds to the paint of a freeform tab. The outlines of the selection are painted
/// with the rest of the canvas.
pub fn overlay(_view: &DiagramView, _cx: &Context<DiagramView>) -> Option<AnyElement> {
    None
}

/// The selected boxes (the primary first) and arrows that still exist.
fn live(view: &DiagramView) -> (Vec<String>, Vec<String>) {
    let state = &view.freeform.select;
    if state.anchor.as_deref() != view.selected() {
        return (
            view.selected().map(str::to_string).into_iter().collect(),
            Vec::new(),
        );
    }
    let Some(shown) = view.shown() else {
        return (Vec::new(), Vec::new());
    };
    let nodes = state
        .nodes
        .iter()
        .filter(|id| shown.nodes.iter().any(|node| &node.id == *id))
        .cloned()
        .collect();
    let edges = state
        .edges
        .iter()
        .filter(|id| shown.edges.iter().any(|edge| &edge.id == *id))
        .cloned()
        .collect();
    (nodes, edges)
}

/// Makes `nodes` and `edges` the selection with `primary` (one of `nodes`, or none) first, and the
/// view's selection follows.
fn set(
    view: &mut DiagramView,
    mut nodes: Vec<String>,
    edges: Vec<String>,
    primary: Option<String>,
    cx: &mut Context<DiagramView>,
) {
    if let Some(primary) = &primary {
        nodes.retain(|id| id != primary);
        nodes.insert(0, primary.clone());
    }
    view.select_box(primary.clone(), false, cx);
    view.freeform.select = State {
        nodes,
        edges,
        anchor: primary,
    };
    cx.notify();
}

/// Every selected id, boxes first (the primary at the front), then arrows.
pub fn ids(view: &DiagramView) -> Vec<String> {
    let (mut nodes, edges) = live(view);
    nodes.extend(edges);
    nodes
}

/// The selected boxes, the primary first.
pub fn node_ids(view: &DiagramView) -> Vec<String> {
    live(view).0
}

/// The selected arrows.
pub fn edge_ids(view: &DiagramView) -> Vec<String> {
    live(view).1
}

/// Whether `id` (a box or an arrow) is selected.
pub fn contains(view: &DiagramView, id: &str) -> bool {
    let (nodes, edges) = live(view);
    nodes.iter().chain(&edges).any(|selected| selected == id)
}

/// The primary: the view's selected box.
pub fn primary(view: &DiagramView) -> Option<&str> {
    view.selected()
}

/// Selects only the box `id`.
pub fn select(view: &mut DiagramView, id: &str, cx: &mut Context<DiagramView>) {
    set(
        view,
        vec![id.to_string()],
        Vec::new(),
        Some(id.to_string()),
        cx,
    );
}

/// Selects only the arrow `id`; the view has no selected box then.
pub fn select_edge(view: &mut DiagramView, id: &str, cx: &mut Context<DiagramView>) {
    set(view, Vec::new(), vec![id.to_string()], None, cx);
}

/// Adds the box `id` to the selection, or takes it out when it is in. The primary stays; when the
/// primary is taken out, the next box is the primary, and when none was, `id` is.
pub fn toggle(view: &mut DiagramView, id: &str, cx: &mut Context<DiagramView>) {
    let (mut nodes, edges) = live(view);
    let mut primary = view.selected().map(str::to_string);
    if let Some(at) = nodes.iter().position(|node| node == id) {
        nodes.remove(at);
        if primary.as_deref() == Some(id) {
            primary = nodes.first().cloned();
        }
    } else {
        nodes.push(id.to_string());
        if primary.is_none() {
            primary = Some(id.to_string());
        }
    }
    set(view, nodes, edges, primary, cx);
}

/// Shift-click on the box `id`: adds it to the selection, or takes it out when it is in.
pub fn shift_click(view: &mut DiagramView, id: &str, cx: &mut Context<DiagramView>) {
    toggle(view, id, cx);
}

/// Selects every box. The primary stays when there is one, else it is the first box.
pub fn select_all(view: &mut DiagramView, cx: &mut Context<DiagramView>) {
    let Some(shown) = view.shown() else {
        return;
    };
    let nodes: Vec<String> = shown.nodes.iter().map(|node| node.id.clone()).collect();
    let primary = view
        .selected()
        .filter(|id| nodes.iter().any(|node| node == id))
        .map(str::to_string)
        .or_else(|| nodes.first().cloned());
    set(view, nodes, Vec::new(), primary, cx);
}

/// Selects nothing.
pub fn clear(view: &mut DiagramView, cx: &mut Context<DiagramView>) {
    set(view, Vec::new(), Vec::new(), None, cx);
}

/// Deletes the selected boxes with every arrow to or from them, and the selected arrows, as one
/// step of the history, and selects nothing. Nothing happens without a selection.
pub fn delete_selection(view: &mut DiagramView, cx: &mut Context<DiagramView>) {
    let (nodes, edges) = live(view);
    let Some(shown) = view.shown().cloned() else {
        return;
    };
    let mut edits: Vec<DiagramEdit> = shown
        .edges
        .iter()
        .filter(|edge| {
            edges.contains(&edge.id)
                || nodes.contains(&edge.from_node)
                || nodes.contains(&edge.to_node)
        })
        .map(|edge| DiagramEdit::RemoveEdge {
            id: edge.id.clone(),
        })
        .collect();
    edits.extend(nodes.into_iter().map(|id| DiagramEdit::RemoveNode { id }));
    if edits.is_empty() {
        return;
    }
    if commit(view, "delete", edits, cx).is_ok() {
        clear(view, cx);
    }
}
