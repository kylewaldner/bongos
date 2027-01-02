//! Tests of the gate toasts: one per gate, failure or sandbox ask, none for a test run, and the
//! engine handing its events to them through the installed hooks. A child of the view tests, so
//! it shares the engine's test world, definitions and scripted runner.

use bongos_workflow::test_world::gates::{at_the_gate, world};
use bongos_workflow_model::RunState;

use super::*;
use crate::gates::{Announced, Delivered, run_notices};
use bongos_workflow::present::gates;

#[test]
fn one_toast_per_gate_or_failure_not_per_update() {
    let world = world();
    let mut lifecycle = world.lifecycle();
    let run = at_the_gate(&world, &mut lifecycle);
    let state = lifecycle.state(&run).unwrap();
    let mut announced = Announced::default();
    let first = announced.notices(&run, &state);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].message, "Workflow needs you at a: Go ahead?");
    // The same gate seen again by later updates shows nothing.
    assert!(announced.notices(&run, &state).is_empty());
    finish_all(&mut lifecycle);
    assert!(
        announced
            .notices(&run, &lifecycle.state(&run).unwrap())
            .is_empty()
    );
    // Approving closes it; a failure then earns exactly one.
    let key = lifecycle.open_gates(&run)[0].clone();
    lifecycle.approve(&run, &key, None).unwrap();
    let approved = lifecycle.state(&run).unwrap();
    assert!(announced.notices(&run, &approved).is_empty());

    let mut failing = world.lifecycle();
    failing.runtime_mut().runner_mut().fail("work", 1);
    let failed = world.start(&mut failing, with_workflow("single")).unwrap();
    settle(&mut failing);
    finish_all(&mut failing);
    let state = failing.state(&failed).unwrap();
    let notices = announced.notices(&failed, &state);
    assert_eq!(notices.len(), 1);
    assert!(notices[0].message.starts_with("Workflow run failed: "));
    assert!(announced.notices(&failed, &state).is_empty());
}

#[gpui::test]
fn the_engine_tells_the_sources_and_toasts_once(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        WorkflowsSettings::register(cx);
    });
    let world = world();
    let worktrees = DirWorktrees {
        root: world.root.join("runs"),
        error: world.worktree_error.clone(),
    };
    let lifecycle = Lifecycle::new(
        Box::new(FakeRunner::new()) as EngineRunner,
        Box::new(worktrees),
        world.settings(),
    );
    let engine = WorkflowEngine::with_lifecycle(world.dirs.clone(), lifecycle);
    cx.update(|cx| {
        crate::install_hooks(cx);
        bongos_workflow::sources::register(&engine, cx);
        bongos_workflow::present::gates::register(&engine, cx);
    });
    let run = cx
        .update(|cx| engine.start_in(with_workflow("gatedone"), &world.tree, cx))
        .unwrap();
    for _ in 0..3 {
        engine.test_lifecycle().tick();
        cx.update(|cx| engine.publish(cx));
    }
    let collected = cx.update(|cx| bongos_work::NeedsYouRegistry::collect(cx));
    assert_eq!(
        collected.get(LEAF).map(Vec::as_slice),
        Some(["gate: Go ahead?".to_string()].as_slice())
    );
    assert_eq!(engine.open_gates(&run).len(), 1);
    let delivered = cx.update(|cx| cx.default_global::<Delivered>().0.clone());
    assert_eq!(delivered.len(), 1, "{delivered:?}");
}

#[test]
fn a_held_sandbox_ask_needs_you_and_toasts_once() {
    use bongos_workflow_model::record::ConsentPending;
    let asking = RunState {
        consent_pending: Some(ConsentPending {
            reason: "bwrap not found".to_string(),
            keys: vec![NodeKey::new("lint", 1)],
        }),
        ..RunState::default()
    };
    assert_eq!(
        gates::reasons(&asking),
        ["sandbox: lint needs your answer".to_string()]
    );
    let mut announced = Announced::default();
    let first = announced.notices("run-1", &asking);
    assert_eq!(first.len(), 1, "{first:?}");
    assert!(first[0].message.contains("sandbox: lint needs your answer"));
    assert!(announced.notices("run-1", &asking).is_empty(), "once");
    // Answered, then asking again earns a new toast.
    assert!(announced.notices("run-1", &RunState::default()).is_empty());
    assert!(gates::reasons(&RunState::default()).is_empty());
    assert_eq!(announced.notices("run-1", &asking).len(), 1);
}

const TEST_RULE: &str = r#"
[[rules]]
id = "test-no-git-push"
match = { command = ["git"], args_regex = "(^| )push( |$)" }
action = "refuse"
message = "a test run pushes nothing"
"#;

#[gpui::test]
fn a_test_run_earns_no_toast(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        WorkflowsSettings::register(cx);
    });
    let world = World::new();
    let worktrees = DirWorktrees {
        root: world.root.join("runs"),
        error: world.worktree_error.clone(),
    };
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    let lifecycle = Lifecycle::new(
        Box::new(runner) as EngineRunner,
        Box::new(worktrees),
        world.settings(),
    );
    let engine = WorkflowEngine::with_lifecycle(world.dirs.clone(), lifecycle);
    engine.test_lifecycle().runtime_mut().set_test_mode_rules(
        bongos_workflow::tool_policy::TestModeRules::parse(TEST_RULE).unwrap(),
    );
    let snapshot = world.root.join("snapshot");
    fs::create_dir_all(&snapshot).unwrap();
    let gated = |test_mode| StartRequest {
        workflow: Some("reviewed".to_string()),
        test_mode,
        tree: bongos_workflow::RunTree::Snapshot {
            path: snapshot.clone(),
        },
        ..StartRequest::project(GROUP)
    };
    let (test, person) = {
        let mut lifecycle = engine.test_lifecycle();
        let test = world.start_with(&mut lifecycle, gated(true), None).unwrap();
        let person = world
            .start_with(&mut lifecycle, gated(false), None)
            .unwrap();
        settle(&mut lifecycle);
        (test, person)
    };

    let mut announced = Announced::default();
    let (is_test, test_notices, person_notices) = engine.read(|runs: &RunsView<'_>| {
        (
            runs.is_test_run(&test),
            run_notices(runs, &mut announced, &test),
            run_notices(runs, &mut announced, &person),
        )
    });
    assert!(is_test);
    assert_eq!(test_notices, Vec::new());
    assert_eq!(person_notices.len(), 1);
}
