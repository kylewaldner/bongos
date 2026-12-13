use super::*;
use crate::format::{Direction, EdgeMeta, Kind, NodeMeta, NodeType};

pub(crate) fn boxed(id: &str, title: &str, kind: Option<Kind>, x: i64, y: i64) -> Node {
    let mut node = Node::new(id, NodeType::Text, x, y, 160, 64);
    node.text = Some(title.to_string());
    node.bongos = Some(NodeMeta {
        kind,
        ..NodeMeta::default()
    });
    node
}

pub(crate) fn member(mut node: Node, group: &str) -> Node {
    node.bongos.get_or_insert_with(NodeMeta::default).parent = Some(group.to_string());
    node
}

pub(crate) fn group(id: &str, label: &str, x: i64, y: i64) -> Node {
    let mut node = Node::new(id, NodeType::Group, x, y, 400, 300);
    node.label = Some(label.to_string());
    node
}

pub(crate) fn arrow(id: &str, from: &str, to: &str, label: &str, style: Option<EdgeStyle>) -> Edge {
    let mut edge = Edge::new(id, from, to);
    if !label.is_empty() {
        edge.label = Some(label.to_string());
    }
    edge.bongos = style.map(|style| EdgeMeta {
        style: Some(style),
        ..EdgeMeta::default()
    });
    edge
}

fn sketch() -> Diagram {
    let mut diagram = Diagram::new_freeform("Checkout flow", Direction::Right);
    let mut b3 = member(boxed("b3", "Charge", Some(Kind::Function), 600, 0), "g2");
    b3.bongos.as_mut().unwrap().bound_by = Some("agent".into());
    diagram.nodes = vec![
        group("g1", "Front", 0, 0),
        group("g2", "Back", 500, 0),
        member(boxed("b1", "Cart", Some(Kind::Class), 0, 0), "g1"),
        member(boxed("b2", "Pay page", Some(Kind::Step), 200, 0), "g1"),
        b3,
        member(boxed("b4", "Ledger", Some(Kind::Db), 800, 0), "g2"),
        boxed("b5", "Mailer", Some(Kind::Service), 600, 200),
        boxed("b6", "Bank", Some(Kind::External), 1000, 0),
    ];
    diagram.edges = vec![
        arrow("e1", "b1", "b2", "open", None),
        arrow("e2", "b2", "b3", "submit", Some(EdgeStyle::Async)),
        arrow("e3", "b3", "b4", "write", Some(EdgeStyle::Data)),
        arrow("e4", "b3", "b6", "call", Some(EdgeStyle::Call)),
        arrow("e5", "b3", "b5", "notify", Some(EdgeStyle::Async)),
    ];
    diagram
}

fn notes() -> Vec<OutlineNote> {
    ["b1", "b3", "b6"]
        .iter()
        .map(|anchor| OutlineNote {
            anchor: anchor.to_string(),
            text: format!("about {anchor}\nsecond line"),
        })
        .collect()
}

#[test]
fn outline_lists_boxes_arrows_groups_and_notes() {
    let text = render(&sketch(), "diagrams/checkout.canvas", &notes());
    assert!(text.contains("# Outline: Checkout flow"));
    assert!(text.contains("Kind: freeform"));
    assert!(text.contains("Canvas: diagrams/checkout.canvas"));
    for (id, title) in [
        ("b1", "Cart"),
        ("b2", "Pay page"),
        ("b3", "Charge"),
        ("b4", "Ledger"),
        ("b5", "Mailer"),
        ("b6", "Bank"),
    ] {
        assert!(text.contains(&format!("- {id} \"{title}\"")), "{id}");
    }
    assert!(text.contains("- b3 \"Charge\" (kind: function, group: g2 \"Back\", bound by agent) near 600,0 (approximate)"));
    assert!(text.contains("- e1: b1 -> b2 \"open\" (solid)"));
    assert!(text.contains("- e2: b2 -> b3 \"submit\" (dashed)"));
    assert!(text.contains("- e3: b3 -> b4 \"write\" (dotted)"));
    assert!(text.contains("- g1 \"Front\": b1, b2"));
    assert!(text.contains("- g2 \"Back\": b3, b4"));
    assert!(text.contains("- on b1: about b1\n  second line\n"));
    assert!(text.contains("- on b3: about b3"));
    assert!(text.contains("- on b6: about b6"));
    assert!(!text.contains("Needs a decision"));
}

#[test]
fn outline_orders_boxes_by_arrow_flow() {
    let mut diagram = sketch();
    // The arrow flow puts b1 first although b0 is higher on the canvas.
    diagram
        .nodes
        .push(boxed("b0", "Late", Some(Kind::Step), 0, -100));
    diagram.edges.push(arrow("e0", "b1", "b0", "then", None));
    let text = render(&diagram, "d.canvas", &[]);
    let at = |id: &str| text.find(&format!("- {id} \"")).unwrap();
    assert!(at("b1") < at("b0"));
    assert!(at("b2") < at("b3"));
}

#[test]
fn outline_lists_missing_kind_and_label_under_needs_a_decision() {
    let mut diagram = Diagram::new_freeform("Sketch", Direction::Down);
    diagram.nodes = vec![
        boxed("a", "Alpha", None, 0, 0),
        boxed("b", "Beta", Some(Kind::Step), 0, 100),
    ];
    diagram.edges = vec![arrow("e1", "a", "b", "", None)];
    let text = render(&diagram, "d.canvas", &[]);
    let (_, decisions) = text.split_once("## Needs a decision").unwrap();
    assert!(decisions.contains("Box a has no kind"));
    assert!(decisions.contains("Arrow e1 has no label"));
    assert!(!decisions.contains("Box b"));
}

#[test]
fn outline_is_deterministic_on_cycles() {
    let mut diagram = Diagram::new_freeform("Loop", Direction::Right);
    diagram.nodes = vec![
        boxed("c", "C", Some(Kind::Step), 200, 0),
        boxed("a", "A", Some(Kind::Step), 0, 0),
        boxed("b", "B", Some(Kind::Step), 100, 0),
    ];
    diagram.edges = vec![
        arrow("e1", "a", "b", "x", None),
        arrow("e2", "b", "c", "x", None),
        arrow("e3", "c", "a", "x", None),
        arrow("e4", "a", "a", "self", None),
    ];
    let first = render(&diagram, "d.canvas", &[]);
    diagram.nodes.reverse();
    diagram.edges.reverse();
    assert_eq!(render(&diagram, "d.canvas", &[]), first);
    let at = |id: &str| first.find(&format!("- {id} \"")).unwrap();
    assert!(at("a") < at("b") && at("b") < at("c"));
}
