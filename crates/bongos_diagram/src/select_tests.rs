//! Selection over a fixture diagram, as strings and values: no UI.

use bongos_diagram_model::nav::NavDirection;
use bongos_diagram_model::{CodeBinding, Diagram, Edge, Node, NodeMeta, NodeType};

use super::*;

fn boxed(id: &str, x: i64, y: i64) -> Node {
    let mut node = Node::new(id, NodeType::Text, x, y, 160, 60);
    node.text = Some(format!("# Box {id}"));
    node
}

fn in_group(mut node: Node, group: &str) -> Node {
    node.bongos.get_or_insert_with(NodeMeta::default).parent = Some(group.to_string());
    node
}

/// Four boxes with arrows a → b, a → c and b → d, and a group g holding k1 and k2.
fn fixture() -> Diagram {
    let mut group = Node::new("g", NodeType::Group, 0, 400, 400, 200);
    group.label = Some("Group".to_string());
    Diagram {
        nodes: vec![
            boxed("a", 0, 0),
            boxed("b", 300, 0),
            boxed("c", 0, 150),
            boxed("d", 600, 0),
            group,
            in_group(boxed("k1", 20, 440), "g"),
            in_group(boxed("k2", 220, 440), "g"),
        ],
        edges: vec![
            Edge::new("ab", "a", "b"),
            Edge::new("ac", "a", "c"),
            Edge::new("bd", "b", "d"),
        ],
        ..Diagram::default()
    }
}

#[test]
fn moves_go_where_the_navigation_says() {
    let diagram = fixture();
    let go = |from: Option<&str>, to: Move| step(&diagram, from, to);
    assert_eq!(
        go(Some("a"), Move::Toward(NavDirection::Right)).unwrap(),
        "b"
    );
    assert_eq!(
        go(Some("b"), Move::Toward(NavDirection::Left)).unwrap(),
        "a"
    );
    assert_eq!(
        go(Some("a"), Move::Toward(NavDirection::Down)).unwrap(),
        "c"
    );
    assert_eq!(go(Some("c"), Move::Toward(NavDirection::Up)).unwrap(), "a");
    assert_eq!(go(Some("k1"), Move::Parent).unwrap(), "g");
    assert_eq!(go(Some("g"), Move::FirstChild).unwrap(), "k1");
    assert_eq!(go(None, Move::Parent), None);
    assert!(go(None, Move::Next).is_some());
}

#[test]
fn following_an_arrow_goes_straight_or_offers_a_pick() {
    let diagram = fixture();
    assert_eq!(follow(&diagram, "b", true), Follow::One("d".to_string()));
    assert_eq!(follow(&diagram, "d", false), Follow::One("b".to_string()));
    assert_eq!(follow(&diagram, "d", true), Follow::Nowhere);
    let Follow::Several(choices) = follow(&diagram, "a", true) else {
        panic!("a has two arrows out");
    };
    let targets: Vec<&str> = choices.iter().map(|c| c.target.as_str()).collect();
    assert_eq!(targets, ["b", "c"]);
    assert_eq!(choices[0].label, "→ Box b");
    assert_eq!(choices[0].edge, "ab");
}

#[test]
fn collapse_edits_touch_only_groups_that_change() {
    let mut diagram = fixture();
    assert_eq!(
        collapse_edits(&diagram, "g", true),
        vec![DiagramEdit::SetCollapsed {
            id: "g".to_string(),
            collapsed: true
        }]
    );
    assert!(
        collapse_edits(&diagram, "g", false).is_empty(),
        "already open"
    );
    assert!(
        collapse_edits(&diagram, "a", true).is_empty(),
        "holds no box"
    );
    assert_eq!(collapse_all_edits(&diagram, true).len(), 1);
    let edits = collapse_all_edits(&diagram, true);
    crate::store::edit::apply_all(&mut diagram, &edits).unwrap();
    assert!(!visible_ids(&diagram).contains("k1"));
    assert_eq!(shown_or_group(&diagram, "k1").unwrap(), "g");
    assert_eq!(shown_or_group(&diagram, "a").unwrap(), "a");
    assert_eq!(shown_or_group(&diagram, "gone"), None);
    assert!(collapse_all_edits(&diagram, true).is_empty());
}

#[test]
fn placed_boxes_show_moved_and_pinned() {
    let diagram = fixture();
    let placed: Placed = [("b".to_string(), (330.0, 25.0))].into_iter().collect();
    let shown = with_placed(&diagram, &placed);
    let b = shown.nodes.iter().find(|node| node.id == "b").unwrap();
    assert_eq!((b.x(), b.y()), (330.0, 25.0));
    assert!(b.bongos.as_ref().unwrap().is_pinned());
    assert_eq!(b.x.as_i64(), Some(330), "whole numbers stay whole");
    let a = shown.nodes.iter().find(|node| node.id == "a").unwrap();
    assert_eq!(a, &diagram.nodes[0]);
}

#[test]
fn the_popover_summarizes_the_box() {
    let mut diagram = fixture();
    let meta = diagram.nodes[0]
        .bongos
        .get_or_insert_with(NodeMeta::default);
    meta.kind = Some(bongos_diagram_model::Kind::Function);
    meta.note = Some("notes/flow/a.md".to_string());
    meta.code = Some(CodeBinding {
        path: "src/a.rs".to_string(),
        start_line: 3,
        end_line: 9,
        symbol: None,
        snippet: None,
        state: Some(bongos_diagram_model::BindingState::Moved),
        proposal: None,
        extra: Default::default(),
    });
    let summary = summary(&diagram, "a").unwrap();
    assert_eq!(summary.title, "Box a");
    assert_eq!(summary.kind, "function");
    assert_eq!(summary.binding.as_deref(), Some("src/a.rs:3-9 (moved)"));
    assert_eq!(summary.note.as_deref(), Some("notes/flow/a.md"));
    let plain = super::summary(&diagram, "b").unwrap();
    assert_eq!((plain.kind.as_str(), plain.binding), ("box", None));
    assert!(super::summary(&diagram, "zz").is_none());
}

#[test]
fn a_note_excerpt_skips_the_heading_and_header_and_is_cut() {
    let text =
        "# Reserve stock\ndiagram: diagrams/flow.canvas · box: a\n\nFirst line.\nSecond line.\n";
    assert_eq!(note_excerpt(text), "First line. Second line.");
    let long = format!("# T\n{}", "word ".repeat(100));
    let excerpt = note_excerpt(&long);
    assert_eq!(excerpt.chars().count(), EXCERPT_CHARS);
    assert!(excerpt.ends_with('…'));
    assert_eq!(note_excerpt(""), "");
}
