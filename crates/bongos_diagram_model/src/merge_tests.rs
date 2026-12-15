use serde_json::json;

use super::*;
use crate::format::{Edge, Kind, NodeType};

fn node(id: &str, title: &str, lines: Option<(u32, u32)>) -> Node {
    let mut node = Node::new(id, NodeType::Text, 0, 0, 100, 50);
    node.text = Some(format!("# {title}"));
    node.bongos = Some(NodeMeta {
        kind: Some(Kind::Function),
        code: lines.map(|(start, end)| CodeBinding {
            path: "src/a.rs".into(),
            start_line: start,
            end_line: end,
            symbol: None,
            snippet: None,
            state: None,
            proposal: None,
            extra: Default::default(),
        }),
        ..NodeMeta::default()
    });
    node
}

fn with_note(mut node: Node, note: &str) -> Node {
    if let Some(meta) = node.bongos.as_mut() {
        meta.note = Some(note.into());
    }
    node
}

fn diagram(nodes: Vec<Node>, edges: Vec<Edge>) -> Diagram {
    Diagram {
        nodes,
        edges,
        ..Diagram::default()
    }
}

fn unattached(diagram: &Diagram) -> Option<&serde_json::Value> {
    diagram.bongos.as_ref()?.extra.get("unattached")
}

fn meta_of<'a>(diagram: &'a Diagram, id: &str) -> Option<&'a NodeMeta> {
    diagram.nodes.iter().find(|n| n.id == id)?.bongos.as_ref()
}

#[test]
fn merge_keeps_notes_pins_and_collapsed_for_matched_boxes() {
    let mut a = with_note(node("a", "A", Some((1, 5))), "notes/d/a.md");
    a.x = 40.into();
    a.width = 300.into();
    if let Some(meta) = a.bongos.as_mut() {
        meta.pinned = Some(true);
        meta.collapsed = Some(true);
    }
    let old = diagram(vec![a], vec![]);
    let new = diagram(vec![node("a", "A", Some((2, 6)))], vec![]);
    let (merged, orphans) = merge(&old, &new);
    let meta = meta_of(&merged, "a").unwrap();
    assert_eq!(meta.note.as_deref(), Some("notes/d/a.md"));
    assert!(meta.is_pinned() && meta.is_collapsed());
    assert_eq!(merged.nodes[0].x(), 40.0);
    assert_eq!(merged.nodes[0].width(), 300.0);
    assert!(orphans.notes.is_empty());
    assert!(unattached(&merged).is_none());
}

#[test]
fn merge_without_notes_has_no_unattached() {
    let old = diagram(vec![node("a", "A", Some((1, 5)))], vec![]);
    let new = diagram(vec![node("b", "B", Some((50, 60)))], vec![]);
    let (merged, orphans) = merge(&old, &new);
    assert_eq!(orphans, Orphans::default());
    assert!(merged.bongos.is_none());
    let (empty, _) = merge(&Diagram::default(), &Diagram::default());
    assert_eq!(empty, Diagram::default());
}

#[test]
fn merge_unmatched_note_goes_to_unattached() {
    let mut old = diagram(
        vec![
            with_note(node("gone", "Gone", Some((1, 2))), "notes/d/gone.md"),
            with_note(node("kept", "Kept", Some((10, 20))), "notes/d/kept.md"),
        ],
        vec![],
    );
    let mut meta = DiagramMeta::default();
    meta.extra.insert(
        "unattached".into(),
        json!(["notes/d/old.md", "notes/d/kept.md"]),
    );
    old.bongos = Some(meta);
    let new = diagram(vec![node("kept", "Kept", Some((10, 20)))], vec![]);
    let (merged, orphans) = merge(&old, &new);
    assert_eq!(orphans.notes, ["notes/d/gone.md"]);
    assert_eq!(
        unattached(&merged),
        Some(&json!(["notes/d/old.md", "notes/d/gone.md"]))
    );
    assert_eq!(merged.nodes.len(), 1);
}

#[test]
fn merge_pass_two_and_three_keep_ids() {
    let old = diagram(
        vec![
            with_note(node("old1", "Same", Some((10, 20))), "notes/d/1.md"),
            with_note(node("old2", "Before", Some((30, 40))), "notes/d/2.md"),
            with_note(node("old3", "NoCode", None), "notes/d/3.md"),
        ],
        vec![],
    );
    let new = diagram(
        vec![
            node("n1", "Same", Some((15, 25))),
            node("n2", "After", Some((30, 40))),
            node("n3", "NoCode", None),
        ],
        vec![],
    );
    let (merged, orphans) = merge(&old, &new);
    let ids: Vec<_> = merged.nodes.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids, ["old1", "old2", "n3"]);
    assert_eq!(orphans.notes, ["notes/d/3.md"]);
    assert_eq!(unattached(&merged), Some(&json!(["notes/d/3.md"])));
}

#[test]
fn merge_rewrites_edges_and_parents_with_an_id_swap() {
    let old = diagram(
        vec![node("a", "A", Some((1, 2))), node("b", "B", Some((10, 20)))],
        vec![],
    );
    // The new boxes have the ids the other way round; by code they match crosswise.
    let mut b_new = node("a", "B", Some((10, 20)));
    let mut a_new = node("b", "A", Some((1, 2)));
    a_new.bongos.as_mut().unwrap().parent = Some("a".into());
    b_new.bongos.as_mut().unwrap().parent = None;
    let new = diagram(vec![b_new, a_new], vec![Edge::new("e", "a", "b")]);
    let (merged, _) = merge(&old, &new);
    // Pass one matches by id (a<->a, b<->b), so nothing changes.
    assert_eq!(merged.edges[0].from_node, "a");
    // Force a swap: titles differ so only the code range pass can match.
    let old = diagram(
        vec![node("a", "X", Some((1, 2))), node("b", "Y", Some((10, 20)))],
        vec![],
    );
    let mut first = node("p", "P", Some((10, 20)));
    first.bongos.as_mut().unwrap().parent = Some("q".into());
    let second = node("q", "Q", Some((1, 2)));
    let new = diagram(vec![first, second], vec![Edge::new("e", "p", "q")]);
    let (merged, _) = merge(&old, &new);
    assert_eq!(merged.nodes[0].id, "b");
    assert_eq!(merged.nodes[1].id, "a");
    assert_eq!(merged.edges[0].from_node, "b");
    assert_eq!(merged.edges[0].to_node, "a");
    assert_eq!(meta_of(&merged, "b").unwrap().parent.as_deref(), Some("a"));
}

#[test]
fn merge_collision_gives_the_other_box_a_fresh_id() {
    let old = diagram(vec![node("x", "T", Some((1, 2)))], vec![]);
    // Two new boxes with the id "x": the first matches old "x" by id, the second keeps nothing.
    let new = diagram(
        vec![
            node("x", "A", Some((100, 110))),
            node("x", "T", Some((1, 2))),
        ],
        vec![Edge::new("e", "x", "x")],
    );
    let (merged, _) = merge(&old, &new);
    let ids: Vec<_> = merged.nodes.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids, ["x", "x-2"]);
    assert_eq!(merged.edges[0].from_node, "x");
}

#[test]
fn merge_duplicate_ids_and_missing_meta_do_not_panic() {
    let plain = |id: &str| Node::new(id, NodeType::Text, 0, 0, 1, 1);
    let old = diagram(vec![plain("a"), plain("a"), plain("b")], vec![]);
    let new = diagram(
        vec![plain("a"), plain("a"), plain("a")],
        vec![Edge::new("e", "a", "zz")],
    );
    let (merged, orphans) = merge(&old, &new);
    assert_eq!(merged.nodes.len(), 3);
    assert!(orphans.notes.is_empty());
    let old = diagram(vec![with_note(node("a", "A", None), "n.md")], vec![]);
    let (merged, _) = merge(&old, &diagram(vec![plain("a")], vec![]));
    assert_eq!(meta_of(&merged, "a").unwrap().note.as_deref(), Some("n.md"));
    assert!(unattached(&merged).is_none());
}

#[test]
fn merge_lists_the_new_boxs_own_note_when_the_old_note_wins() {
    let old = diagram(
        vec![with_note(node("a", "A", Some((1, 5))), "notes/d/old.md")],
        vec![],
    );
    let new = diagram(
        vec![with_note(node("a", "A", Some((1, 5))), "notes/d/new.md")],
        vec![],
    );
    let (merged, orphans) = merge(&old, &new);
    assert_eq!(
        meta_of(&merged, "a").and_then(|m| m.note.as_deref()),
        Some("notes/d/old.md")
    );
    assert!(orphans.notes.is_empty());
    assert_eq!(unattached(&merged), Some(&json!(["notes/d/new.md"])));
}

#[test]
fn merge_orphans_leave_out_a_note_a_kept_box_holds() {
    let old = diagram(
        vec![
            with_note(node("gone", "Gone", Some((1, 2))), "notes/d/shared.md"),
            with_note(node("kept", "Kept", Some((10, 20))), "notes/d/shared.md"),
        ],
        vec![],
    );
    let new = diagram(vec![node("kept", "Kept", Some((10, 20)))], vec![]);
    let (merged, orphans) = merge(&old, &new);
    assert!(orphans.notes.is_empty());
    assert_eq!(unattached(&merged), None);
}

#[test]
fn merge_drops_a_stale_unattached_key_when_all_paths_are_attached() {
    let old = diagram(
        vec![with_note(node("a", "A", Some((1, 5))), "notes/d/a.md")],
        vec![],
    );
    let mut new = diagram(vec![node("a", "A", Some((1, 5)))], vec![]);
    let mut meta = DiagramMeta::default();
    meta.extra
        .insert("unattached".into(), json!(["notes/d/a.md"]));
    new.bongos = Some(meta);
    let (merged, _) = merge(&old, &new);
    assert_eq!(unattached(&merged), None);
}

fn with_text(text: &str) -> Diagram {
    crate::parse("diagrams/a.canvas", text).unwrap()
}

#[test]
fn merge_keeps_the_publish_record_of_the_old_diagram() {
    let old = with_text(
        r#"{"nodes": [], "edges": [], "bongos": {"version": 1, "published": {"url": "https://x.example/a", "at": "2026-12-10T12:00:00Z", "task": "t1", "slug": "a", "extra": [1]}}}"#,
    );
    let new = with_text(r#"{"nodes": [], "edges": [], "bongos": {"version": 1}}"#);
    let (merged, _) = merge(&old, &new);
    let published = merged.bongos.as_ref().unwrap().published.as_ref().unwrap();
    assert_eq!(published.url.as_deref(), Some("https://x.example/a"));
    assert!(published.applies_to("t1", "a"));
    assert_eq!(published.extra["extra"], json!([1]));
}

#[test]
fn merge_keeps_a_publish_record_the_model_cannot_read_and_a_new_one_wins() {
    let old = with_text(r#"{"nodes": [], "edges": [], "bongos": {"published": "odd"}}"#);
    let new = with_text(r#"{"nodes": [], "edges": []}"#);
    let (merged, _) = merge(&old, &new);
    assert!(crate::render(&merged).contains("\"odd\""));

    let old = with_text(
        r#"{"nodes": [], "edges": [], "bongos": {"published": {"url": "https://x.example/old"}}}"#,
    );
    let new = with_text(
        r#"{"nodes": [], "edges": [], "bongos": {"published": {"url": "https://x.example/new"}}}"#,
    );
    let (merged, _) = merge(&old, &new);
    let published = merged.bongos.unwrap().published.unwrap();
    assert_eq!(published.url.as_deref(), Some("https://x.example/new"));
}
