//! The runtime's hold of a try whose graph edits land: the key keeps running with no session or
//! run slot, its fields are submitted one at a time, its finish is appended only after every
//! landing ended, a refusal fails it for good, and with no sink it fails at once.

use std::collections::BTreeMap;

use bongos_workflow_model::record::EndState;
use bongos_workflow_model::{Event, FailureReason, Limits, NodeKey, RunState, parse};
use serde_json::json;
use tempfile::TempDir;

use crate::graph_edits::{GRAPH_EDITS_OFF, GraphEditReceipt, SubmittedChange};
use crate::runtime::fake::FakeRunner;
use crate::runtime::{RunSpec, Runtime};

const PLANNER: &str = r#"
schema = 1
name = "planner"
start = "plan"

[graph_edits]
scope = "own-subtree"

[nodes.plan]
kind = "agent"
output = { edits = { type = "graph_edits" }, more = { type = "graph_edits", optional = true } }
routes = [{ to = "write" }]

[nodes.write]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

fn plan() -> NodeKey {
    NodeKey::new("plan", 1)
}

fn batch(goal: &str) -> serde_json::Value {
    json!({ "ops": [{ "op": "create", "parent": "t", "goal": goal }] })
}

fn runtime(limits: Limits) -> Runtime<FakeRunner> {
    let mut runtime = Runtime::new(limits, FakeRunner::new());
    runtime.runner_mut().auto_finish = true;
    runtime.set_graph_edits(true);
    runtime
}

fn add(runtime: &mut Runtime<FakeRunner>, dir: &TempDir, id: &str) {
    runtime
        .add(RunSpec {
            id: id.to_string(),
            definition: parse(PLANNER).unwrap(),
            attempt_dir: dir.path().join(id),
            loop_bound: 5,
        })
        .unwrap();
}

fn settle(runtime: &mut Runtime<FakeRunner>) {
    for _ in 0..20 {
        if !runtime.tick() {
            break;
        }
    }
}

fn landed(change: &str) -> GraphEditReceipt {
    GraphEditReceipt::Landed {
        project: "p".to_string(),
        change_id: change.to_string(),
        commit: format!("commit-{change}"),
        created: BTreeMap::new(),
    }
}

fn finishes_of(runtime: &Runtime<FakeRunner>, run: &str, key: &NodeKey) -> usize {
    runtime
        .events(run)
        .unwrap()
        .iter()
        .filter(
            |event| matches!(event, Event::NodeFinished { key: finished, .. } if finished == key),
        )
        .count()
}

fn state(runtime: &Runtime<FakeRunner>, run: &str) -> RunState {
    runtime.state(run).unwrap()
}

#[test]
fn a_held_key_holds_no_slot_and_finishes_only_after_each_field_landed_in_turn() {
    let dir = TempDir::new().unwrap();
    let mut runtime = runtime(Limits {
        max_concurrent_runs: 1,
        max_concurrent_sessions: Some(1),
        ..Limits::default()
    });
    runtime.runner_mut().script(
        "plan",
        json!({ "edits": batch("First"), "more": batch("Second") }),
    );
    add(&mut runtime, &dir, "r1");
    settle(&mut runtime);

    let submissions = runtime.take_graph_edit_submissions();
    assert_eq!(submissions.len(), 1, "one field at a time");
    assert_eq!(submissions[0].field, "edits");
    assert_eq!(submissions[0].batch, batch("First"));
    assert_eq!(runtime.landing_graph_edits("r1"), vec![plan()]);
    assert_eq!(runtime.sessions_in_flight(), 0);
    assert!(state(&runtime, "r1").running.contains_key(&plan()));
    assert_eq!(finishes_of(&runtime, "r1", &plan()), 0);

    // The held run frees its run slot and session: another run starts meanwhile.
    runtime
        .runner_mut()
        .script("plan", json!({ "edits": null }));
    add(&mut runtime, &dir, "r2");
    settle(&mut runtime);
    assert!(
        runtime.runner().started.iter().any(|(run, _)| run == "r2"),
        "the second run started while the first one's key was held"
    );

    assert!(runtime.graph_edits_submitted("r1", &plan(), "p", "c-1"));
    assert!(
        !runtime.graph_edits_submitted("r1", &plan(), "p", "c-1"),
        "once"
    );
    assert!(runtime.graph_edits_ended("r1", &plan(), landed("c-1")));
    let submissions = runtime.take_graph_edit_submissions();
    assert_eq!(submissions.len(), 1);
    assert_eq!(submissions[0].field, "more");
    assert_eq!(finishes_of(&runtime, "r1", &plan()), 0);
    // A late word of the first field's change, while the second lands, is not recorded.
    assert!(!runtime.graph_edits_submitted("r1", &plan(), "p", "c-1"));

    // The receipt names its change; the submission is recorded from it when it was not yet.
    assert!(runtime.graph_edits_ended("r1", &plan(), landed("c-2")));
    settle(&mut runtime);
    let events = runtime.events("r1").unwrap();
    let kinds: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            Event::GraphEditsSubmitted { change_id, .. } if change_id == "c-1" => Some("s1"),
            Event::GraphEditsLanded { change_id, .. } if change_id == "c-1" => Some("l1"),
            Event::GraphEditsSubmitted { change_id, .. } if change_id == "c-2" => Some("s2"),
            Event::GraphEditsLanded { change_id, .. } if change_id == "c-2" => Some("l2"),
            Event::NodeFinished { key, .. } if *key == plan() => Some("finished"),
            _ => None,
        })
        .collect();
    assert_eq!(kinds, ["s1", "l1", "s2", "l2", "finished"]);
    assert!(runtime.landing_graph_edits("r1").is_empty());
    assert_eq!(
        state(&runtime, "r1").ended.map(|(state, _)| state),
        Some(EndState::Succeeded)
    );
    assert!(
        !runtime.graph_edits_ended("r1", &plan(), landed("c-3")),
        "nothing is held"
    );
}

#[test]
fn a_refused_landing_fails_the_key_without_a_retry() {
    let dir = TempDir::new().unwrap();
    let mut runtime = runtime(Limits::default());
    runtime
        .runner_mut()
        .script("plan", json!({ "edits": batch("First") }));
    add(&mut runtime, &dir, "r1");
    settle(&mut runtime);
    assert_eq!(runtime.take_graph_edit_submissions().len(), 1);

    let receipt = GraphEditReceipt::Refused {
        change: Some(SubmittedChange {
            project: "p".to_string(),
            change_id: "c-1".to_string(),
        }),
        cause: "conflict in tasks/a/task.toml".to_string(),
    };
    assert!(runtime.graph_edits_ended("r1", &plan(), receipt));
    settle(&mut runtime);

    let state = state(&runtime, "r1");
    let failure = state.last_finish(&plan()).unwrap().failure.clone().unwrap();
    assert_eq!(failure.reason, FailureReason::GraphEditRefused);
    assert_eq!(
        failure.detail,
        "graph edit refused: conflict in tasks/a/task.toml"
    );
    assert_eq!(state.ended.map(|(state, _)| state), Some(EndState::Failed));
    let starts = runtime
        .runner()
        .started
        .iter()
        .filter(|(_, key)| *key == plan())
        .count();
    assert_eq!(starts, 1);
    assert!(runtime.take_graph_edit_submissions().is_empty());
}

#[test]
fn with_no_sink_a_key_returning_graph_edits_fails_at_once() {
    let dir = TempDir::new().unwrap();
    let mut runtime = runtime(Limits::default());
    runtime.set_graph_edits(false);
    runtime
        .runner_mut()
        .script("plan", json!({ "edits": batch("First") }));
    add(&mut runtime, &dir, "r1");
    settle(&mut runtime);

    assert!(runtime.take_graph_edit_submissions().is_empty());
    let failure = state(&runtime, "r1")
        .last_finish(&plan())
        .unwrap()
        .failure
        .clone()
        .unwrap();
    assert_eq!(failure.reason, FailureReason::GraphEditRefused);
    assert_eq!(failure.detail, GRAPH_EDITS_OFF);
}

#[test]
fn a_resume_never_restarts_a_key_whose_graph_edits_land_and_a_cancel_lets_it_go() {
    let dir = TempDir::new().unwrap();
    let mut runtime = runtime(Limits::default());
    runtime
        .runner_mut()
        .script("plan", json!({ "edits": batch("First") }));
    add(&mut runtime, &dir, "r1");
    settle(&mut runtime);
    assert_eq!(runtime.take_graph_edit_submissions().len(), 1);

    runtime.halt("r1").unwrap();
    let resumed = runtime.resume("r1").unwrap();
    assert!(resumed.is_empty(), "{resumed:?}");
    assert_eq!(runtime.landing_graph_edits("r1"), vec![plan()]);

    runtime.cancel("r1").unwrap();
    assert!(runtime.landing_graph_edits("r1").is_empty());
    assert!(!runtime.graph_edits_ended("r1", &plan(), landed("c-1")));
}
