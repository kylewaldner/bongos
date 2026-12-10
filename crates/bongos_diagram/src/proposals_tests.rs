//! Proposals over strings and files in a temporary directory.

use bongos_diagram_model::{Diagram, Edge, Node, NodeType};
use tempfile::TempDir;

use super::{MAX_BYTES, Merged, ProposalState, load, proposal_path, slug_of_proposal};
use crate::store::edit::DiagramEdit;

const TWO_BOXES: &str = r#"{
  "schema": "bongos-diagram-draft/1",
  "title": "Split the writer",
  "boxes": [
    {"id": "queue", "title": "Queue"},
    {"id": "writer", "title": "Writer"}
  ],
  "edges": [{"from": "queue", "to": "writer", "style": "call"}]
}"#;

fn canvas() -> Diagram {
    let mut writer = Node::new("writer", NodeType::Text, 10, 20, 160, 60);
    writer.text = Some("# Writer".to_string());
    Diagram {
        nodes: vec![writer],
        edges: vec![Edge::new("e1", "writer", "writer")],
        ..Diagram::default()
    }
}

fn write_proposal(dir: &TempDir, text: &str) {
    let path = proposal_path(dir.path(), "flow");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn valid(state: ProposalState) -> Merged {
    match state {
        ProposalState::Valid(merged) => merged,
        other => panic!("expected a valid proposal, got {other:?}"),
    }
}

#[test]
fn names_of_proposal_files() {
    assert_eq!(slug_of_proposal("flow.proposed.json"), Some("flow"));
    assert_eq!(slug_of_proposal(".flow.proposed.json"), None);
    assert_eq!(slug_of_proposal("flow.canvas"), None);
    assert_eq!(slug_of_proposal(".proposed.json"), None);
}

#[test]
fn no_file_is_no_proposal() {
    let dir = TempDir::new().unwrap();
    assert_eq!(
        load(dir.path(), "flow", dir.path(), &canvas()),
        ProposalState::None
    );
}

#[test]
fn a_valid_proposal_is_placed_below_the_canvas_and_renames_what_clashes() {
    let dir = TempDir::new().unwrap();
    write_proposal(&dir, TWO_BOXES);
    let merged = valid(load(dir.path(), "flow", dir.path(), &canvas()));

    let ids: Vec<&str> = merged.ids().collect();
    assert_eq!(ids, ["queue", "writer-2"], "the clashing id is renamed");
    assert_eq!(merged.edges.len(), 1);
    assert_eq!(merged.edges[0].id, "e2", "the arrow id e1 is the canvas's");
    assert_eq!(merged.edges[0].to_node, "writer-2");
    for node in &merged.nodes {
        assert!(node.y() >= 80.0 + 80.0, "below the canvas: {}", node.y());
        assert!(node.x() >= 10.0, "not left of the canvas: {}", node.x());
    }

    let shown = merged.shown_with(&canvas());
    assert_eq!(shown.nodes.len(), 3);
    assert_eq!(shown.edges.len(), 2);
    assert_eq!(merged.edits().len(), 3);
    assert!(matches!(merged.edits()[0], DiagramEdit::AddNode(_)));
}

#[test]
fn a_proposal_on_an_empty_canvas_starts_at_the_origin() {
    let dir = TempDir::new().unwrap();
    write_proposal(&dir, TWO_BOXES);
    let merged = valid(load(dir.path(), "flow", dir.path(), &Diagram::default()));
    let min_x = merged
        .nodes
        .iter()
        .map(Node::x)
        .fold(f64::INFINITY, f64::min);
    let min_y = merged
        .nodes
        .iter()
        .map(Node::y)
        .fold(f64::INFINITY, f64::min);
    assert_eq!((min_x, min_y), (0.0, 0.0));
}

#[test]
fn an_invalid_proposal_gives_every_reason_and_no_boxes() {
    let dir = TempDir::new().unwrap();
    write_proposal(
        &dir,
        r#"{"schema": "bongos-diagram-draft/1", "title": "",
            "boxes": [{"id": "A b", "title": "x"}],
            "edges": [{"from": "A b", "to": "ghost", "style": "call"}]}"#,
    );
    let ProposalState::Invalid(reasons) = load(dir.path(), "flow", dir.path(), &canvas()) else {
        panic!("expected an invalid proposal");
    };
    let all = reasons.join("\n");
    assert!(all.contains("the title is empty"), "{all}");
    assert!(all.contains("must be 1 to"), "{all}");
    assert!(all.contains("ghost"), "{all}");

    write_proposal(&dir, "not json at all");
    let state = load(dir.path(), "flow", dir.path(), &canvas());
    let notice = state.notice().unwrap();
    assert!(notice.starts_with("The proposal for this diagram was ignored: "));
    assert!(notice.contains("the draft is not valid"), "{notice}");
}

#[test]
fn a_proposal_larger_than_the_limit_is_ignored() {
    let dir = TempDir::new().unwrap();
    write_proposal(&dir, &" ".repeat(MAX_BYTES as usize + 1));
    assert!(matches!(
        load(dir.path(), "flow", dir.path(), &canvas()),
        ProposalState::Invalid(_)
    ));
}

#[cfg(unix)]
#[test]
fn a_proposal_that_is_a_symbolic_link_is_refused() {
    let dir = TempDir::new().unwrap();
    let elsewhere = TempDir::new().unwrap();
    let target = elsewhere.path().join("real.json");
    std::fs::write(&target, TWO_BOXES).unwrap();
    let link = proposal_path(dir.path(), "flow");
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let state = load(dir.path(), "flow", dir.path(), &canvas());
    assert!(
        matches!(&state, ProposalState::Invalid(reasons) if reasons[0].contains("symbolic link")),
        "{state:?}"
    );
}

const BIND_WRITER: &str = r#"{
  "schema": "bongos-diagram-draft/1",
  "title": "Bind the writer",
  "boxes": [
    {"id": "writer", "title": "Writer", "code": {"path": "w.rs", "start_line": 1, "end_line": 2}},
    {"id": "queue", "title": "Queue"}
  ],
  "edges": [{"from": "queue", "to": "writer", "style": "call"}]
}"#;

#[test]
fn an_agent_binding_proposal_for_an_existing_box_is_a_binding_not_a_new_box() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("w.rs"), "fn a() {}\nfn b() {}\n").unwrap();
    write_proposal(&dir, BIND_WRITER);
    let base = canvas();

    let merged = valid(load(dir.path(), "flow", dir.path(), &base));

    let ids: Vec<&str> = merged.ids().collect();
    assert_eq!(ids, ["queue"], "writer is not proposed as a new box");
    assert_eq!(merged.bound_ids().collect::<Vec<_>>(), ["writer"]);
    assert_eq!(merged.edges[0].to_node, "writer", "the arrow keeps its end");
    let shown = merged.shown_with(&base);
    let meta = shown
        .nodes
        .iter()
        .find(|node| node.id == "writer")
        .and_then(|node| node.bongos.clone())
        .unwrap();
    assert_eq!(meta.bound_by.as_deref(), Some("agent"));
    assert_eq!(meta.code.unwrap().path, "w.rs");
    assert!(
        base.nodes[0].bongos.is_none(),
        "the canvas itself is untouched"
    );
}

#[test]
fn an_agent_binding_proposal_accepted_binds_the_box_and_clears_bound_by() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("w.rs"), "fn a() {}\nfn b() {}\n").unwrap();
    write_proposal(&dir, BIND_WRITER);
    let mut base = canvas();
    let merged = valid(load(dir.path(), "flow", dir.path(), &base));

    crate::store::edit::apply_all(&mut base, &merged.edits()).unwrap();

    let meta = base.nodes[0].bongos.clone().unwrap();
    assert_eq!(meta.code.unwrap().start_line, 1);
    assert_eq!(meta.bound_by, None);
    assert_eq!(base.nodes.len(), 2);
}
