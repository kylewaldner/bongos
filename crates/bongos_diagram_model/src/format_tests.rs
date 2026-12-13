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
    assert_eq!(meta.version, Some(1));
    assert_eq!(meta.version(), 1);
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
    assert_eq!(code.state, Some(BindingState::Ok));
    assert_eq!(code.state(), BindingState::Ok);
    assert_eq!(code.proposal, Some((10, 30)));
    assert_eq!(code.snippet().len(), 3);

    let a2 = node(&diagram, "a2").bongos.as_ref().unwrap();
    let hunks = a2.hunks.as_ref().unwrap();
    assert_eq!(hunks.pr_key().unwrap().to_string(), "acme/widgets#12");
    assert_eq!(hunks.hunks().len(), 2);
    assert_eq!(hunks.hunks()[1].side(), Some(Side::Left));
    assert!(a2.is_collapsed() && a2.is_proposed() && !a2.is_pinned());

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
            .state(),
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
        r#"{"nodes": [{"id": "a", "type": "text", "x": "left", "y": 0, "width": 1, "height": 1}]}"#,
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
            snippet: None,
            state: Some(BindingState::Moved),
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

/// Parses `text`, renders it, and checks the rendering holds exactly the JSON the text held and is
/// itself a fixed point of parse then render.
fn assert_kept(text: &str) -> String {
    let rendered = render(&parse("diagrams/a.canvas", text).unwrap());
    assert_eq!(json_of(&rendered), json_of(text), "{rendered}");
    assert_eq!(
        render(&parse("diagrams/a.canvas", &rendered).unwrap()),
        rendered
    );
    rendered
}

#[test]
fn unknown_keys_inside_every_bongos_object_survive() {
    let diagram = parse("diagrams/b.canvas", BONGOS).unwrap();
    let meta = diagram.bongos.as_ref().unwrap();
    assert_eq!(meta.extra["channel"], json!("main"));
    assert_eq!(
        meta.generated_from.as_ref().unwrap().extra["model"],
        json!("tiny")
    );
    let code = node(&diagram, "a1")
        .bongos
        .as_ref()
        .unwrap()
        .code
        .as_ref()
        .unwrap();
    assert_eq!(code.extra["lang"], json!("rust"));
    let hunks = node(&diagram, "a2")
        .bongos
        .as_ref()
        .unwrap()
        .hunks
        .as_ref()
        .unwrap();
    assert_eq!(hunks.extra["remote"], json!("origin"));
    assert_eq!(hunks.hunks()[0].extra["context"], json!(3));
    assert_eq!(hunks.pr["host"], json!("github.com"));
    assert_eq!(hunks.pr_key().unwrap().to_string(), "acme/widgets#12");

    assert_eq!(json_of(&render(&diagram)), json_of(BONGOS));
}

#[test]
fn an_unreadable_pull_request_reference_still_opens_and_keeps_its_keys() {
    let text = r#"{"nodes": [{"id": "n", "type": "text", "x": 0, "y": 0, "width": 1, "height": 1, "bongos": {"hunks": {"pr": {"owner": "a b", "repo": "w", "number": 0, "mirror": [1, 2]}, "head": "abc", "hunks": []}}}], "edges": []}"#;
    let diagram = parse("diagrams/a.canvas", text).unwrap();
    let hunks = diagram.nodes[0]
        .bongos
        .as_ref()
        .unwrap()
        .hunks
        .as_ref()
        .unwrap();
    assert!(hunks.pr_key().is_none());
    assert_eq!(hunks.pr["mirror"], json!([1, 2]));
    assert_kept(text);
}

#[test]
fn nulls_empty_values_false_flags_and_missing_keys_are_written_back_as_read() {
    let node = r#"{"id": "n", "type": "text", "x": 0, "y": 0, "width": 1, "height": 1, "color": null, "label": null, "text": null, "url": null, "bongos": {"kind": null, "note": null, "code": {"path": "a.rs", "startLine": 1, "endLine": 2, "snippet": [], "proposal": null, "state": null, "symbol": null}, "hunks": {"pr": {"owner": "acme", "repo": "w", "number": 3}, "head": "abc", "hunks": null}, "collapsed": false, "pinned": false, "proposed": false}}"#;
    let other =
        r#"{"id": "m", "type": "group", "x": 1, "y": 1, "width": 1, "height": 1, "bongos": null}"#;
    let edge = r#"{"id": "e", "fromNode": "n", "toNode": "m", "label": null, "color": null, "fromSide": null, "bongos": null}"#;
    assert_kept(&format!(
        r#"{{"nodes": [{other}, {node}], "edges": [{edge}], "bongos": null}}"#
    ));

    for meta in [
        "{}",
        r#"{"version": null}"#,
        r#"{"title": null, "kind": null, "generatedFrom": null, "note": null}"#,
        r#"{"generatedFrom": {}}"#,
    ] {
        assert_kept(&format!(
            r#"{{"nodes": [], "edges": [], "bongos": {meta}}}"#
        ));
    }
    let rendered = assert_kept(r#"{"nodes": [], "edges": [], "bongos": {}}"#);
    assert!(!rendered.contains("version"), "{rendered}");

    let text = format!(r#"{{"nodes": [{node}], "edges": []}}"#);
    let diagram = parse("diagrams/a.canvas", &text).unwrap();
    let meta = diagram.nodes[0].bongos.as_ref().unwrap();
    assert_eq!(
        (meta.collapsed, meta.pinned, meta.proposed),
        (Some(false), Some(false), Some(false))
    );
    assert!(!meta.is_collapsed() && !meta.is_pinned() && !meta.is_proposed());
    let code = meta.code.as_ref().unwrap();
    assert_eq!(code.snippet, Some(Vec::new()));
    assert!(code.snippet().is_empty());
}

#[test]
fn an_absent_state_version_and_flags_stay_absent() {
    let text = r#"{"nodes": [{"id": "n", "type": "text", "x": 0, "y": 0, "width": 1, "height": 1, "bongos": {"code": {"path": "a.rs", "startLine": 1, "endLine": 2}}}], "edges": [], "bongos": {"title": "T"}}"#;
    let diagram = parse("diagrams/a.canvas", text).unwrap();
    let meta = diagram.bongos.as_ref().unwrap();
    assert_eq!((meta.version, meta.version()), (None, 1));
    let node_meta = diagram.nodes[0].bongos.as_ref().unwrap();
    assert_eq!(node_meta.collapsed, None);
    let code = node_meta.code.as_ref().unwrap();
    assert_eq!((code.state.clone(), code.state()), (None, BindingState::Ok));
    assert_eq!(code.snippet, None);
    let rendered = assert_kept(text);
    for key in ["state", "version", "snippet", "collapsed"] {
        assert!(!rendered.contains(key), "{key} in {rendered}");
    }

    // A diagram made by this model says its version, and reads back the same.
    let made = DiagramMeta::default();
    assert_eq!(made.version, Some(1));
    assert!(
        render(&Diagram {
            bongos: Some(made),
            ..Diagram::default()
        })
        .contains("\"version\": 1")
    );
}

#[test]
fn a_value_set_after_a_null_was_read_wins_over_the_null() {
    let text = r#"{"nodes": [{"id": "n", "type": "text", "x": 0, "y": 0, "width": 1, "height": 1, "color": null, "bongos": null}], "edges": []}"#;
    let mut diagram = parse("diagrams/a.canvas", text).unwrap();
    diagram.nodes[0].color = Some("4".to_string());
    diagram.nodes[0].bongos = Some(NodeMeta::default());
    let rendered = render(&diagram);
    let value = json_of(&rendered);
    assert_eq!(value["nodes"][0]["color"], json!("4"));
    assert_eq!(value["nodes"][0]["bongos"], json!({}));
    assert!(!rendered.contains("null"), "{rendered}");
}

#[test]
fn an_unknown_state_and_a_lowercase_side_open_and_stay_as_written() {
    let text = r#"{"nodes": [{"id": "n", "type": "text", "x": 0, "y": 0, "width": 1, "height": 1, "bongos": {"code": {"path": "a.rs", "startLine": 1, "endLine": 2, "state": "orphaned"}, "hunks": {"pr": {"owner": "acme", "repo": "w", "number": 3}, "head": "abc", "hunks": [{"path": "a.rs", "side": "right", "newStart": 1, "newLen": 2}, {"path": "a.rs", "side": "BOTH", "newStart": 3, "newLen": 1}, {"path": "a.rs", "side": "LEFT", "newStart": 5, "newLen": 1}]}}}], "edges": []}"#;
    let diagram = parse("diagrams/a.canvas", text).unwrap();
    let meta = diagram.nodes[0].bongos.as_ref().unwrap();
    assert_eq!(
        meta.code.as_ref().unwrap().state(),
        BindingState::Other("orphaned".to_string())
    );
    let hunks = meta.hunks.as_ref().unwrap();
    assert_eq!(hunks.hunks()[0].side, "right");
    assert_eq!(hunks.hunks()[0].side(), None);
    assert_eq!(hunks.hunks()[1].side(), None);
    assert_eq!(hunks.hunks()[2].side(), Some(Side::Left));
    assert_kept(text);

    let state: BindingState = serde_json::from_value(json!("moved")).unwrap();
    assert_eq!(state, BindingState::Moved);
    assert_eq!(BindingState::default(), BindingState::Ok);
}

#[test]
fn fractional_and_large_coordinates_round_trip_untouched() {
    let text = r#"{"nodes": [{"id": "n", "type": "text", "x": 0.5, "y": -2.25, "width": 100.75, "height": 7}, {"id": "o", "type": "text", "x": 9007199254740993, "y": -3, "width": 1.0, "height": 2}], "edges": []}"#;
    let diagram = parse("diagrams/a.canvas", text).unwrap();
    let n = node(&diagram, "n");
    assert_eq!(
        (n.x(), n.y(), n.width(), n.height()),
        (0.5, -2.25, 100.75, 7.0)
    );
    assert_eq!(n.x.as_i64(), None);
    assert_eq!(n.height.as_i64(), Some(7));
    let rendered = assert_kept(text);
    for written in [
        "\"x\": 0.5",
        "\"y\": -2.25",
        "\"x\": 9007199254740993",
        "\"width\": 1.0",
    ] {
        assert!(rendered.contains(written), "{written} in {rendered}");
    }
    assert_eq!(node(&diagram, "o").x.as_i64(), Some(9_007_199_254_740_993));
}

const FREEFORM: &str = r##"{
  "nodes": [
    {
      "id": "g1",
      "type": "group",
      "x": 0,
      "y": 0,
      "width": 800,
      "height": 400,
      "label": "Backend",
      "bongos": {
        "role": "box"
      }
    },
    {
      "id": "n1",
      "type": "text",
      "x": 40,
      "y": 60,
      "width": 240,
      "height": 100,
      "text": "# API\nserves requests",
      "bongos": {
        "kind": "service",
        "parent": "g1",
        "boundBy": "agent"
      }
    },
    {
      "id": "n2",
      "type": "text",
      "x": 400,
      "y": 60,
      "width": 240,
      "height": 100,
      "text": "# Store",
      "bongos": {
        "kind": "db",
        "parent": "g1"
      }
    },
    {
      "id": "n3",
      "type": "text",
      "x": 40,
      "y": 460,
      "width": 200,
      "height": 40,
      "text": "just a label",
      "bongos": {
        "role": "label"
      }
    },
    {
      "id": "n4",
      "type": "text",
      "x": 400,
      "y": 460,
      "width": 200,
      "height": 120,
      "text": "remember this",
      "bongos": {
        "role": "sticky"
      }
    }
  ],
  "edges": [
    {
      "id": "e1",
      "fromNode": "n1",
      "toNode": "n2",
      "label": "reads",
      "bongos": {
        "style": "data"
      }
    },
    {
      "id": "e2",
      "fromNode": "n1",
      "toNode": "n3",
      "bongos": {
        "style": "async"
      }
    }
  ],
  "bongos": {
    "version": 1,
    "title": "Sketch",
    "kind": "freeform",
    "direction": "right"
  }
}
"##;

#[test]
fn a_freeform_file_round_trips_byte_for_byte() {
    let diagram = parse("diagrams/f.canvas", FREEFORM).unwrap();
    assert_eq!(render(&diagram), FREEFORM);
    assert!(diagram.is_freeform());
    let meta = |id: &str| node(&diagram, id).bongos.clone().unwrap();
    assert_eq!(meta("n1").kind, Some(Kind::Service));
    assert_eq!(meta("n1").bound_by.as_deref(), Some("agent"));
    assert_eq!(meta("n2").kind, Some(Kind::Db));
    assert_eq!(meta("n3").role, Some(NodeRole::Label));
    assert_eq!(meta("n4").role, Some(NodeRole::Sticky));
    assert_eq!(meta("g1").role, Some(NodeRole::Box));
}

#[test]
fn a_review_file_renders_unchanged_and_is_not_freeform() {
    let diagram = parse("diagrams/b.canvas", BONGOS).unwrap();
    assert_eq!(render(&diagram), BONGOS);
    assert!(!diagram.is_freeform());
}

#[test]
fn unknown_roles_and_kinds_survive_a_round_trip() {
    let text = FREEFORM
        .replace("\"role\": \"label\"", "\"role\": \"banner\"")
        .replace("\"kind\": \"db\"", "\"kind\": \"cache\"");
    let diagram = parse("diagrams/f.canvas", &text).unwrap();
    assert_eq!(
        node(&diagram, "n3").bongos.as_ref().unwrap().role,
        Some(NodeRole::Other("banner".to_string()))
    );
    assert_eq!(
        node(&diagram, "n2").bongos.as_ref().unwrap().kind,
        Some(Kind::Other("cache".to_string()))
    );
    assert_eq!(render(&diagram), text);
}

#[test]
fn a_plain_reader_sees_a_freeform_files_boxes_frames_and_arrows() {
    let diagram = parse("diagrams/f.canvas", FREEFORM).unwrap();
    let plain = json_of(&render(&diagram));
    let nodes = plain["nodes"].as_array().unwrap();
    let by_id = |id: &str| nodes.iter().find(|node| node["id"] == id).unwrap();
    assert_eq!(by_id("g1")["type"], "group");
    assert_eq!(by_id("g1")["label"], "Backend");
    assert_eq!(by_id("n1")["text"], "# API\nserves requests");
    assert_eq!(by_id("n2")["text"], "# Store");
    assert_eq!(by_id("n3")["text"], "just a label");
    let edges = plain["edges"].as_array().unwrap();
    assert_eq!(edges[0]["label"], "reads");
    assert_eq!(edges[0]["fromNode"], "n1");
    assert_eq!(edges[0]["toNode"], "n2");
}

#[test]
fn a_new_freeform_diagram_has_the_kind_and_no_nodes() {
    let diagram = Diagram::new_freeform("Sketch", Direction::Right);
    assert!(diagram.is_freeform());
    assert!(diagram.nodes.is_empty() && diagram.edges.is_empty());
    let text = render(&diagram);
    let value = json_of(&text);
    assert_eq!(value["bongos"]["kind"], "freeform");
    assert_eq!(value["bongos"]["title"], "Sketch");
    assert_eq!(value["nodes"], json!([]));
    assert_eq!(parse("diagrams/f.canvas", &text).unwrap(), diagram);
}

#[test]
fn an_empty_object_is_not_freeform() {
    let diagram = parse("diagrams/e.canvas", "{}").unwrap();
    assert!(!diagram.is_freeform());
    assert!(!parse("diagrams/o.canvas", FOREIGN).unwrap().is_freeform());
}

const PUBLISHED_FILE: &str = r#"{"nodes": [], "edges": [], "bongos": {"version": 1, "title": "T", "published": {"url": "https://x.example/a", "at": "2026-12-10T12:00:00Z", "task": "t1", "slug": "a", "extra": [1]}}}"#;

#[test]
fn published_round_trips_byte_identically() {
    let diagram = parse("diagrams/a.canvas", PUBLISHED_FILE).unwrap();
    let once = render(&diagram);
    assert_eq!(render(&parse("diagrams/a.canvas", &once).unwrap()), once);
    let published = diagram.bongos.as_ref().unwrap().published.as_ref().unwrap();
    assert_eq!(published.extra["extra"], json!([1]));
    assert!(published.record().is_some());
    assert_kept(PUBLISHED_FILE);
}

#[test]
fn a_file_without_published_renders_unchanged() {
    let text = r#"{"nodes": [], "edges": [], "bongos": {"version": 1, "title": "T"}}"#;
    let diagram = parse("diagrams/a.canvas", text).unwrap();
    assert!(diagram.bongos.as_ref().unwrap().published.is_none());
    let rendered = assert_kept(text);
    assert!(!rendered.contains("published"));
}

#[test]
fn unknown_keys_inside_published_survive() {
    let text = r#"{"nodes": [], "edges": [], "bongos": {"published": {"url": "u", "zeta": {"b": 1, "a": 2}, "alpha": null}}}"#;
    assert_kept(text);
}

#[test]
fn published_applies_only_to_its_own_task_and_slug() {
    let diagram = parse("diagrams/a.canvas", PUBLISHED_FILE).unwrap();
    let published = diagram.bongos.unwrap().published.unwrap();
    assert!(published.applies_to("t1", "a"));
    assert!(!published.applies_to("t2", "a"));
    assert!(!published.applies_to("t1", "b"));
    let incomplete = Published {
        url: Some("u".into()),
        task: Some("t1".into()),
        slug: Some("a".into()),
        ..Published::default()
    };
    assert!(incomplete.record().is_none());
    assert!(!incomplete.applies_to("t1", "a"));
}

#[test]
fn an_empty_null_or_wrong_typed_published_opens_and_round_trips() {
    for published in [
        "{}",
        "null",
        r#"{"url": 3}"#,
        r#"{"url": null, "at": ["x"], "task": {"a": 1}, "slug": false}"#,
    ] {
        let text =
            format!(r#"{{"nodes": [], "edges": [], "bongos": {{"published": {published}}}}}"#);
        let diagram = parse("diagrams/a.canvas", &text).unwrap();
        let record = diagram
            .bongos
            .as_ref()
            .unwrap()
            .published
            .as_ref()
            .and_then(Published::record);
        assert!(record.is_none());
        assert_kept(&text);
    }
}

#[test]
fn a_non_object_published_opens_and_is_written_back_unchanged() {
    for published in [r#""x""#, "5", "[]"] {
        let text =
            format!(r#"{{"nodes": [], "edges": [], "bongos": {{"published": {published}}}}}"#);
        let diagram = parse("diagrams/a.canvas", &text).unwrap();
        assert!(diagram.bongos.as_ref().unwrap().published.is_none());
        assert_kept(&text);
    }
}

#[test]
fn a_new_value_wins_over_a_wrong_typed_one_and_an_untouched_one_round_trips() {
    let text = r#"{"nodes": [], "edges": [], "bongos": {"published": {"url": 3}}}"#;
    assert_kept(text);
    let mut diagram = parse("diagrams/a.canvas", text).unwrap();
    let published = diagram.bongos.as_mut().unwrap().published.as_mut().unwrap();
    published.url = Some("https://x.example/a".into());
    let rendered = render(&diagram);
    assert!(rendered.contains("https://x.example/a"));
    assert!(!rendered.contains('3'));
}

#[test]
fn format_rfc3339_writes_a_fixed_instant_in_utc_seconds() {
    use std::time::{Duration, UNIX_EPOCH};
    let t = UNIX_EPOCH + Duration::from_secs(1_796_904_000);
    assert_eq!(format_rfc3339(t), "2026-12-10T12:00:00Z");
}
