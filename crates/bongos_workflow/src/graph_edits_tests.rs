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

    assert_eq!(
        runtime.graph_edits_submitted("r1", &plan(), "p", "c-1"),
        Ok(true)
    );
    assert_eq!(
        runtime.graph_edits_submitted("r1", &plan(), "p", "c-1"),
        Ok(false),
        "once"
    );
    assert!(runtime.graph_edits_ended("r1", &plan(), landed("c-1")));
    let submissions = runtime.take_graph_edit_submissions();
    assert_eq!(submissions.len(), 1);
    assert_eq!(submissions[0].field, "more");
    assert_eq!(finishes_of(&runtime, "r1", &plan()), 0);
    // A late word of the first field's change, while the second lands, is not recorded.
    assert!(
        runtime
            .graph_edits_submitted("r1", &plan(), "p", "c-1")
            .is_err()
    );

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

/// `PLANNER`, landing at its end.
fn run_end_planner() -> bongos_workflow_model::Definition {
    parse(&PLANNER.replace(
        "scope = \"own-subtree\"",
        "scope = \"own-subtree\"\nland_at = \"run-end\"",
    ))
    .unwrap()
}

fn add_run_end(runtime: &mut Runtime<FakeRunner>, dir: &TempDir, id: &str) -> RunSpec {
    let spec = RunSpec {
        id: id.to_string(),
        definition: run_end_planner(),
        attempt_dir: dir.path().join(id),
        loop_bound: 5,
    };
    runtime.add(spec.clone()).unwrap();
    spec
}

fn staged(created: &[(&str, &str)]) -> GraphEditReceipt {
    GraphEditReceipt::Staged {
        project: "p".to_string(),
        created: created
            .iter()
            .map(|(name, id)| (name.to_string(), id.to_string()))
            .collect(),
    }
}

fn ref_batch(name: &str, goal: &str) -> serde_json::Value {
    json!({ "ops": [{ "op": "create", "ref": name, "parent": "t", "goal": goal }] })
}

// A run that lands at its end stages each field: `GraphEditsStaged` records the ids its creates
// got before the try's finish, a later field is checked on top of the earlier ones and may name
// their refs, and the run-end batches are the fields of the latest tries, in order.
#[test]
fn a_run_end_run_stages_each_field_with_its_ids_before_the_finish() {
    let dir = TempDir::new().unwrap();
    let mut runtime = runtime(Limits::default());
    runtime.runner_mut().script(
        "plan",
        json!({ "edits": ref_batch("a", "First"), "more": ref_batch("b", "Second") }),
    );
    add_run_end(&mut runtime, &dir, "r1");
    settle(&mut runtime);

    let [first] = runtime.take_graph_edit_submissions().try_into().unwrap();
    assert!(first.earlier.is_empty());
    assert!(runtime.graph_edits_ended("r1", &plan(), staged(&[("a", "id-a")])));
    let [second] = runtime.take_graph_edit_submissions().try_into().unwrap();
    assert_eq!(second.field, "more");
    assert_eq!(second.earlier, [ref_batch("a", "First")]);
    assert_eq!(second.refs.get("a").map(String::as_str), Some("id-a"));
    assert_eq!(finishes_of(&runtime, "r1", &plan()), 0);
    assert!(runtime.graph_edits_ended("r1", &plan(), staged(&[("b", "id-b")])));
    settle(&mut runtime);

    let events = runtime.events("r1").unwrap();
    let kinds: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            Event::GraphEditsStaged {
                key, try_number: 1, ..
            } if *key == plan() => Some("staged"),
            Event::NodeFinished { key, .. } if *key == plan() => Some("finished"),
            Event::GraphEditsSubmitted { .. } | Event::GraphEditsLanded { .. } => Some("landed"),
            _ => None,
        })
        .collect();
    assert_eq!(
        kinds,
        ["staged", "staged", "finished"],
        "nothing lands per step"
    );
    let state = state(&runtime, "r1");
    assert_eq!(
        state.ended.as_ref().map(|(state, _)| *state),
        Some(EndState::Succeeded),
        "without the engine's hold the end is appended as today"
    );
    let batches = crate::graph_edits::run_end_batches(&run_end_planner(), &state);
    let fields: Vec<(&str, &serde_json::Value)> = batches
        .iter()
        .map(|batch| (batch.field.as_str(), &batch.batch))
        .collect();
    assert_eq!(
        fields,
        [
            ("edits", &ref_batch("a", "First")),
            ("more", &ref_batch("b", "Second"))
        ]
    );
    let created: BTreeMap<String, String> = [("a", "id-a"), ("b", "id-b")]
        .iter()
        .map(|(name, id)| (name.to_string(), id.to_string()))
        .collect();
    assert!(batches.iter().all(|batch| batch.created == created));
}

// Only the latest finished try of each key goes into the run-end change, in the order those
// tries finished; a key whose latest try failed gives none.
#[test]
fn run_end_batches_take_the_latest_try_of_each_key_in_finish_order() {
    let definition = parse(
        r#"
schema = 1
name = "three"
start = "plan"

[graph_edits]
scope = "own-subtree"
land_at = "run-end"

[nodes.plan]
kind = "agent"
output = { edits = { type = "graph_edits" } }
routes = [{ to = "refine" }]

[nodes.refine]
kind = "agent"
output = { edits = { type = "graph_edits" } }
routes = [{ to = "write" }]

[nodes.write]
kind = "agent"
output = { edits = { type = "graph_edits" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#,
    )
    .unwrap();
    let key = |node: &str| NodeKey::new(node, 1);
    let start = |node: &str, try_number| Event::NodeStarted {
        key: key(node),
        try_number,
        pid: 0,
        pid_start_time: 0,
    };
    let finish = |node: &str, try_number, result: Option<serde_json::Value>| Event::NodeFinished {
        key: key(node),
        try_number,
        failure: result.is_none().then(|| {
            bongos_workflow_model::Failure::new(
                FailureReason::AgentExitedNonzero,
                Some(key(node)),
                "no",
            )
        }),
        result,
        cost_usd: 0.0,
        turns: None,
        elapsed_ms: 0,
        session_id: None,
        confinement_refusals: Vec::new(),
        tokens: None,
        stop: Default::default(),
    };
    let stage = |node: &str, try_number, id: &str| Event::GraphEditsStaged {
        key: key(node),
        try_number,
        created: [(node.to_string(), id.to_string())].into(),
    };
    let edits = |goal: &str| Some(json!({ "edits": ref_batch(goal, goal) }));
    let events = vec![
        Event::Created,
        start("plan", 1),
        stage("plan", 1, "p1"),
        finish("plan", 1, edits("plan")),
        start("refine", 1),
        stage("refine", 1, "r1"),
        finish("refine", 1, edits("refine")),
        start("write", 1),
        stage("write", 1, "w1"),
        finish("write", 1, edits("write-1")),
        // A retry step of `write` after a refused landing: its second try replaces the first.
        start("write", 2),
        stage("write", 2, "w2"),
        finish("write", 2, edits("write-2")),
        // `refine` again, failing: its latest try gives nothing.
        start("refine", 2),
        finish("refine", 2, None),
    ];
    let state = bongos_workflow_model::replay(&events);
    let batches = crate::graph_edits::run_end_batches(&definition, &state);
    let picked: Vec<(String, u32, serde_json::Value, String)> = batches
        .into_iter()
        .map(|batch| {
            let id = batch.created.values().next().cloned().unwrap_or_default();
            (batch.key.node, batch.try_number, batch.batch, id)
        })
        .collect();
    assert_eq!(
        picked,
        [
            (
                "plan".to_string(),
                1,
                ref_batch("plan", "plan"),
                "p1".to_string()
            ),
            (
                "write".to_string(),
                2,
                ref_batch("write-2", "write-2"),
                "w2".to_string()
            ),
        ]
    );
}

// The engine holds a succeeded end of a run that lands at its end: `Ending` keeps it Waiting on
// you with no run slot; a quit appends no `Interrupted`; the next load keeps it held, never
// queued, and offers it to the engine again; a failed landing ends it Failed at its last key,
// which a retry step reruns, and only `Ended` clears the ending.
#[test]
fn an_ending_run_is_held_never_interrupted_and_reoffered_at_load() {
    let dir = TempDir::new().unwrap();
    let mut runtime = runtime(Limits::default());
    runtime.hold_success(true);
    runtime
        .runner_mut()
        .script("plan", json!({ "edits": ref_batch("a", "First") }));
    let spec = add_run_end(&mut runtime, &dir, "r1");
    settle(&mut runtime);
    runtime.take_graph_edit_submissions();
    assert!(runtime.graph_edits_ended("r1", &plan(), staged(&[("a", "id-a")])));
    settle(&mut runtime);
    assert_eq!(runtime.take_settling(), ["r1"]);

    runtime.begin_ending("r1").unwrap();
    runtime.begin_ending("r1").unwrap();
    runtime.record_ending("r1", "c-1").unwrap();
    let state = state(&runtime, "r1");
    assert_eq!(state.ending, Some(Some("c-1".to_string())));
    assert_eq!(
        crate::lifecycle::RunStatus::of(&state),
        crate::lifecycle::RunStatus::WaitingOnYou
    );
    assert!(!runtime.is_queued("r1"));
    // A resume does not make it execute: it is offered to the engine's settlement again.
    runtime.resume("r1").unwrap();
    settle(&mut runtime);
    assert!(!runtime.is_queued("r1"));
    assert_eq!(runtime.take_settling(), ["r1"]);
    let endings = |runtime: &Runtime<FakeRunner>| {
        runtime
            .events("r1")
            .unwrap()
            .iter()
            .filter(|event| matches!(event, Event::Ending { .. }))
            .count()
    };
    assert_eq!(endings(&runtime), 2, "one Ending without a change, once");

    runtime.quit();
    assert!(
        !runtime
            .events("r1")
            .unwrap()
            .iter()
            .any(|event| matches!(event, Event::Interrupted { .. }))
    );
    drop(runtime);

    let mut runtime = self::runtime(Limits::default());
    runtime.hold_success(true);
    runtime.load(spec).unwrap();
    assert!(!runtime.is_queued("r1"));
    assert_eq!(runtime.take_settling(), ["r1"]);
    settle(&mut runtime);
    assert!(runtime.runner().started.is_empty(), "never executing again");
    assert!(runtime.take_settling().is_empty());
    let loaded = self::state(&runtime, "r1");
    assert_eq!(loaded.ending, Some(Some("c-1".to_string())));
    assert!(loaded.interrupted.is_empty());
    assert_eq!(
        crate::present::gates::reasons(&loaded),
        [crate::graph_edits::RUN_END_LANDING]
    );

    let failure = crate::graph_edits::run_end_failure(&loaded, "refused: no");
    runtime
        .settle("r1", crate::runtime::Settlement::Fail(failure))
        .unwrap();
    let failed = self::state(&runtime, "r1");
    let (end, failure) = failed.ended.clone().unwrap();
    assert_eq!(end, EndState::Failed);
    assert_eq!(failure.unwrap().node, Some(NodeKey::new("write", 1)));
    assert_eq!(failed.ending, None);
    assert_eq!(failed.ending_changes, ["c-1"]);
    assert_eq!(
        bongos_workflow_model::scheduler::retry_set(
            &run_end_planner(),
            &failed,
            &Limits::default()
        ),
        [NodeKey::new("write", 1)]
    );
}
