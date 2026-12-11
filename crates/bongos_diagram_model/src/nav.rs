//! Moving between boxes by keyboard.
//!
//! Pure functions over a [`Diagram`]: which boxes are visible under collapse, the reading order
//! Tab and Shift-Tab walk, the nearest box in an arrow direction, the arrows leaving and entering
//! a box, the parent and first child, and the primary flow. Boxes are named by id.
//!
//! A box is visible unless one of its ancestors (through `parent`) is collapsed. A collapsed box
//! is itself visible; its descendants are skipped by every function here until it is expanded.

use std::collections::{HashMap, HashSet};
use std::f64::consts::FRAC_PI_4;

use crate::format::{Diagram, Direction, Edge, EdgeStyle, Node};

/// An arrow key direction on the canvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavDirection {
    /// Toward smaller x.
    Left,
    /// Toward larger x.
    Right,
    /// Toward smaller y.
    Up,
    /// Toward larger y.
    Down,
}

fn node_of<'a>(diagram: &'a Diagram, id: &str) -> Option<&'a Node> {
    diagram.nodes.iter().find(|node| node.id == id)
}

fn parent_id(node: &Node) -> Option<&str> {
    node.bongos.as_ref()?.parent.as_deref()
}

fn is_collapsed(node: &Node) -> bool {
    node.bongos.as_ref().is_some_and(|meta| meta.is_collapsed())
}

/// Whether the box is visible: no ancestor of it is collapsed. A parent that does not exist ends
/// the walk, and a parent cycle is cut where it comes back to a box already seen.
fn is_visible(diagram: &Diagram, node: &Node) -> bool {
    let mut seen: HashSet<&str> = HashSet::new();
    seen.insert(node.id.as_str());
    let mut current = node;
    while let Some(parent) = parent_id(current) {
        if !seen.insert(parent) {
            return true;
        }
        let Some(parent_node) = node_of(diagram, parent) else {
            return true;
        };
        if is_collapsed(parent_node) {
            return false;
        }
        current = parent_node;
    }
    true
}

fn visible_nodes(diagram: &Diagram) -> Vec<&Node> {
    diagram
        .nodes
        .iter()
        .filter(|node| is_visible(diagram, node))
        .collect()
}

fn flows_down(diagram: &Diagram) -> bool {
    matches!(
        diagram
            .bongos
            .as_ref()
            .and_then(|meta| meta.direction.as_ref()),
        Some(Direction::Down)
    )
}

fn center(node: &Node) -> (f64, f64) {
    (
        node.x() + node.width() / 2.0,
        node.y() + node.height() / 2.0,
    )
}

/// Every visible box id in reading order: layer by layer along the flow axis (x for a diagram that
/// flows `Right`, the default; y for `Down`), and inside a layer by position on the other axis.
///
/// Layers come from the geometry. Boxes sorted by their start on the flow axis share a layer while
/// each one starts before the layer's furthest end, that is, their flow-axis extents overlap. Ties
/// are broken by id, so the order is total and the same on every call.
pub fn reading_order(diagram: &Diagram) -> Vec<String> {
    let down = flows_down(diagram);
    let axes = |node: &Node| -> (f64, f64, f64) {
        // (flow start, flow end, cross center)
        if down {
            (node.y(), node.y() + node.height(), center(node).0)
        } else {
            (node.x(), node.x() + node.width(), center(node).1)
        }
    };
    let mut boxes = visible_nodes(diagram);
    boxes.sort_by(|a, b| {
        axes(a)
            .0
            .total_cmp(&axes(b).0)
            .then_with(|| a.id.cmp(&b.id))
    });

    let mut layers: Vec<Vec<&Node>> = Vec::new();
    let mut layer_end = f64::NEG_INFINITY;
    for node in boxes {
        let (start, end, _) = axes(node);
        match layers.last_mut() {
            Some(layer) if start < layer_end => {
                layer.push(node);
                layer_end = layer_end.max(end);
            }
            _ => {
                layers.push(vec![node]);
                layer_end = end;
            }
        }
    }

    let mut order = Vec::new();
    for mut layer in layers {
        layer.sort_by(|a, b| {
            axes(a)
                .2
                .total_cmp(&axes(b).2)
                .then_with(|| a.id.cmp(&b.id))
        });
        order.extend(layer.into_iter().map(|node| node.id.clone()));
    }
    order
}

fn step_in_reading_order(
    diagram: &Diagram,
    current: Option<&str>,
    forward: bool,
) -> Option<String> {
    let order = reading_order(diagram);
    if order.is_empty() {
        return None;
    }
    let position = current.and_then(|id| order.iter().position(|other| other == id));
    let index = match (position, forward) {
        (None, true) => 0,
        (None, false) => order.len() - 1,
        (Some(at), true) => (at + 1) % order.len(),
        (Some(at), false) => (at + order.len() - 1) % order.len(),
    };
    Some(order[index].clone())
}

/// The box after `current` in reading order (Tab), wrapping from the last to the first. From
/// `None`, or an id that is not a visible box, it gives the first box. `None` when nothing is
/// visible.
pub fn next_in_reading_order(diagram: &Diagram, current: Option<&str>) -> Option<String> {
    step_in_reading_order(diagram, current, true)
}

/// The box before `current` in reading order (Shift-Tab), wrapping from the first to the last.
/// From `None`, or an id that is not a visible box, it gives the last box. `None` when nothing is
/// visible.
pub fn prev_in_reading_order(diagram: &Diagram, current: Option<&str>) -> Option<String> {
    step_in_reading_order(diagram, current, false)
}

/// The visible box nearest to `from` in an arrow direction.
///
/// A candidate must have its center inside the 90 degree cone around the direction, seen from the
/// center of `from` (within 45 degrees of the axis, edges included). Among those the lowest score
/// wins, where score is `distance * (1 + angle / (pi / 4))`: the distance between centers, made
/// worse the further the candidate is off the axis. Equal scores go to the lower id. `None` when
/// `from` is not a visible box or the cone holds no box.
pub fn nearest_in_direction(diagram: &Diagram, from: &str, dir: NavDirection) -> Option<String> {
    let origin = node_of(diagram, from).filter(|node| is_visible(diagram, node))?;
    let (ox, oy) = center(origin);
    let mut best: Option<(f64, &Node)> = None;
    for node in visible_nodes(diagram) {
        if node.id == origin.id {
            continue;
        }
        let (cx, cy) = center(node);
        let (dx, dy) = (cx - ox, cy - oy);
        let (along, across) = match dir {
            NavDirection::Right => (dx, dy),
            NavDirection::Left => (-dx, dy),
            NavDirection::Down => (dy, dx),
            NavDirection::Up => (-dy, dx),
        };
        if along <= 0.0 || across.abs() > along {
            continue;
        }
        let angle = across.abs().atan2(along);
        let score = dx.hypot(dy) * (1.0 + angle / FRAC_PI_4);
        let better = match best {
            None => true,
            Some((best_score, best_node)) => {
                score < best_score || (score == best_score && node.id < best_node.id)
            }
        };
        if better {
            best = Some((score, node));
        }
    }
    best.map(|(_, node)| node.id.clone())
}

fn visible_ids(diagram: &Diagram) -> HashSet<&str> {
    visible_nodes(diagram)
        .into_iter()
        .map(|node| node.id.as_str())
        .collect()
}

/// The arrows leaving the box, in the order of `diagram.edges`, whose other end is a visible box.
/// Empty when `id` is not a visible box.
pub fn edges_out<'a>(diagram: &'a Diagram, id: &str) -> Vec<&'a Edge> {
    let visible = visible_ids(diagram);
    if !visible.contains(id) {
        return Vec::new();
    }
    diagram
        .edges
        .iter()
        .filter(|edge| edge.from_node == id && visible.contains(edge.to_node.as_str()))
        .collect()
}

/// The arrows entering the box, in the order of `diagram.edges`, whose other end is a visible box.
/// Empty when `id` is not a visible box.
pub fn edges_in<'a>(diagram: &'a Diagram, id: &str) -> Vec<&'a Edge> {
    let visible = visible_ids(diagram);
    if !visible.contains(id) {
        return Vec::new();
    }
    diagram
        .edges
        .iter()
        .filter(|edge| edge.to_node == id && visible.contains(edge.from_node.as_str()))
        .collect()
}

/// The id of the box's parent group, when it has one that exists in the diagram.
pub fn parent(diagram: &Diagram, id: &str) -> Option<String> {
    let node = node_of(diagram, id)?;
    let parent = parent_id(node)?;
    node_of(diagram, parent).map(|node| node.id.clone())
}

/// The first direct child of the box in reading order. A collapsed box has no visible children, so
/// it gives `None`, as does a box with no children or an unknown id.
pub fn first_child(diagram: &Diagram, id: &str) -> Option<String> {
    let node = node_of(diagram, id)?;
    if is_collapsed(node) {
        return None;
    }
    reading_order(diagram).into_iter().find(|candidate| {
        node_of(diagram, candidate).and_then(parent_id) == Some(id) && candidate != id
    })
}

/// Every visible box once, in the order the main flow of the diagram runs.
///
/// A topological order over `call` and `async` arrows (an arrow with no style counts as `call`;
/// `data` and unknown styles are ignored; arrows to or from hidden boxes and self loops are
/// ignored). It starts from the boxes nothing points at and, among the boxes ready at any moment,
/// takes the earliest in reading order. A queue box is an ordinary box in this order. When every
/// box left is waiting on another (a cycle), the earliest left in reading order is taken and the
/// walk goes on.
pub fn primary_flow(diagram: &Diagram) -> Vec<String> {
    let order = reading_order(diagram);
    let rank: HashMap<&str, usize> = order
        .iter()
        .enumerate()
        .map(|(index, id)| (id.as_str(), index))
        .collect();

    let mut successors: Vec<Vec<usize>> = vec![Vec::new(); order.len()];
    let mut waiting = vec![0usize; order.len()];
    for edge in &diagram.edges {
        let style = edge.bongos.as_ref().and_then(|meta| meta.style.as_ref());
        if !matches!(style, None | Some(EdgeStyle::Call) | Some(EdgeStyle::Async)) {
            continue;
        }
        let (Some(&from), Some(&to)) = (
            rank.get(edge.from_node.as_str()),
            rank.get(edge.to_node.as_str()),
        ) else {
            continue;
        };
        if from == to {
            continue;
        }
        successors[from].push(to);
        waiting[to] += 1;
    }

    let mut done = vec![false; order.len()];
    let mut flow = Vec::with_capacity(order.len());
    while flow.len() < order.len() {
        let next = (0..order.len())
            .find(|&index| !done[index] && waiting[index] == 0)
            .or_else(|| (0..order.len()).find(|&index| !done[index]));
        let Some(index) = next else { break };
        done[index] = true;
        flow.push(order[index].clone());
        for &to in &successors[index] {
            waiting[to] = waiting[to].saturating_sub(1);
        }
    }
    flow
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::{DiagramMeta, EdgeMeta, Kind, NodeMeta, NodeType};

    // Whether the box is a queue.
    fn is_queue(node: &Node) -> bool {
        node.bongos
            .as_ref()
            .and_then(|meta| meta.kind.as_ref())
            .is_some_and(|kind| *kind == Kind::Queue)
    }

    fn boxed(id: &str, x: i64, y: i64) -> Node {
        Node::new(id, NodeType::Text, x, y, 100, 50)
    }

    fn child_of(mut node: Node, parent: &str) -> Node {
        node.bongos.get_or_insert_with(NodeMeta::default).parent = Some(parent.to_string());
        node
    }

    fn collapsed(mut node: Node, value: bool) -> Node {
        node.bongos.get_or_insert_with(NodeMeta::default).collapsed = Some(value);
        node
    }

    fn queue(mut node: Node) -> Node {
        node.bongos.get_or_insert_with(NodeMeta::default).kind = Some(Kind::Queue);
        node
    }

    fn edge(id: &str, from: &str, to: &str, style: Option<EdgeStyle>) -> Edge {
        let mut edge = Edge::new(id, from, to);
        if style.is_some() {
            edge.bongos = Some(EdgeMeta {
                style,
                ..EdgeMeta::default()
            });
        }
        edge
    }

    fn diagram(nodes: Vec<Node>, edges: Vec<Edge>) -> Diagram {
        Diagram {
            nodes,
            edges,
            ..Diagram::default()
        }
    }

    fn strs(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|id| id.to_string()).collect()
    }

    fn grid() -> Diagram {
        // Two layers of two boxes; ids deliberately not in position order.
        diagram(
            vec![
                boxed("d", 300, 100),
                boxed("a", 0, 0),
                boxed("c", 300, 0),
                boxed("b", 0, 100),
            ],
            vec![],
        )
    }

    #[test]
    fn tab_visits_every_visible_box_once_and_wraps() {
        let diagram = grid();
        assert_eq!(reading_order(&diagram), strs(&["a", "b", "c", "d"]));
        let mut seen = Vec::new();
        let mut current: Option<String> = None;
        for _ in 0..4 {
            current = next_in_reading_order(&diagram, current.as_deref());
            seen.push(current.clone().unwrap());
        }
        assert_eq!(seen, strs(&["a", "b", "c", "d"]));
        assert_eq!(next_in_reading_order(&diagram, Some("d")).unwrap(), "a");
        assert_eq!(prev_in_reading_order(&diagram, None).unwrap(), "d");
        assert_eq!(prev_in_reading_order(&diagram, Some("a")).unwrap(), "d");
        assert_eq!(prev_in_reading_order(&diagram, Some("c")).unwrap(), "b");
    }

    #[test]
    fn reading_order_follows_the_down_direction() {
        let mut diagram = grid();
        diagram.bongos = Some(DiagramMeta {
            direction: Some(Direction::Down),
            ..DiagramMeta::default()
        });
        // Layers are now rows: y 0 (a, c) then y 100 (b, d), left to right in each.
        assert_eq!(reading_order(&diagram), strs(&["a", "c", "b", "d"]));
    }

    #[test]
    fn empty_diagram_has_no_next_box() {
        let diagram = Diagram::default();
        assert!(reading_order(&diagram).is_empty());
        assert_eq!(next_in_reading_order(&diagram, None), None);
        assert_eq!(prev_in_reading_order(&diagram, None), None);
        assert!(primary_flow(&diagram).is_empty());
    }

    #[test]
    fn an_unknown_current_box_starts_the_cycle() {
        let diagram = grid();
        assert_eq!(next_in_reading_order(&diagram, Some("zz")).unwrap(), "a");
        assert_eq!(prev_in_reading_order(&diagram, Some("zz")).unwrap(), "d");
    }

    #[test]
    fn arrow_right_picks_the_nearest_box_in_the_cone() {
        let diagram = diagram(
            vec![
                boxed("from", 0, 0),
                boxed("near", 200, 0),
                boxed("far", 600, 0),
                // Up and to the right, steeper than 45 degrees: outside the cone.
                boxed("steep", 120, -400),
                boxed("left", -300, 0),
            ],
            vec![],
        );
        assert_eq!(
            nearest_in_direction(&diagram, "from", NavDirection::Right).unwrap(),
            "near"
        );
        assert_eq!(
            nearest_in_direction(&diagram, "from", NavDirection::Left).unwrap(),
            "left"
        );
        assert_eq!(
            nearest_in_direction(&diagram, "from", NavDirection::Up).unwrap(),
            "steep"
        );
    }

    #[test]
    fn a_box_outside_the_cone_is_not_picked() {
        let diagram = diagram(
            vec![
                boxed("from", 0, 0),
                boxed("below", 0, 300),
                boxed("steep", 100, 400),
            ],
            vec![],
        );
        assert_eq!(
            nearest_in_direction(&diagram, "from", NavDirection::Right),
            None
        );
        assert_eq!(
            nearest_in_direction(&diagram, "from", NavDirection::Up),
            None
        );
        assert_eq!(
            nearest_in_direction(&diagram, "from", NavDirection::Down).unwrap(),
            "below"
        );
    }

    #[test]
    fn the_angle_weights_the_distance() {
        // "aligned" is further away but on the axis; "off" is closer but 40 degrees off it.
        let diagram = diagram(
            vec![
                boxed("from", 0, 0),
                boxed("aligned", 400, 0),
                boxed("off", 250, 210),
            ],
            vec![],
        );
        assert_eq!(
            nearest_in_direction(&diagram, "from", NavDirection::Right).unwrap(),
            "aligned"
        );
    }

    #[test]
    fn navigation_from_a_missing_box_finds_nothing() {
        let diagram = grid();
        assert_eq!(
            nearest_in_direction(&diagram, "zz", NavDirection::Right),
            None
        );
        assert!(edges_out(&diagram, "zz").is_empty());
        assert_eq!(parent(&diagram, "zz"), None);
        assert_eq!(first_child(&diagram, "zz"), None);
    }

    #[test]
    fn follow_out_returns_both_arrows_in_document_order() {
        let diagram = diagram(
            vec![boxed("a", 0, 0), boxed("b", 200, 0), boxed("c", 200, 100)],
            vec![
                edge("e1", "a", "c", None),
                edge("e2", "b", "c", None),
                edge("e3", "a", "b", Some(EdgeStyle::Data)),
            ],
        );
        let out: Vec<&str> = edges_out(&diagram, "a")
            .iter()
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(out, vec!["e1", "e3"]);
        let into: Vec<&str> = edges_in(&diagram, "c")
            .iter()
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(into, vec!["e1", "e2"]);
    }

    #[test]
    fn primary_flow_follows_call_and_async_through_a_queue() {
        // Reading order would put "consumer" first (top); the flow must not.
        let diagram = diagram(
            vec![
                boxed("consumer", 600, 0),
                queue(boxed("queue", 300, 0)),
                boxed("caller", 0, 0),
                boxed("logger", 300, 200),
            ],
            vec![
                edge("e1", "caller", "queue", Some(EdgeStyle::Call)),
                edge("e2", "queue", "consumer", Some(EdgeStyle::Async)),
                edge("e3", "consumer", "logger", Some(EdgeStyle::Data)),
            ],
        );
        assert!(is_queue(&diagram.nodes[1]));
        assert_eq!(
            primary_flow(&diagram),
            strs(&["caller", "queue", "logger", "consumer"])
        );
    }

    #[test]
    fn primary_flow_breaks_a_cycle_by_reading_order() {
        let diagram = diagram(
            vec![boxed("a", 0, 0), boxed("b", 200, 0), boxed("c", 400, 0)],
            vec![
                edge("e1", "a", "b", None),
                edge("e2", "b", "c", Some(EdgeStyle::Call)),
                edge("e3", "c", "a", Some(EdgeStyle::Async)),
            ],
        );
        assert_eq!(primary_flow(&diagram), strs(&["a", "b", "c"]));
    }

    #[test]
    fn primary_flow_ignores_data_edges_and_lists_loose_boxes() {
        let diagram = diagram(
            vec![boxed("a", 0, 0), boxed("b", 200, 0), boxed("c", 400, 0)],
            vec![edge("e1", "c", "a", Some(EdgeStyle::Data))],
        );
        assert_eq!(primary_flow(&diagram), strs(&["a", "b", "c"]));
    }

    #[test]
    fn collapsed_children_are_skipped_and_reachable_after_expand() {
        let build = |is_collapsed: bool| {
            diagram(
                vec![
                    collapsed(boxed("group", 0, 0), is_collapsed),
                    child_of(boxed("kid1", 200, 0), "group"),
                    child_of(boxed("kid2", 200, 100), "group"),
                    child_of(boxed("grandkid", 400, 0), "kid1"),
                    boxed("other", 600, 0),
                ],
                vec![edge("e1", "group", "kid1", None)],
            )
        };

        let closed = build(true);
        assert_eq!(reading_order(&closed), strs(&["group", "other"]));
        assert_eq!(
            next_in_reading_order(&closed, Some("group")).unwrap(),
            "other"
        );
        assert_eq!(
            nearest_in_direction(&closed, "group", NavDirection::Right).unwrap(),
            "other"
        );
        assert!(edges_out(&closed, "group").is_empty());
        assert_eq!(first_child(&closed, "group"), None);
        assert_eq!(primary_flow(&closed), strs(&["group", "other"]));

        let open = build(false);
        assert_eq!(
            reading_order(&open),
            strs(&["group", "kid1", "kid2", "grandkid", "other"])
        );
        assert_eq!(first_child(&open, "group").unwrap(), "kid1");
        assert_eq!(parent(&open, "grandkid").unwrap(), "kid1");
        assert_eq!(edges_out(&open, "group").len(), 1);
        assert_eq!(
            nearest_in_direction(&open, "group", NavDirection::Right).unwrap(),
            "kid1"
        );
    }

    #[test]
    fn a_parent_cycle_or_missing_parent_does_not_hide_or_hang() {
        let diagram = diagram(
            vec![
                child_of(boxed("a", 0, 0), "b"),
                child_of(boxed("b", 200, 0), "a"),
                child_of(boxed("orphan", 400, 0), "nowhere"),
            ],
            vec![],
        );
        assert_eq!(reading_order(&diagram), strs(&["a", "b", "orphan"]));
        assert_eq!(parent(&diagram, "orphan"), None);
        assert_eq!(parent(&diagram, "a").unwrap(), "b");
        assert_eq!(first_child(&diagram, "a").unwrap(), "b");
    }
}
