use std::collections::HashMap;

use super::*;
use crate::format::{
    BindingState, CodeBinding, Edge, EdgeMeta, EdgeStyle, Kind, NodeMeta, NodeType,
};

fn boxed(id: &str, title: &str, meta: Option<NodeMeta>) -> Node {
    let mut node = Node::new(id, NodeType::Text, 0, 0, 160, 60);
    node.text = Some(format!("# {title}"));
    node.bongos = meta;
    node
}

fn diagram() -> Diagram {
    let reserve = boxed(
        "reserve-stock",
        "Reserve stock",
        Some(NodeMeta {
            kind: Some(Kind::Function),
            parent: Some("fulfil".to_string()),
            code: Some(CodeBinding {
                path: "src/Fulfil.kt".to_string(),
                start_line: 42,
                end_line: 60,
                symbol: None,
                snippet: None,
                state: Some(BindingState::Moved),
                proposal: None,
                extra: Default::default(),
            }),
            ..NodeMeta::default()
        }),
    );
    let mut edge = Edge::new("e1", "reserve-stock", "ship");
    edge.label = Some("when paid".to_string());
    edge.bongos = Some(EdgeMeta {
        style: Some(EdgeStyle::Call),
        extra: Default::default(),
    });
    Diagram {
        nodes: vec![
            reserve,
            boxed("ship", "Ship", None),
            boxed("fulfil", "Fulfil", None),
        ],
        edges: vec![edge, Edge::new("e2", "ship", "fulfil")],
        ..Diagram::default()
    }
}

fn notes() -> HashMap<String, NoteFacts> {
    HashMap::from([(
        "reserve-stock".to_string(),
        NoteFacts {
            path: "notes/flow/reserve-stock.md".to_string(),
            modified: Some(format_time(951_782_400 + 3_661)),
            text: "# Reserve stock\nfirst\n\n## 2000-02-29 (agent)\nsecond\n".to_string(),
        },
    )])
}

#[test]
fn the_listing_has_every_box_with_its_facts_and_the_boxes_without_notes() {
    let listing = build("flow", &diagram(), &notes());
    let text = render(&listing);
    for expected in [
        "Diagram flow: 3 boxes, 2 edges",
        "### Reserve stock (id: reserve-stock)",
        "kind: function",
        "parent: fulfil",
        "location: src/Fulfil.kt:42-60",
        "binding: moved",
        "note: notes/flow/reserve-stock.md",
        "modified: 2000-02-29 01:01:01 UTC",
        "    ## 2000-02-29 (agent)",
        "    second",
        "### Ship (id: ship)\nkind: text\nbinding: unbound\nnote: none",
        "reserve-stock -> ship (when paid, call)",
        "ship -> fulfil\n",
        "## Boxes without notes\nship\nfulfil\n",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in\n{text}");
    }
    assert_eq!(listing.without_notes(), ["ship", "fulfil"]);
}

#[test]
fn a_diagram_that_is_not_there_is_a_normal_no_diagrams_answer() {
    let listing = DiagramListing::none("flow");
    assert!(listing.boxes.is_empty());
    assert!(render(&listing).starts_with("No diagrams"));
}

#[test]
fn a_diagram_without_boxes_or_edges_lists_none() {
    let text = render(&build("empty", &Diagram::default(), &HashMap::new()));
    assert!(text.contains("## Edges\nnone\n"));
    assert!(text.ends_with("## Boxes without notes\nnone\n"));
}
