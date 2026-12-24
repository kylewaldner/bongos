use std::collections::BTreeMap;

use bongos_lanes_model::{EdgeKind, PickEdge, PickGraph, PickTask, TaskId, TaskState, WaitReason};
use bongos_pools_model::links::TaskFacts;
use bongos_pools_model::{FixHold, FixPlan, Item, ItemState, Link, LinkKind, Stamp};

use crate::fix_facts::{GraphFacts, fix_holds, queue_plan};

fn edge(kind: EdgeKind, target: &str) -> PickEdge {
    PickEdge {
        kind,
        target: TaskId::new(target),
        unblock: String::new(),
        reached: false,
        progress: String::new(),
    }
}

fn graph(tasks: Vec<PickTask>, top: &[&str]) -> PickGraph {
    PickGraph::new(top.iter().map(|id| TaskId::new(*id)).collect(), tasks)
}

fn item(seq: u64, state: ItemState, before: &[&str]) -> Item {
    let stamp = Stamp {
        by: "kim".to_string(),
        at: "t0".to_string(),
    };
    Item {
        id: format!("id-{seq}"),
        queue: "fixes".to_string(),
        seq,
        fields: BTreeMap::new(),
        state,
        attempts: 0,
        claim: None,
        failures: Vec::new(),
        pushed: stamp.clone(),
        ended: None,
        unattended: None,
        refused: None,
        before: before
            .iter()
            .map(|id| Link {
                kind: LinkKind::Task,
                id: id.to_string(),
                name: id.to_string(),
                started: false,
                stopped: false,
                added: stamp.clone(),
            })
            .collect(),
        after: Vec::new(),
        link_notes: Vec::new(),
        healing: None,
        areas: Vec::new(),
        paths: Vec::new(),
    }
}

#[test]
fn done_is_finished() {
    let mut finished = PickTask::leaf("a");
    finished.state = TaskState::Done;
    let g = graph(vec![finished, PickTask::leaf("b")], &["a", "b"]);
    let facts = GraphFacts::new(&g);
    assert!(facts.exists("a"));
    assert!(facts.done("a"));
    assert!(!facts.done("b"));
    assert!(!facts.exists("zzz"));
}

#[test]
fn a_group_started_through_a_leaf_with_a_run() {
    let mut running = PickTask::leaf("g1");
    running.active_run = Some("run".to_string());
    let g = graph(
        vec![
            PickTask::group("g", &["g1", "g2"]),
            running,
            PickTask::leaf("g2"),
            PickTask::group("h", &["h1"]),
            PickTask::leaf("h1"),
        ],
        &["g", "h"],
    );
    let facts = GraphFacts::new(&g);
    assert!(facts.started("g"));
    assert!(facts.started("g1"));
    assert!(!facts.started("g2"));
    assert!(!facts.started("h"));
    assert_eq!(facts.leaves("g"), vec!["g1", "g2"]);
    assert_eq!(facts.leaves("g2"), vec!["g2"]);
}

#[test]
fn waits_on_follows_ancestors_and_depends_on() {
    let mut parent = PickTask::group("p", &["c"]);
    parent.edges.push(edge(EdgeKind::After, "x"));
    let mut child = PickTask::leaf("c");
    child.depends_on.push(edge(EdgeKind::DependsOn, "y"));
    child.edges.push(edge(EdgeKind::After, "x"));
    let g = graph(
        vec![parent, child, PickTask::leaf("x"), PickTask::leaf("y")],
        &["p", "x", "y"],
    );
    let facts = GraphFacts::new(&g);
    assert_eq!(facts.waits_on("c"), vec!["x", "y"]);
    assert_eq!(facts.waits_on("p"), vec!["x"]);
}

#[test]
fn name_falls_back_to_the_id() {
    let mut named = PickTask::leaf("a");
    named.name = "Parser rework".to_string();
    let mut unnamed = PickTask::leaf("b");
    unnamed.name = String::new();
    let g = graph(vec![named, unnamed], &["a", "b"]);
    let facts = GraphFacts::new(&g);
    assert_eq!(facts.name("a").as_deref(), Some("Parser rework"));
    assert_eq!(facts.name("b").as_deref(), Some("b"));
    assert_eq!(facts.name("zzz"), None);
}

#[test]
fn an_exhausted_hold_is_preferred() {
    let hold = |name: &str, exhausted: bool| FixHold {
        item: name.to_string(),
        name: name.to_string(),
        exhausted,
    };
    let mut plan = FixPlan::default();
    plan.holds.insert(
        "t".to_string(),
        vec![hold("fixes#1", false), hold("fixes#2", true)],
    );
    plan.holds.insert(
        "u".to_string(),
        vec![hold("fixes#3", false), hold("fixes#4", false)],
    );
    let holds = fix_holds(&plan);
    assert_eq!(
        holds[&TaskId::new("t")],
        WaitReason::Fix {
            fix: "fixes#2".to_string(),
            exhausted: true
        }
    );
    assert_eq!(
        holds[&TaskId::new("u")],
        WaitReason::Fix {
            fix: "fixes#3".to_string(),
            exhausted: false
        }
    );
}

#[test]
fn a_before_link_becomes_a_fix_wait_reason() {
    let g = graph(vec![PickTask::leaf("t")], &["t"]);
    let items = vec![item(1, ItemState::Open, &["t"])];
    let holds = fix_holds(&queue_plan(&g, &items));
    assert_eq!(
        holds[&TaskId::new("t")],
        WaitReason::Fix {
            fix: "fixes#1".to_string(),
            exhausted: false
        }
    );
}
