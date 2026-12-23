//! Tests of the shipped `ship PR` definition for a task in a branch-owning group: a leaf that
//! lands directly goes through `land-group`, one that lands by pull request opens it against the
//! group branch and is never rebased, a leaf outside a group runs as ever. The workflow runs with
//! scripted nodes; the gate of `land` runs in the runtime with the scripted runner.

use std::path::Path;

use bongos_workflow_model::definition::parse;
use bongos_workflow_model::fake::{FakeRunner, Scripted};
use bongos_workflow_model::record::{EndState, RunState};
use bongos_workflow_model::{Event, FailureReason, Limits, NodeKey};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::gate_policy::{
    BY_POLICY, FixedGateRules, GateFacts, GateRuleSource, GateRules, UNATTENDED_REASON,
};
use crate::lifecycle::BY_PERSON;
use crate::runtime::fake::FakeRunner as RuntimeRunner;
use crate::runtime::{RunBinding, RunSetup, RunSpec, Runtime};
use crate::shipped::FILES;
use crate::worktrees::{RunWorktree, TaskCheckout};

const GROUP: &str = "group/feature";
const PR: &str = "https://github.com/acme/widgets/pull/7";
const QUESTION: &str = "Checks passed. Land this step into the group branch?";

fn text() -> &'static str {
    FILES
        .iter()
        .find(|file| file.path == "ship-pr/workflow.toml")
        .unwrap()
        .contents
}

fn ok(value: Value) -> Scripted {
    Scripted::ok(value)
}

/// `ship PR` with the nodes every path may meet scripted to succeed, and `publish` as a task in
/// the given landing mode (`None` for a task outside a group) outputs it.
fn run_of(target: Option<&str>) -> FakeRunner {
    let mut run = FakeRunner::new(parse(text()).unwrap(), Limits::default());
    let publish = match target {
        Some("direct") => json!({ "pr": "", "target": "direct" }),
        Some(target) => json!({ "pr": PR, "target": target }),
        None => json!({ "pr": PR }),
    };
    run.script("publish", [ok(publish)])
        .script(
            "land",
            [ok(json!({ "result": "landed", "group_branch": GROUP }))],
        )
        .script("resolve_group", [ok(json!({ "summary": "resolved" }))])
        .script("rebase", [ok(json!({ "result": "rebased" }))])
        .script("fix", [ok(json!({ "summary": "fixed" }))])
        .script("push", [ok(json!({ "result": "pushed" }))])
        .script("ci", [ok(json!({ "result": "green" }))])
        .script("merge", [ok(json!({ "result": "merged" }))])
        .script("deploy", [ok(json!({ "result": "satisfied" }))]);
    run
}

fn order(run: &FakeRunner) -> Vec<&str> {
    run.started.iter().map(|key| key.node.as_str()).collect()
}

#[test]
fn a_direct_leaf_lands_through_land_group_with_no_pull_request() {
    let mut run = run_of(Some("direct"));
    let state = run.run();
    assert_eq!(state.ended, Some((EndState::Succeeded, None)), "{state:#?}");
    assert_eq!(order(&run), ["publish", "land"]);
    let land = parse(text()).unwrap();
    let land = land.node("land").unwrap();
    assert_eq!(land.use_node.as_ref().unwrap().value, "land-group");
    assert!(land.gate.is_some(), "a gate before landing");
}

#[test]
fn a_pull_request_leaf_goes_to_ci_against_the_group_branch_and_is_never_rebased() {
    let mut run = run_of(Some("group"));
    let state = run.run();
    assert_eq!(state.ended, Some((EndState::Succeeded, None)), "{state:#?}");
    assert_eq!(order(&run), ["publish", "ci", "merge", "deploy"]);
    assert_eq!(run.starts_of("rebase"), 0);
    // A red check is fixed and pushed as ever, and the rebase is still not met.
    let mut run = run_of(Some("group"));
    run.script(
        "ci",
        [
            ok(json!({ "result": "red" })),
            ok(json!({ "result": "green" })),
        ],
    );
    run.run();
    assert_eq!(
        order(&run),
        ["publish", "ci", "fix", "push", "ci", "merge", "deploy"]
    );
}

#[test]
fn a_stacked_leaf_outside_a_group_still_rebases_when_its_parent_merged() {
    let mut run = run_of(None);
    let state = run.run();
    assert_eq!(state.ended, Some((EndState::Succeeded, None)), "{state:#?}");
    assert_eq!(order(&run), ["publish", "rebase", "ci", "merge", "deploy"]);
}

#[test]
fn a_leaf_outside_a_group_runs_its_old_nodes_even_when_publish_names_no_target() {
    let definition = parse(text()).unwrap();
    let publish = definition.node("publish").unwrap();
    let target = publish.output.iter().find(|field| field.name == "target");
    assert!(target.is_some_and(|field| field.optional));
}

#[test]
fn a_conflict_routes_to_resolve_and_lands_again() {
    let mut run = run_of(Some("direct"));
    run.script(
        "land",
        [
            ok(json!({ "result": "conflict", "group_branch": GROUP })),
            ok(json!({ "result": "landed", "group_branch": GROUP })),
        ],
    );
    let state = run.run();
    assert_eq!(state.ended, Some((EndState::Succeeded, None)), "{state:#?}");
    assert_eq!(order(&run), ["publish", "land", "resolve_group", "land"]);
}

#[test]
fn conflicts_that_never_resolve_end_the_run_failed() {
    let mut run = run_of(Some("direct"));
    run.script(
        "land",
        [ok(json!({ "result": "conflict", "group_branch": GROUP }))],
    );
    let state = run.run();
    assert!(
        matches!(state.ended, Some((EndState::Failed, Some(_)))),
        "{state:#?}"
    );
    assert_eq!(run.starts_of("resolve_group"), 3);
}

#[test]
fn a_halt_ends_the_run_with_landing_contended() {
    let mut run = run_of(Some("direct"));
    run.script("land", [Scripted::Fail(FailureReason::LandingContended)]);
    let state = run.run();
    match state.ended {
        Some((EndState::Failed, Some(failure))) => {
            assert_eq!(failure.reason, FailureReason::LandingContended);
        }
        other => panic!("expected a failed end, got {other:?}"),
    }
    assert_eq!(run.starts_of("resolve_group"), 0);
}

// The gate of `land` in the runtime.

const RUN: &str = "01890a5d-ac96-774b-bcce-b30200000004";
const COMMIT: &str = "0123456789abcdef0123";

fn binding(root: &Path) -> RunBinding {
    RunBinding {
        workflow: "ship PR".to_string(),
        task_id: "leaf-1".to_string(),
        task_dir: root.to_path_buf(),
        run_dir: root.to_path_buf(),
        attempt_dir: root.join("attempt"),
        worktree: RunWorktree {
            git_dir: root.join(".git"),
            run_dir: root.to_path_buf(),
            path: root.join("run"),
            branch: "run".to_string(),
        },
        checkout: TaskCheckout {
            slug: "leaf".to_string(),
            worktree: Some(root.to_path_buf()),
            branch: Some("leaf".to_string()),
        },
        inputs: Vec::new(),
        setup: RunSetup {
            gate: Some(GateFacts {
                workflow: "ship PR".to_string(),
                layer: "shipped".to_string(),
                definition_hash: "hash".to_string(),
                repository: None,
            }),
            ..RunSetup::default()
        },
    }
}

fn gated_runtime(root: &Path, source: Box<dyn GateRuleSource>) -> Runtime<RuntimeRunner> {
    let mut runner = RuntimeRunner::new();
    runner.auto_finish = true;
    runner
        .script("publish", json!({ "pr": "", "target": "direct" }))
        .script("land", json!({ "result": "landed", "group_branch": GROUP }));
    let mut runtime = Runtime::new(Limits::default(), runner);
    runtime.set_gate_rules(source);
    runtime
        .add(RunSpec {
            id: RUN.to_string(),
            definition: parse(text()).unwrap(),
            attempt_dir: root.join("attempt"),
            loop_bound: 5,
        })
        .unwrap();
    runtime.bind(RUN, binding(root));
    runtime
}

fn drive(runtime: &mut Runtime<RuntimeRunner>) {
    for _ in 0..6 {
        runtime.tick();
    }
}

fn started(runtime: &Runtime<RuntimeRunner>) -> Vec<String> {
    runtime
        .runner()
        .started
        .iter()
        .map(|(_, key)| key.node.clone())
        .collect()
}

fn open_gates(state: &RunState) -> Vec<(String, String)> {
    state
        .open_gates
        .iter()
        .map(|(key, gate)| (key.node.clone(), gate.clone()))
        .collect()
}

#[test]
fn a_direct_leafs_run_opens_the_land_gate_and_lands_only_once_approved() {
    let temp = TempDir::new().unwrap();
    let source = FixedGateRules::new(GateRules::Read(Vec::new()));
    let mut runtime = gated_runtime(temp.path(), Box::new(source));
    drive(&mut runtime);

    assert_eq!(started(&runtime), ["publish"], "land has not started");
    let state = runtime.state(RUN).unwrap();
    assert_eq!(
        open_gates(&state),
        [("land".to_string(), QUESTION.to_string())]
    );
    assert!(state.ended.is_none());

    runtime
        .close_gate(RUN, NodeKey::new("land", 1), BY_PERSON, None, None)
        .unwrap();
    drive(&mut runtime);

    assert_eq!(started(&runtime), ["publish", "land"]);
    let state = runtime.state(RUN).unwrap();
    assert_eq!(state.ended, Some((EndState::Succeeded, None)), "{state:#?}");
}

#[test]
fn with_unattended_approvals_the_land_gate_closes_by_policy_with_a_pending_decision() {
    let temp = TempDir::new().unwrap();
    let source = FixedGateRules::new(GateRules::Read(Vec::new()));
    source.set_unattended(Some(COMMIT));
    let mut runtime = gated_runtime(temp.path(), Box::new(source));
    drive(&mut runtime);

    assert_eq!(started(&runtime), ["publish", "land"]);
    let closed: Vec<String> = runtime
        .events(RUN)
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            Event::GateClosed { key, by, .. } if by == BY_POLICY => Some(key.node.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(closed, ["land"]);
    let state = runtime.state(RUN).unwrap();
    assert_eq!(state.decisions.len(), 1);
    assert_eq!(state.decisions[0].key, NodeKey::new("land", 1));
    assert_eq!(state.decisions[0].decision.question, QUESTION);
    assert_eq!(state.decisions[0].decision.why, UNATTENDED_REASON);
    assert_eq!(state.ended, Some((EndState::Succeeded, None)), "{state:#?}");
}
