use crate::deps::{DepGraph, DepNode, Link, effective_areas};
use crate::fixtures::*;
use crate::*;

fn node(id: &str, parent: Option<&str>, goal: &str, children: &[&str]) -> DepNode {
    DepNode {
        id: id.to_string(),
        parent: parent.map(str::to_string),
        slug: id.to_string(),
        goal: goal.to_string(),
        children: children.iter().map(|c| c.to_string()).collect(),
        siblings_after: Vec::new(),
        depends_on: Vec::new(),
    }
}

fn needs(mut node: DepNode, ids: &[&str]) -> DepNode {
    node.depends_on = ids.iter().map(|id| id.to_string()).collect();
    node
}

fn after_ids(mut node: DepNode, ids: &[&str]) -> DepNode {
    node.siblings_after = ids.iter().map(|id| id.to_string()).collect();
    node
}

/// Project `r` with groups Modal minibuffer (`mm`, child `mm5`) and Strip picker (`sp`, child
/// `sp1`), where `sp` is after `mm`.
fn incident(mm5_needs: &[&str]) -> Vec<DepNode> {
    vec![
        node("r", None, "Project", &["mm", "sp"]),
        node("mm", Some("r"), "Modal minibuffer", &["mm5"]),
        needs(node("mm5", Some("mm"), "step 5", &[]), mm5_needs),
        after_ids(node("sp", Some("r"), "Strip picker", &["sp1"]), &["mm"]),
        node("sp1", Some("sp"), "step 1", &[]),
    ]
}

#[test]
fn parent_sibling_edge_cycle_has_exact_text() {
    let graph = DepGraph::from_nodes(incident(&["sp1"]));
    let cycles = graph.cycles();
    assert_eq!(cycles.len(), 1);
    assert_eq!(
        cycles[0].text(&graph),
        "cycle: Modal minibuffer / step 5 needs Strip picker / step 1, which is under Strip \
         picker, which is after Modal minibuffer, which contains Modal minibuffer / step 5"
    );
    assert_eq!(
        cycles[0].steps,
        [
            ("mm5".to_string(), Link::DependsOn),
            ("sp1".to_string(), Link::Under),
            ("sp".to_string(), Link::After),
            ("mm".to_string(), Link::Contains),
        ]
    );
}

#[test]
fn cycle_with_finds_the_closing_cycle_and_none_without() {
    let graph = DepGraph::from_nodes(incident(&[]));
    assert!(graph.cycles().is_empty());
    let chain = graph.cycle_with("mm5", "sp1").unwrap();
    assert_eq!(
        chain.text(&graph),
        "cycle: Modal minibuffer / step 5 needs Strip picker / step 1, which is under Strip \
         picker, which is after Modal minibuffer, which contains Modal minibuffer / step 5"
    );
    // The reverse edge closes nothing, and unknown ids close nothing.
    assert_eq!(graph.cycle_with("sp1", "mm5"), None);
    assert_eq!(graph.cycle_with("sp1", "nope"), None);
    // Not mutated.
    assert!(graph.cycles().is_empty());
}

#[test]
fn direct_cycle_across_two_groups() {
    let nodes = vec![
        node("r", None, "P", &["a", "b"]),
        node("a", Some("r"), "A", &["a5"]),
        needs(node("a5", Some("a"), "step 5", &[]), &["b1"]),
        node("b", Some("r"), "B", &["b1"]),
        needs(node("b1", Some("b"), "step 1", &[]), &["a5"]),
    ];
    let graph = DepGraph::from_nodes(nodes);
    let cycles = graph.cycles();
    assert_eq!(cycles.len(), 1);
    assert_eq!(
        cycles[0].text(&graph),
        "cycle: A / step 5 needs B / step 1, which needs A / step 5"
    );
}

#[test]
fn depending_on_own_group_is_a_cycle() {
    let nodes = vec![
        node("r", None, "P", &["a"]),
        node("a", Some("r"), "A", &["a3"]),
        needs(node("a3", Some("a"), "step 3", &[]), &["a"]),
    ];
    let graph = DepGraph::from_nodes(nodes);
    let cycles = graph.cycles();
    assert_eq!(cycles.len(), 1);
    assert_eq!(
        cycles[0].text(&graph),
        "cycle: A / step 3 needs A, which contains A / step 3"
    );
}

#[test]
fn depending_on_own_descendant_is_a_cycle() {
    let nodes = vec![
        node("r", None, "P", &["a"]),
        needs(node("a", Some("r"), "A", &["a3"]), &["a3"]),
        node("a3", Some("a"), "step 3", &[]),
    ];
    let graph = DepGraph::from_nodes(nodes);
    assert_eq!(graph.cycles().len(), 1);
    assert!(graph.cycle_with("a", "a3").is_some());
}

#[test]
fn acyclic_project_of_200_tasks_has_no_cycles() {
    let mut nodes = vec![node("r", None, "P", &[])];
    let mut groups = Vec::new();
    for g in 0..20 {
        let gid = format!("g{g}");
        let kids: Vec<String> = (0..9).map(|k| format!("g{g}t{k}")).collect();
        let mut group = node(&gid, Some("r"), &gid, &[]);
        group.children = kids.clone();
        if g > 0 {
            group.siblings_after = vec![format!("g{}", g - 1)];
        }
        nodes.push(group);
        for (k, kid) in kids.iter().enumerate() {
            let mut leaf = node(kid, Some(&gid), kid, &[]);
            if k > 0 {
                leaf.siblings_after = vec![kids[k - 1].clone()];
            }
            if g > 0 {
                leaf.depends_on = vec![format!("g{}t{k}", g - 1)];
            }
            nodes.push(leaf);
        }
        groups.push(gid);
    }
    nodes[0].children = groups;
    assert_eq!(nodes.len(), 201);
    let graph = DepGraph::from_nodes(nodes);
    assert!(graph.cycles().is_empty());
    assert!(graph.waits_for("g19t8", "g0t0"));
    assert!(graph.cycle_with("g0t0", "g19t8").is_some());
}

#[test]
fn paths_and_waits_for() {
    let graph = DepGraph::from_nodes(incident(&[]));
    assert_eq!(graph.display_path("sp1"), "Strip picker / step 1");
    assert_eq!(graph.slug_path("sp1"), "sp/sp1");
    assert_eq!(graph.display_path("r"), "Project");
    // sp is after mm: it waits for mm and its child, not the other way round.
    assert!(graph.waits_for("sp", "mm"));
    assert!(graph.waits_for("sp1", "mm5"));
    assert!(!graph.waits_for("mm", "sp"));
    assert!(!graph.waits_for("mm5", "sp1"));
    assert!(!graph.waits_for("mm5", "nope"));
}

fn project_nodes() -> Vec<DepNode> {
    vec![
        node("r", None, "P", &["t1", "t2", "t3"]),
        node("t1", Some("r"), "T1", &["l1", "l1b"]),
        node("l1", Some("t1"), "L1", &[]),
        node("l1b", Some("t1"), "L1b", &[]),
        node("t2", Some("r"), "T2", &["l2"]),
        node("l2", Some("t2"), "L2", &[]),
        node("t3", Some("r"), "T3", &[]),
    ]
}

fn areas(id: &str) -> Vec<String> {
    let tags: &[&str] = match id {
        "t1" | "l1" | "l1b" => &["editor", "ui"],
        "t2" | "l2" => &["editor"],
        "t3" => &["core"],
        _ => &[],
    };
    tags.iter().map(|tag| tag.to_string()).collect()
}

#[test]
fn against_order_finds_later_group_sharing_an_area() {
    let graph = DepGraph::from_nodes(project_nodes());
    let order: Vec<String> = ["t1", "t2", "t3"].map(String::from).to_vec();
    assert_eq!(
        graph.against_order(&order, "l1", "l2", areas),
        Some("editor".to_string())
    );
    // Different tags.
    assert_eq!(graph.against_order(&order, "l1", "t3", areas), None);
    // Reversed order: the target's group is earlier.
    assert_eq!(graph.against_order(&order, "l2", "l1", areas), None);
    // Siblings never qualify.
    assert_eq!(graph.against_order(&order, "l1", "l1b", areas), None);
    // The top-level order decides, not the graph's insertion order.
    let reversed: Vec<String> = ["t2", "t1", "t3"].map(String::from).to_vec();
    assert_eq!(graph.against_order(&reversed, "l1", "l2", areas), None);
    assert_eq!(
        graph.against_order(&reversed, "l2", "l1", areas),
        Some("editor".to_string())
    );
}

#[test]
fn from_project_resolves_siblings_and_dependencies() {
    let mut a = leaf("a", Status::Open);
    file_mut(&mut a).id = "id-a".into();
    file_mut(&mut a).goal = "Alpha".into();
    file_mut(&mut a).areas = vec!["editor".into()];
    let mut b = after(leaf("b", Status::Open), "a", UnblockPoint::Merged);
    file_mut(&mut b).id = "id-b".into();
    file_mut(&mut b).goal = "Beta".into();
    let mut c = stacked_on(leaf("c", Status::Open), "b", UnblockPoint::Merged);
    file_mut(&mut c).id = "id-c".into();
    file_mut(&mut c).set_depends_on(&[CrossEdge {
        id: "id-a".into(),
        unblock: UnblockPoint::Merged,
        extra: Extra::new(),
    }]);
    let mut top = group("top", vec![a, b, c]);
    file_mut(&mut top).id = "id-top".into();
    file_mut(&mut top).goal = "Top".into();
    let graph = DepGraph::from_project(&top);
    assert_eq!(
        graph.ids().collect::<Vec<_>>(),
        ["id-top", "id-a", "id-b", "id-c"]
    );
    assert!(graph.waits_for("id-c", "id-a"));
    assert!(graph.waits_for("id-c", "id-b"));
    assert!(!graph.waits_for("id-a", "id-b"));
    assert!(graph.cycles().is_empty());
    assert!(graph.cycle_with("id-a", "id-c").is_some());
    assert_eq!(graph.display_path("id-b"), "Beta");
    assert_eq!(effective_areas(&top)["id-a"], ["editor"]);
}

// Result pins for `cycle_with`: the new edge, then the shortest way back (breadth first, the
// first listed dependency on a tie).
fn waits(ids: &[(&str, &[&str])]) -> Vec<DepNode> {
    let mut nodes = vec![node("r", None, "P", &[])];
    for (id, needed) in ids {
        nodes[0].children.push(id.to_string());
        nodes.push(needs(node(id, Some("r"), id, &[]), needed));
    }
    nodes
}

#[test]
fn cycle_with_takes_the_shortest_way_back_and_the_first_listed_on_a_tie() {
    // a needs m (which needs p, which needs b) and k (which needs b): b needs a closes through k.
    let graph = DepGraph::from_nodes(waits(&[
        ("a", &["m", "k"]),
        ("m", &["p"]),
        ("p", &["b"]),
        ("k", &["b"]),
        ("b", &[]),
    ]));
    let chain = graph.cycle_with("b", "a").unwrap();
    assert_eq!(
        chain.text(&graph),
        "cycle: b needs a, which needs k, which needs b"
    );
    assert_eq!(
        chain.steps,
        [
            ("b".to_string(), Link::DependsOn),
            ("a".to_string(), Link::DependsOn),
            ("k".to_string(), Link::DependsOn),
        ]
    );
    // Two ways of the same length: the dependency listed first wins.
    let graph = DepGraph::from_nodes(waits(&[
        ("a", &["m", "k"]),
        ("m", &["b"]),
        ("k", &["b"]),
        ("b", &[]),
    ]));
    let chain = graph.cycle_with("b", "a").unwrap();
    assert_eq!(
        chain.text(&graph),
        "cycle: b needs a, which needs m, which needs b"
    );
    let graph = DepGraph::from_nodes(waits(&[
        ("a", &["k", "m"]),
        ("m", &["b"]),
        ("k", &["b"]),
        ("b", &[]),
    ]));
    let chain = graph.cycle_with("b", "a").unwrap();
    assert_eq!(
        chain.text(&graph),
        "cycle: b needs a, which needs k, which needs b"
    );
}
