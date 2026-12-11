use super::*;
use crate::format::{Kind, NodeMeta, NodeRole, NodeType};
use crate::outline::tests::{arrow, boxed, group, member};

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|id| id.to_string()).collect()
}

fn node_ids(fragment: &Fragment) -> Vec<&str> {
    fragment.nodes.iter().map(|node| node.id.as_str()).collect()
}

fn edge_ids(fragment: &Fragment) -> Vec<&str> {
    fragment.edges.iter().map(|edge| edge.id.as_str()).collect()
}

fn diagram() -> Diagram {
    let mut sticky = Node::new("s1", NodeType::Text, 0, 300, 100, 100);
    sticky.text = Some("remember".into());
    sticky.bongos = Some(NodeMeta {
        role: Some(NodeRole::Sticky),
        ..NodeMeta::default()
    });
    Diagram {
        nodes: vec![
            group("g1", "Group", 0, 0),
            member(boxed("a", "A", Some(Kind::Step), 10, 10), "g1"),
            member(boxed("b", "B", Some(Kind::Step), 200, 10), "g1"),
            boxed("c", "C", Some(Kind::Step), 400, 10),
            sticky,
        ],
        edges: vec![
            arrow("e1", "a", "b", "ab", None),
            arrow("e2", "b", "c", "bc", None),
            arrow("e3", "a", "c", "ac", None),
        ],
        ..Diagram::default()
    }
}

#[test]
fn extract_keeps_internal_arrows_and_drops_dangling_ones() {
    let fragment = extract(&diagram(), &ids(&["a", "b"]));
    assert_eq!(node_ids(&fragment), ["a", "b"]);
    assert_eq!(edge_ids(&fragment), ["e1"]);
    // The group was not copied, so the copies are no longer members of it.
    assert!(fragment.nodes.iter().all(|node| {
        node.bongos
            .as_ref()
            .is_some_and(|meta| meta.parent.is_none())
    }));
}

#[test]
fn extract_of_a_group_brings_its_members_and_their_arrows() {
    let fragment = extract(&diagram(), &ids(&["g1"]));
    assert_eq!(node_ids(&fragment), ["g1", "a", "b"]);
    assert_eq!(edge_ids(&fragment), ["e1"]);
    let a = &fragment.nodes[1];
    assert_eq!(a.bongos.as_ref().unwrap().parent.as_deref(), Some("g1"));
}

#[test]
fn extract_keeps_sticky_nodes() {
    let fragment = extract(&diagram(), &ids(&["s1", "c", "missing"]));
    assert_eq!(node_ids(&fragment), ["c", "s1"]);
    assert!(fragment.edges.is_empty());
}

#[test]
fn paste_twice_gives_distinct_ids_and_offsets() {
    let target = diagram();
    let fragment = extract(&target, &ids(&["a", "b"]));
    let first = paste(&fragment, &target, Paste { repeat: 1 });
    let second = paste(&fragment, &target, Paste { repeat: 2 });
    assert_eq!(node_ids(&first), ["a-1", "b-1"]);
    assert_eq!(node_ids(&second), ["a-2", "b-2"]);
    assert_eq!(edge_ids(&first), ["e1-1"]);
    assert_eq!(edge_ids(&second), ["e1-2"]);
    assert_eq!(first.edges[0].from_node, "a-1");
    assert_eq!(first.edges[0].to_node, "b-1");
    assert_eq!(first.nodes[0].x(), 10.0 + GRID_SIZE);
    assert_eq!(first.nodes[0].y(), 10.0 + GRID_SIZE);
    assert_eq!(second.nodes[0].x(), 10.0 + 2.0 * GRID_SIZE);
    assert_eq!(second.nodes[1].y(), 10.0 + 2.0 * GRID_SIZE);
}

#[test]
fn paste_into_a_diagram_with_clashing_ids_renames() {
    let fragment = extract(&diagram(), &ids(&["g1"]));
    let other = diagram();
    let pasted = paste(&fragment, &other, Paste::default());
    assert_eq!(node_ids(&pasted), ["g1-1", "a-1", "b-1"]);
    assert_eq!(edge_ids(&pasted), ["e1-1"]);
    assert_eq!(
        pasted.nodes[1].bongos.as_ref().unwrap().parent.as_deref(),
        Some("g1-1")
    );
    assert_eq!(pasted.nodes[1].x(), 10.0);
    // Into an empty diagram nothing clashes, so the ids stay.
    let kept = paste(&fragment, &Diagram::default(), Paste::default());
    assert_eq!(node_ids(&kept), ["g1", "a", "b"]);
    assert_eq!(kept, fragment);
}

#[test]
fn paste_does_not_clash_with_its_own_new_ids() {
    let mut target = diagram();
    target.nodes.push(boxed("a-1", "Taken", None, 0, 0));
    let fragment = extract(&target, &ids(&["a", "a-1"]));
    let pasted = paste(&fragment, &target, Paste { repeat: 1 });
    let mut names = node_ids(&pasted);
    assert_eq!(names, ["a-2", "a-1-1"]);
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), 2);
}

#[test]
fn outline_of_a_fragment_is_not_empty_and_is_stable() {
    let fragment = extract(&diagram(), &ids(&["g1", "c"]));
    let text = outline_of(&fragment);
    assert!(text.contains("- a \"A\""));
    assert!(text.contains("- e1: a -> b \"ab\" (solid)"));
    assert!(text.contains("- g1 \"Group\": a, b"));
    assert_eq!(text, outline_of(&fragment));
    assert!(!outline_of(&Fragment::default()).is_empty());
}
