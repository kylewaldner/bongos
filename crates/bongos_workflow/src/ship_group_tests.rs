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

// The shipped group runs: `design group`, `update group branch` and `ship group`.

const MERGE_QUESTION: &str = "CI is green. Merge this pull request?";

fn shipped_text(dir: &str) -> &'static str {
    FILES
        .iter()
        .find(|file| file.path == format!("{dir}/workflow.toml"))
        .unwrap()
        .contents
}

/// `ship group` with every node scripted to succeed on its first pass.
fn ship_group_run() -> FakeRunner {
    let mut run = FakeRunner::new(
        parse(shipped_text("ship-group")).unwrap(),
        Limits::default(),
    );
    run.script("update", [ok(json!({ "result": "merged", "oid": "abc" }))])
        .script("resolve", [ok(json!({ "summary": "resolved" }))])
        .script("give_back", [ok(json!({ "result": "up-to-date" }))])
        .script("guard", [ok(json!({ "result": "passed", "head": COMMIT }))])
        .script("publish", [ok(json!({ "pr": PR }))])
        .script("fix", [ok(json!({ "summary": "fixed" }))])
        .script("ci", [ok(json!({ "result": "green" }))])
        .script("merge", [ok(json!({ "result": "merged", "merged": PR }))]);
    run
}

#[test]
fn every_shipped_group_workflow_validates_and_has_a_give_back() {
    use crate::definitions::{SHIPPED_FILES, materialize, validate_definitions};
    use bongos_workflow_model::LayerDirs;
    let temp = TempDir::new().unwrap();
    let shipped = temp.path().join("shipped");
    materialize(&shipped, SHIPPED_FILES).unwrap();
    let dirs = LayerDirs {
        shipped: Some(shipped),
        ..LayerDirs::default()
    };
    assert_eq!(crate::shipped::GROUP_WORKFLOWS.len(), 3);
    for name in crate::shipped::GROUP_WORKFLOWS {
        let template = crate::shipped::template(name).expect("a shipped template");
        let report = validate_definitions(
            &dirs,
            Some(name),
            crate::definitions::NeedsJudge::Exactly(None),
        )
        .unwrap();
        assert_eq!(report.error_count(), 0, "{name}: {}", report.render());
        assert_eq!(report.warning_count(), 0, "{name}: {}", report.render());
        let definition = parse(shipped_text(template.dir)).unwrap();
        assert_eq!(definition.name, *name);
        assert!(
            crate::task_link::has_group_give_back(&definition),
            "{name} has no group-give-back node"
        );
    }
}

#[test]
fn ship_group_updates_gives_back_guards_then_opens_one_pull_request_and_merges_it() {
    let mut run = ship_group_run();
    let state = run.run();
    assert_eq!(state.ended, Some((EndState::Succeeded, None)), "{state:#?}");
    assert_eq!(
        order(&run),
        ["update", "give_back", "guard", "publish", "ci", "merge"]
    );
    let definition = parse(shipped_text("ship-group")).unwrap();
    for (node, used) in [
        ("update", crate::builtin_group_update::GROUP_UPDATE_USE),
        ("give_back", crate::task_link::GROUP_GIVE_BACK_USE),
        ("guard", crate::builtin_group_guard::GROUP_FINISH_GUARD_USE),
        ("publish", crate::builtin_publish::PUBLISH_USE),
    ] {
        let found = definition.node(node).unwrap();
        assert_eq!(found.use_node.as_ref().unwrap().value, used, "{node}");
    }
    // The group's result becomes the pull request publish opened.
    let publish = definition.node("publish").unwrap();
    assert!(
        publish
            .output
            .iter()
            .any(|field| field.name == "pr" && field.outcome.is_some())
    );
    // Ship PR's merge, gated: never an ungated merge.
    let merge = definition.node("merge").unwrap();
    assert_eq!(merge.script.as_ref().unwrap().value, "merge_pr.py");
    assert!(merge.gate.is_some());
    assert!(
        definition.nodes.iter().all(|node| node
            .use_node
            .as_ref()
            .is_none_or(|used| used.value != "merge")),
        "no ungated merge built-in"
    );
    assert_eq!(
        crate::shipped::files_of(crate::shipped::template("ship-group").unwrap())
            .find(|(path, _)| *path == "merge_pr.py")
            .map(|(_, text)| text),
        crate::shipped::files_of(crate::shipped::template("ship-pr").unwrap())
            .find(|(path, _)| *path == "merge_pr.py")
            .map(|(_, text)| text),
        "ship group merges with ship PR's script"
    );
}

#[test]
fn ship_group_publishes_nothing_when_the_guard_fails() {
    let mut run = ship_group_run();
    run.script("guard", [Scripted::Fail(FailureReason::UnfinishedWork)]);
    let state = run.run();
    assert!(
        matches!(state.ended, Some((EndState::Failed, Some(_)))),
        "{state:#?}"
    );
    assert_eq!(run.starts_of("publish"), 0);
    assert_eq!(run.starts_of("merge"), 0);
}

#[test]
fn a_red_check_is_fixed_given_back_and_guarded_again_before_the_same_pull_request() {
    let mut run = ship_group_run();
    run.script(
        "ci",
        [
            ok(json!({ "result": "red" })),
            ok(json!({ "result": "green" })),
        ],
    );
    run.script(
        "publish",
        [ok(json!({ "pr": PR })), ok(json!({ "pr": PR }))],
    );
    let state = run.run();
    assert_eq!(state.ended, Some((EndState::Succeeded, None)), "{state:#?}");
    assert_eq!(
        order(&run),
        [
            "update",
            "give_back",
            "guard",
            "publish",
            "ci",
            "fix",
            "give_back",
            "guard",
            "publish",
            "ci",
            "merge"
        ]
    );
}

#[test]
fn a_conflicting_update_is_resolved_and_given_back_before_the_guard() {
    let mut run = ship_group_run();
    run.script(
        "update",
        [ok(json!({ "result": "conflict", "files": ["a.rs"] }))],
    );
    let state = run.run();
    assert_eq!(state.ended, Some((EndState::Succeeded, None)), "{state:#?}");
    assert_eq!(
        order(&run)[..4],
        ["update", "resolve", "give_back", "guard"]
    );
}

#[test]
fn design_group_creates_the_steps_in_its_own_subtree_and_gives_its_documents_back() {
    use bongos_workflow_model::definition::Scope;
    let definition = parse(shipped_text("design-group")).unwrap();
    assert_eq!(
        definition.graph_edits.as_ref().map(|decl| decl.scope.value),
        Some(Scope::OwnSubtree)
    );
    let mut run = FakeRunner::new(definition, Limits::default());
    run.script("design", [ok(json!({ "summary": "three steps" }))])
        .script("give_back", [ok(json!({ "result": "given-back" }))]);
    let state = run.run();
    assert_eq!(state.ended, Some((EndState::Succeeded, None)), "{state:#?}");
    assert_eq!(order(&run), ["design", "give_back"]);
    let prompt = crate::shipped::files_of(crate::shipped::template("design-group").unwrap())
        .find(|(path, _)| *path == "design.md")
        .unwrap()
        .1;
    assert!(prompt.contains("create_children"), "{prompt}");
    assert!(prompt.contains("Do not push"), "{prompt}");
}

// The merge gate of `ship group` in the runtime.

const FINISH_RUN: &str = "01890a5d-ac96-774b-bcce-b30200000014";

fn ship_group_runtime(root: &Path) -> Runtime<RuntimeRunner> {
    let mut runner = RuntimeRunner::new();
    runner.auto_finish = true;
    runner
        .script("update", json!({ "result": "up-to-date" }))
        .script("give_back", json!({ "result": "up-to-date" }))
        .script("guard", json!({ "result": "passed", "head": COMMIT }))
        .script("publish", json!({ "pr": PR }))
        .script("ci", json!({ "result": "green" }))
        .script("merge", json!({ "result": "merged", "merged": PR }));
    let mut runtime = Runtime::new(Limits::default(), runner);
    runtime.set_gate_rules(Box::new(FixedGateRules::new(GateRules::Read(Vec::new()))));
    runtime
        .add(RunSpec {
            id: FINISH_RUN.to_string(),
            definition: parse(shipped_text("ship-group")).unwrap(),
            attempt_dir: root.join("attempt"),
            loop_bound: 5,
        })
        .unwrap();
    let mut binding = binding(root);
    binding.workflow = "ship group".to_string();
    if let Some(gate) = binding.setup.gate.as_mut() {
        gate.workflow = "ship group".to_string();
    }
    runtime.bind(FINISH_RUN, binding);
    runtime
}

#[test]
fn the_finish_run_waits_at_the_merge_gate_before_merging() {
    let temp = TempDir::new().unwrap();
    let mut runtime = ship_group_runtime(temp.path());
    for _ in 0..10 {
        runtime.tick();
    }
    assert_eq!(
        started(&runtime),
        ["update", "give_back", "guard", "publish", "ci"],
        "merge has not started"
    );
    let state = runtime.state(FINISH_RUN).unwrap();
    assert_eq!(
        open_gates(&state),
        [("merge".to_string(), MERGE_QUESTION.to_string())]
    );
    assert!(state.ended.is_none());

    runtime
        .close_gate(FINISH_RUN, NodeKey::new("merge", 1), BY_PERSON, None, None)
        .unwrap();
    for _ in 0..6 {
        runtime.tick();
    }
    assert_eq!(
        started(&runtime),
        ["update", "give_back", "guard", "publish", "ci", "merge"]
    );
    let state = runtime.state(FINISH_RUN).unwrap();
    assert_eq!(state.ended, Some((EndState::Succeeded, None)), "{state:#?}");
}

#[test]
fn a_test_mode_ship_group_passes_the_guard_and_reaches_publish() {
    use bongos_workflow_model::schema;
    let temp = TempDir::new().unwrap();
    let mut runtime = ship_group_runtime(temp.path());
    runtime.set_test_mode(FINISH_RUN, true);
    for _ in 0..10 {
        runtime.tick();
    }
    let state = runtime.state(FINISH_RUN).unwrap();
    let guard = state
        .last_finish(&NodeKey::new("guard", 1))
        .expect("the guard finished");
    let result = guard.result.clone().expect("the guard passed");
    assert_eq!(result["result"], "passed", "{state:#?}");
    let definition = parse(shipped_text("ship-group")).unwrap();
    let node = definition.node("guard").unwrap();
    // The guard's declared output, without the test-mode marker every refused node carries.
    let mut declared = result.clone();
    declared.as_object_mut().unwrap().remove("bongos_test_mode");
    let checked = schema::validate(&node.schema, &declared);
    assert!(checked.is_ok(), "{result}: {checked:?}");
    let publish = state
        .last_finish(&NodeKey::new("publish", 1))
        .expect("publish was reached");
    assert!(publish.result.is_some(), "{state:#?}");
}
