use bongos_project_repo_model::{DefinitionOp, TaskDefinition};
use bongos_work_model::UnblockPoint;
use serde_json::json;

use crate::apply::Applied;
use crate::group_children::{ChildEdge, ChildSpec, ChildrenRefusal, ChildrenRequest, batch};
use crate::ops::{GraphOp, TaskRef};
use crate::test_support::run;

fn child(name: &str) -> ChildSpec {
    ChildSpec {
        reference: name.to_string(),
        goal: format!("Child {name}"),
        ..ChildSpec::default()
    }
}

fn edge(from: &str, to: &str) -> ChildEdge {
    ChildEdge {
        from: from.to_string(),
        to: to.to_string(),
        unblock: None,
    }
}

fn group() -> TaskRef {
    TaskRef::Id("run".to_string())
}

fn refused(request: ChildrenRequest) -> String {
    batch(group(), request)
        .expect_err("the request is refused")
        .to_string()
}

fn applied(request: ChildrenRequest) -> Applied {
    let batch = batch(group(), request).expect("the request builds a batch");
    run(serde_json::to_value(&batch).unwrap()).expect("the batch applies")
}

fn written(applied: &Applied) -> Vec<(String, TaskDefinition)> {
    applied
        .ops
        .iter()
        .filter_map(|op| match op {
            DefinitionOp::Write { path, bytes } => Some((
                path.as_str().to_string(),
                toml::from_str(std::str::from_utf8(bytes).unwrap()).unwrap(),
            )),
            _ => None,
        })
        .collect()
}

#[test]
fn eight_children_with_edges_apply_as_one_change() {
    let names = ["a1", "b2", "c3", "d4", "e5", "f6", "g7", "h8"];
    let mut edges: Vec<ChildEdge> = names
        .windows(2)
        .map(|pair| edge(pair[1], pair[0]))
        .collect();
    edges.push(ChildEdge {
        unblock: Some(UnblockPoint::Review),
        ..edge("h8", "c3")
    });
    let request = ChildrenRequest {
        children: names.iter().map(|name| child(name)).collect(),
        edges,
    };
    let built = batch(group(), request.clone()).unwrap();
    let kinds: Vec<&str> = built.ops.iter().map(GraphOp::name).collect();
    assert_eq!(kinds[..8], ["create"; 8]);
    assert_eq!(kinds[8..], ["add_edge"; 8]);
    assert!(built.ops[..8].iter().all(|op| matches!(
        op,
        GraphOp::Create { parent, reference: Some(_), .. } if *parent == group()
    )));

    let applied = applied(request);
    assert!(
        applied
            .ops
            .iter()
            .all(|op| matches!(op, DefinitionOp::Write { .. }))
    );
    let files = written(&applied);
    assert_eq!(files.len(), 8);
    let created: Vec<&str> = applied
        .created
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(created, names);
    let after = |slug: &str| -> Vec<(String, UnblockPoint)> {
        let path = format!("tasks/run/tasks/{slug}/task.toml");
        let (_, definition) = files
            .iter()
            .find(|(at, _)| *at == path)
            .unwrap_or_else(|| panic!("no write of {path}"));
        definition
            .after
            .iter()
            .map(|edge| (edge.task.clone(), edge.unblock))
            .collect()
    };
    assert!(after("child-a1").is_empty());
    assert_eq!(
        after("child-b2"),
        [("child-a1".to_string(), UnblockPoint::Merged)]
    );
    assert_eq!(
        after("child-h8"),
        [
            ("child-g7".to_string(), UnblockPoint::Merged),
            ("child-c3".to_string(), UnblockPoint::Review),
        ]
    );
}

#[test]
fn a_cycle_is_refused_naming_the_chain() {
    let request = ChildrenRequest {
        children: vec![child("a"), child("b"), child("c")],
        edges: vec![edge("c", "a"), edge("a", "b"), edge("b", "a")],
    };
    assert_eq!(refused(request), "cycle: a -> b -> a");
    let request = ChildrenRequest {
        children: vec![child("a")],
        edges: vec![edge("a", "a")],
    };
    assert_eq!(
        batch(group(), request).unwrap_err(),
        ChildrenRefusal::Cycle(vec!["a".to_string(), "a".to_string()])
    );
}

#[test]
fn an_edge_leaving_the_group_is_refused_naming_it() {
    let request = ChildrenRequest {
        children: vec![child("a"), child("b")],
        edges: vec![edge("a", "b"), edge("b", "outside")],
    };
    assert_eq!(
        refused(request),
        "edge b -> outside names `outside`, which is not a child of the group"
    );
}

#[test]
fn empty_and_duplicate_refs_are_refused() {
    assert_eq!(refused(ChildrenRequest::default()), "nothing to create");
    let request = ChildrenRequest {
        children: vec![child("a"), child("")],
        edges: Vec::new(),
    };
    assert_eq!(refused(request), "child 2 has no ref");
    let request = ChildrenRequest {
        children: vec![child("a"), child("a")],
        edges: Vec::new(),
    };
    assert_eq!(refused(request), "duplicate ref `a`");
}

#[test]
fn body_and_plans_reach_the_task_file() {
    let request = ChildrenRequest {
        children: vec![
            ChildSpec {
                body: Some("Index every file.".to_string()),
                plans: vec!["design.md".to_string(), "notes.md".to_string()],
                ..child("a")
            },
            ChildSpec {
                plans: vec!["design.md".to_string()],
                ..child("b")
            },
        ],
        edges: Vec::new(),
    };
    let files = written(&applied(request));
    let extra = |slug: &str| {
        let path = format!("tasks/run/tasks/{slug}/task.toml");
        files
            .iter()
            .find(|(at, _)| *at == path)
            .map(|(_, definition)| definition.extra.clone())
            .unwrap_or_else(|| panic!("no write of {path}"))
    };
    let a = extra("child-a");
    assert_eq!(
        a["body"].as_str(),
        Some("Index every file.\n\nPlans: design.md, notes.md")
    );
    assert_eq!(
        a["plans"],
        toml::Value::Array(vec!["design.md".into(), "notes.md".into()])
    );
    let b = extra("child-b");
    assert_eq!(b["body"].as_str(), Some("Plans: design.md"));
}

#[test]
fn a_create_without_body_or_plans_serializes_as_before() {
    let op = GraphOp::Create {
        reference: Some("a".to_string()),
        parent: group(),
        goal: "Do it".to_string(),
        work_kind: None,
        areas: Vec::new(),
        size: None,
        repositories: Vec::new(),
        todos: Vec::new(),
        body: None,
        plans: Vec::new(),
    };
    assert_eq!(
        serde_json::to_string(&op).unwrap(),
        r#"{"op":"create","ref":"a","parent":"run","goal":"Do it"}"#
    );
    let read: GraphOp =
        serde_json::from_value(json!({ "op": "create", "parent": "run", "goal": "Do it" }))
            .unwrap();
    assert!(matches!(read, GraphOp::Create { body: None, ref plans, .. } if plans.is_empty()));
}

#[test]
fn a_create_without_body_or_plans_writes_no_body_key() {
    let files = written(&applied(ChildrenRequest {
        children: vec![child("a")],
        edges: Vec::new(),
    }));
    let (_, definition) = &files[0];
    assert!(!definition.extra.contains_key("body"));
    assert!(!definition.extra.contains_key("plans"));
}
