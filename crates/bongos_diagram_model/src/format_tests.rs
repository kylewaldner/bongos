use serde_json::{Value, json};

use super::*;

const FOREIGN: &str = include_str!("../test-fixtures/foreign.canvas");
const BONGOS: &str = include_str!("../test-fixtures/bongos.canvas");

fn json_of(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn node<'a>(diagram: &'a Diagram, id: &str) -> &'a Node {
    diagram.nodes.iter().find(|node| node.id == id).unwrap()
}

#[test]
fn a_file_from_another_tool_opens_with_unbound_boxes() {
    let diagram = parse("diagrams/other.canvas", FOREIGN).unwrap();
    assert_eq!(diagram.nodes.len(), 4);
    assert_eq!(diagram.edges.len(), 2);
    assert!(diagram.bongos.is_none());
    assert!(diagram.nodes.iter().all(|node| node.bongos.is_none()));
    assert!(diagram.edges.iter().all(|edge| edge.bongos.is_none()));

    assert_eq!(node(&diagram, "t1").title(), "Plan");
    assert_eq!(node(&diagram, "f1").title(), "notes/design.md");
    assert_eq!(node(&diagram, "l1").title(), "https://example.com/docs");
    assert_eq!(node(&diagram, "g1").title(), "Cluster");
    assert_eq!(diagram.edges[0].label_text(), "see");
    assert_eq!(diagram.edges[1].label_text(), "");
}

#[test]
fn rendering_a_file_from_another_tool_keeps_every_unknown_key() {
    let diagram = parse("diagrams/other.canvas", FOREIGN).unwrap();
    let before = json_of(FOREIGN);
    let after = json_of(&render(&diagram));

    for key in ["metadata", "viewport", "zzz"] {
        assert_eq!(after[key], before[key], "top-level {key}");
    }
    for index in 0..4 {
        let id = before["nodes"][index]["id"].as_str().unwrap();
        let rendered = after["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["id"] == id)
            .unwrap();
        // Everything the file had is still there, with the same value.
        for (key, value) in before["nodes"][index].as_object().unwrap() {
            assert_eq!(&rendered[key], value, "node {id} key {key}");
        }
        assert!(rendered.get("bongos").is_none());
    }
    for index in 0..2 {
        let id = before["edges"][index]["id"].as_str().unwrap();
        let rendered = after["edges"]
            .as_array()
            .unwrap()
            .iter()
            .find(|edge| edge["id"] == id)
            .unwrap();
        for (key, value) in before["edges"][index].as_object().unwrap() {
            assert_eq!(&rendered[key], value, "edge {id} key {key}");
        }
    }
}

#[test]
fn a_bongos_file_round_trips_byte_for_byte() {
    let diagram = parse("diagrams/b.canvas", BONGOS).unwrap();
    assert_eq!(render(&diagram), BONGOS);

    let meta = diagram.bongos.as_ref().unwrap();
    assert_eq!(meta.version, 1);
    assert_eq!(meta.kind, Some(DiagramKind::Review));
    assert_eq!(meta.direction, Some(Direction::Down));
    assert_eq!(
        meta.generated_from.as_ref().unwrap().workflow.as_deref(),
        Some("explain-pr")
    );

    let a1 = node(&diagram, "a1").bongos.as_ref().unwrap();
    assert_eq!(a1.kind, Some(Kind::Function));
    let code = a1.code.as_ref().unwrap();
    assert_eq!((code.start_line, code.end_line), (10, 24));
    assert_eq!(code.state, BindingState::Ok);
    assert_eq!(code.proposal, Some((10, 30)));
    assert_eq!(code.snippet.len(), 3);

    let a2 = node(&diagram, "a2").bongos.as_ref().unwrap();
    let hunks = a2.hunks.as_ref().unwrap();
    assert_eq!(hunks.pr.to_string(), "acme/widgets#12");
    assert_eq!(hunks.hunks.len(), 2);
    assert_eq!(hunks.hunks[1].side, Side::Left);
    assert!(a2.collapsed && a2.proposed && !a2.pinned);

    assert_eq!(
        node(&diagram, "q1").bongos.as_ref().unwrap().kind,
        Some(Kind::Other("widget".to_string()))
    );
    assert_eq!(
        node(&diagram, "q1")
            .bongos
            .as_ref()
            .unwrap()
            .code
            .as_ref()
            .unwrap()
            .state,
        BindingState::Stale
    );
    assert_eq!(
        diagram.edges[0].bongos.as_ref().unwrap().style,
        Some(EdgeStyle::Async)
    );
    assert_eq!(
        diagram.edges[1].bongos.as_ref().unwrap().style,
        Some(EdgeStyle::Other("pigeon".to_string()))
    );
}

#[test]
fn a_plain_reader_sees_every_title_and_edge_label() {
    let diagram = parse("diagrams/b.canvas", BONGOS).unwrap();
    let plain = json_of(&render(&diagram));

    let mut shown = Vec::new();
    for node in plain["nodes"].as_array().unwrap() {
        // Only the spec keys of JSON Canvas.
        let text = match node["type"].as_str().unwrap() {
            "text" => node["text"].as_str().unwrap().to_string(),
            "group" => node["label"].as_str().unwrap().to_string(),
            "file" => node["file"].as_str().unwrap().to_string(),
            _ => node["url"].as_str().unwrap().to_string(),
        };
        shown.push(text);
    }
    for title in ["Parse the request", "Handler", "Server", "Jobs"] {
        assert!(
            shown.iter().any(|text| text.contains(title)),
            "{title} is not shown in {shown:?}"
        );
    }
    let labels: Vec<&str> = plain["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|edge| edge["label"].as_str())
        .collect();
    assert_eq!(labels, ["calls"]);
}

#[test]
fn rendering_does_not_depend_on_the_order_of_nodes_and_edges() {
    let diagram = parse("diagrams/b.canvas", BONGOS).unwrap();
    let mut shuffled = diagram.clone();
    shuffled.nodes.reverse();
    shuffled.nodes.swap(0, 2);
    shuffled.edges.reverse();
    assert_ne!(shuffled.nodes[0].id, diagram.nodes[0].id);
    assert_eq!(render(&shuffled), render(&diagram));
}

#[test]
fn nodes_with_the_same_id_keep_their_order() {
    let mut diagram = Diagram::default();
    let mut first = Node::new("same", NodeType::Text, 0, 0, 10, 10);
    first.text = Some("first".to_string());
    let mut second = Node::new("same", NodeType::Text, 0, 0, 10, 10);
    second.text = Some("second".to_string());
    diagram.nodes = vec![first, second];
    let text = render(&diagram);
    assert!(text.find("first").unwrap() < text.find("second").unwrap());
}

#[test]
fn a_malformed_file_is_an_error_naming_the_path() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("broken.canvas");
    std::fs::write(&path, "{\n  \"nodes\": [\n    ]\n  \"edges\": []\n}\n").unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    let name = path.display().to_string();
    let error = parse(&name, &text).unwrap_err();
    assert_eq!(error.path(), name);
    assert!(
        error.to_string().starts_with(&format!("{name}: ")),
        "{error}"
    );
    assert!(error.to_string().contains("line 4"), "{error}");

    let error = parse("diagrams/a.canvas", "{\n  \"nodes\": [\n    ,\n").unwrap_err();
    assert_eq!(
        error.to_string(),
        "diagrams/a.canvas: expected value at line 3 column 5"
    );
}

#[test]
fn json_that_is_not_a_diagram_is_an_error_naming_the_path() {
    for text in [
        "[]",
        "null",
        "42",
        r#"{"nodes": {}}"#,
        r#"{"nodes": [{"id": "a"}]}"#,
        r#"{"nodes": [{"id": "a", "type": "text", "x": 0.5, "y": 0, "width": 1, "height": 1}]}"#,
        r#"{"nodes": [], "edges": [{"id": "e", "fromNode": "a"}]}"#,
        r#"{"bongos": {"version": "one"}}"#,
    ] {
        let error = parse("diagrams/a.canvas", text).unwrap_err();
        assert!(
            error.to_string().starts_with("diagrams/a.canvas: "),
            "{text}: {error}"
        );
    }
}

#[test]
fn empty_input_and_an_empty_object_are_an_empty_diagram() {
    for text in ["", "   \n\t\n", "{}", " { } \n"] {
        let diagram = parse("diagrams/a.canvas", text).unwrap();
        assert_eq!(diagram, Diagram::default(), "{text:?}");
    }
    let text = render(&Diagram::default());
    assert_eq!(text, "{\n  \"nodes\": [],\n  \"edges\": []\n}\n");
    assert_eq!(
        parse("diagrams/a.canvas", &text).unwrap(),
        Diagram::default()
    );
}

#[test]
fn unknown_kinds_and_styles_stay_lossless() {
    let kind: Kind = serde_json::from_value(json!("widget")).unwrap();
    assert_eq!(kind, Kind::Other("widget".to_string()));
    assert_eq!(serde_json::to_value(&kind).unwrap(), json!("widget"));
    let kind: Kind = serde_json::from_value(json!("queue")).unwrap();
    assert_eq!(kind, Kind::Queue);
    assert_eq!(
        serde_json::to_value(Kind::External).unwrap(),
        json!("external")
    );

    let style: EdgeStyle = serde_json::from_value(json!("pigeon")).unwrap();
    assert_eq!(style, EdgeStyle::Other("pigeon".to_string()));
    assert_eq!(serde_json::to_value(&style).unwrap(), json!("pigeon"));
    let style: EdgeStyle = serde_json::from_value(json!("data")).unwrap();
    assert_eq!(style, EdgeStyle::Data);

    let node_type: NodeType = serde_json::from_value(json!("canvas3d")).unwrap();
    assert_eq!(node_type, NodeType::Other("canvas3d".to_string()));
    let kind: DiagramKind = serde_json::from_value(json!("sketch")).unwrap();
    assert_eq!(serde_json::to_value(&kind).unwrap(), json!("sketch"));
    let direction: Direction = serde_json::from_value(json!("diagonal")).unwrap();
    assert_eq!(serde_json::to_value(&direction).unwrap(), json!("diagonal"));
}

#[test]
fn an_unknown_node_type_survives_a_round_trip() {
    let text = r#"{"nodes": [{"id": "n", "type": "canvas3d", "x": 1, "y": 2, "width": 3, "height": 4, "label": "Odd"}]}"#;
    let diagram = parse("diagrams/a.canvas", text).unwrap();
    assert_eq!(diagram.nodes[0].title(), "Odd");
    let rendered = render(&diagram);
    assert_eq!(json_of(&rendered)["nodes"][0]["type"], "canvas3d");
    assert_eq!(
        render(&parse("diagrams/a.canvas", &rendered).unwrap()),
        rendered
    );
}

#[test]
fn a_text_title_drops_leading_hashes_and_spaces() {
    let title = |text: &str| {
        let mut node = Node::new("n", NodeType::Text, 0, 0, 1, 1);
        node.text = Some(text.to_string());
        node.title()
    };
    assert_eq!(title("# One\ntwo"), "One");
    assert_eq!(title("###   Deep  \nmore"), "Deep");
    assert_eq!(title("plain"), "plain");
    assert_eq!(title("#"), "");
    assert_eq!(title(""), "");
    assert_eq!(Node::new("n", NodeType::Text, 0, 0, 1, 1).title(), "");
}

#[test]
fn unknown_keys_at_every_level_come_out_sorted_after_the_known_ones() {
    let text = r#"{"zeta": 1, "nodes": [{"z": {"b": 1, "a": 2}, "id": "n", "type": "text", "x": 0, "y": 0, "width": 1, "height": 1, "bongos": {"y": 1, "kind": "step", "code": {"state": "moved", "endLine": 2, "startLine": 1, "path": "a.rs", "x": 0}}}], "alpha": [1, {"d": 1, "c": 2}], "bongos": {"w": 1, "title": "T"}}"#;
    let diagram = parse("diagrams/a.canvas", text).unwrap();
    let rendered = render(&diagram);
    let order: Vec<usize> = ["\"nodes\"", "\"bongos\"", "\"alpha\"", "\"zeta\""]
        .iter()
        .map(|key| rendered.find(key).unwrap())
        .collect();
    assert!(order.windows(2).all(|pair| pair[0] < pair[1]), "{rendered}");
    assert!(rendered.find("\"c\"").unwrap() < rendered.find("\"d\"").unwrap());
    assert!(rendered.find("\"a\": 2").unwrap() < rendered.find("\"b\": 1").unwrap());
    assert!(rendered.find("\"path\"").unwrap() < rendered.find("\"startLine\"").unwrap());
    assert!(rendered.find("\"endLine\"").unwrap() < rendered.find("\"state\"").unwrap());
    // What render wrote reads back to the same text.
    assert_eq!(
        render(&parse("diagrams/a.canvas", &rendered).unwrap()),
        rendered
    );
}

#[test]
fn rendered_text_is_indented_with_two_spaces_and_ends_with_a_newline() {
    let diagram = parse("diagrams/b.canvas", BONGOS).unwrap();
    let rendered = render(&diagram);
    assert!(rendered.ends_with("}\n") && !rendered.ends_with("\n\n"));
    assert!(rendered.starts_with("{\n  \"nodes\": [\n    {\n      \"id\": \"a1\""));
}

#[test]
fn a_constructed_diagram_round_trips() {
    let mut diagram = Diagram::default();
    let mut node = Node::new("b", NodeType::File, -5, 7, 100, 50);
    node.file = Some("src/lib.rs".to_string());
    node.bongos = Some(NodeMeta {
        kind: Some(Kind::Class),
        code: Some(CodeBinding {
            path: "src/lib.rs".to_string(),
            start_line: 3,
            end_line: 9,
            symbol: None,
            snippet: Vec::new(),
            state: BindingState::Moved,
            proposal: None,
            extra: Extra::new(),
        }),
        ..NodeMeta::default()
    });
    diagram.nodes.push(node);
    diagram
        .nodes
        .push(Node::new("a", NodeType::Group, 0, 0, 10, 10));
    let mut edge = Edge::new("e", "a", "b");
    edge.bongos = Some(EdgeMeta {
        style: Some(EdgeStyle::Call),
        extra: Extra::new(),
    });
    diagram.edges.push(edge);
    diagram.bongos = Some(DiagramMeta::default());

    let rendered = render(&diagram);
    let mut sorted = diagram.clone();
    sorted.nodes.reverse();
    assert_eq!(parse("diagrams/a.canvas", &rendered).unwrap(), sorted);
    assert_eq!(
        render(&parse("diagrams/a.canvas", &rendered).unwrap()),
        rendered
    );
}
