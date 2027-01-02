//! Tests of the engine's wiring: its tick loop (one per engine, idle with no runs), the runs on
//! disk loaded once at the first work tree, the quit hook, turning workflows off, and the runner
//! snapshot that keeps its last values when a refresh fails. A child of the lifecycle tests, so
//! it shares their world, scripted runner and in-memory task writes. Time moves only through the
//! test executor's clock.

use std::sync::atomic::{AtomicBool, Ordering};

use bongos_chat::model::Agent;
use bongos_chat::{AgentCommand, Health, HealthState};
use bongos_work::WriteError;
use bongos_work_model::commands::{Change, Context};
use bongos_workflow_model::{Failure, FailureReason};
use gpui::{BorrowAppContext as _, TestAppContext};

use super::task_link_tests::{Linked, MemoryWrites, auto_runner, linked};
use super::*;
use crate::dispatch::RunnerSnapshot;
use crate::engine::{AppReading, HealthReading, ProjectLookup, SnapshotBuilder, TICK_INTERVAL};
use crate::process;
use crate::task_link::{MERGE_GATE, TaskWrites, WriteCommand, gate_key};

/// `linked` made the app's engine: global, with its hooks and its loop, which has begun waiting.
fn attached(world: &World, runner: FakeRunner, cx: &mut TestAppContext) -> Linked {
    let linked = linked(world, runner, cx);
    cx.update(|cx| linked.engine.attach(cx));
    cx.run_until_parked();
    linked
}

/// Moves the test clock on by `passes` tick intervals, one pass of the loop each.
fn advance(cx: &mut TestAppContext, passes: usize) {
    for _ in 0..passes {
        cx.executor().advance_clock(TICK_INTERVAL);
        cx.run_until_parked();
    }
}

fn set_enabled(cx: &mut TestAppContext, enabled: bool) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.workflows.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
}

/// A runner whose tries are real `sleep 60` processes, each in its own group.
fn sleeping_runner() -> FakeRunner {
    let mut runner = FakeRunner::new();
    runner.command = Some(vec!["sleep".to_string(), "60".to_string()]);
    runner
}

/// The process group of the one try in flight.
fn running_group(linked: &Linked) -> u32 {
    linked
        .runner
        .lock()
        .unwrap()
        .processes()
        .next()
        .expect("a try runs")
        .record()
        .pid
}

fn logged_events(world: &World, run: &str) -> Vec<Event> {
    let bytes = fs::read(events_of(world, run)).unwrap();
    bongos_workflow_model::record::parse_log(&bytes)
        .unwrap()
        .events
}

#[gpui::test]
fn the_loop_carries_a_one_node_run_to_its_end_and_checks_its_todo(cx: &mut TestAppContext) {
    let world = World::new();
    let linked = attached(&world, auto_runner(), cx);
    let run = linked.start(StartRequest::new(LEAF), cx);
    // The start ticked once: the node began without waiting for the loop.
    assert_eq!(linked.runner.lock().unwrap().started.len(), 1);
    assert_eq!(linked.status(&run), RunStatus::Running);

    // Only the loop ticks now: it sees the node finish and offers the final merge.
    advance(cx, 2);
    assert_eq!(linked.status(&run), RunStatus::WaitingOnYou);
    assert_eq!(
        linked.open_gates(&run),
        [(
            MERGE_GATE.to_string(),
            crate::task_link::MERGE_QUESTION.to_string()
        )]
    );

    cx.update(|cx| linked.engine.approve(&run, &gate_key(MERGE_GATE), None, cx))
        .unwrap();
    advance(cx, 2);
    assert_eq!(linked.status(&run), RunStatus::Succeeded);
    assert_eq!(
        linked.writes.todo_states()[1],
        ("implement".to_string(), TodoState::Done)
    );
}

#[gpui::test]
fn a_cancel_with_an_end_notes_its_reason_and_one_without_notes_none(cx: &mut TestAppContext) {
    let world = World::new();
    let linked = attached(&world, sleeping_runner(), cx);
    let limited = linked.start(with_workflow("single"), cx);
    let payload = |run: &str, end: Option<&str>| crate::WorkflowPayload {
        run: Some(run.to_string()),
        end: end.map(str::to_string),
        ..Default::default()
    };

    let answer = cx.update(|cx| {
        crate::remote::execute(
            crate::remote::WorkflowVerb::Cancel,
            payload(&limited, Some("job-time-limit")),
            false,
            cx,
        )
    });
    assert_eq!(answer, Ok("Workflow run cancelled".to_string()));
    advance(cx, 2);
    assert_eq!(linked.status(&limited), RunStatus::Cancelled);
    assert_eq!(
        linked.engine.cancel_reason(&limited),
        Some(FailureReason::JobTimeLimit)
    );

    // A person's cancel is today's cancel: no reason is noted.
    let plain = linked.start(with_workflow("single"), cx);
    let answer = cx.update(|cx| {
        crate::remote::execute(
            crate::remote::WorkflowVerb::Cancel,
            payload(&plain, None),
            false,
            cx,
        )
    });
    assert_eq!(answer, Ok("Workflow run cancelled".to_string()));
    advance(cx, 2);
    assert_eq!(linked.status(&plain), RunStatus::Cancelled);
    assert_eq!(linked.engine.cancel_reason(&plain), None);
}

#[gpui::test]
fn quit_stops_the_running_process_before_the_app_goes(cx: &mut TestAppContext) {
    let world = World::new();
    let linked = attached(&world, sleeping_runner(), cx);
    let run = linked.start(with_workflow("single"), cx);
    let group = running_group(&linked);
    assert!(process::group_alive(group));

    cx.quit();

    assert!(!process::group_alive(group), "the try outlived the quit");
    let events = logged_events(&world, &run);
    assert!(
        matches!(
            events.last(),
            Some(Event::Interrupted { keys }) if keys == &[NodeKey::new("work", 1)]
        ),
        "{events:?}"
    );
}

#[gpui::test]
fn turning_workflows_off_interrupts_live_runs_and_ends_the_loop(cx: &mut TestAppContext) {
    let world = World::new();
    let linked = attached(&world, sleeping_runner(), cx);
    let run = linked.start(with_workflow("single"), cx);
    let group = running_group(&linked);
    assert!(process::group_alive(group));

    set_enabled(cx, false);
    cx.run_until_parked();

    assert!(!process::group_alive(group), "the try outlived turning off");
    let state = linked.engine.lifecycle().state(&run).unwrap();
    assert_eq!(
        state.interrupted.keys().collect::<Vec<_>>(),
        [&NodeKey::new("work", 1)]
    );
    assert!(cx.update(|cx| WorkflowEngine::ensure(cx)).is_none());
    // No loop runs while workflows are off.
    let passes = linked.engine.ticker().passes.load(Ordering::SeqCst);
    advance(cx, 4);
    assert_eq!(
        linked.engine.ticker().passes.load(Ordering::SeqCst),
        passes,
        "the loop ended"
    );

    // Unlike a quit, workflows on again run the loop again and the run can resume.
    set_enabled(cx, true);
    advance(cx, 2);
    assert_eq!(
        linked.engine.ticker().passes.load(Ordering::SeqCst),
        passes + 2
    );
    cx.update(|cx| linked.engine.resume(&run, cx)).unwrap();
    assert_eq!(linked.runner.lock().unwrap().started.len(), 2);
    cx.update(|cx| linked.engine.cancel(&run, cx)).unwrap();
}

#[gpui::test]
fn with_no_runs_the_one_loop_of_an_engine_does_no_io(cx: &mut TestAppContext) {
    let world = World::new();
    let linked = attached(&world, FakeRunner::new(), cx);
    // Asking for the loop again starts no second one.
    cx.update(|cx| {
        linked.engine.run_loop(cx);
        linked.engine.run_loop(cx);
    });
    cx.run_until_parked();

    advance(cx, 4);

    let ticker = linked.engine.ticker();
    assert_eq!(
        ticker.passes.load(Ordering::SeqCst),
        4,
        "one pass per interval"
    );
    assert_eq!(ticker.ticks.load(Ordering::SeqCst), 0, "nothing ticked");
    assert_eq!(
        linked.engine.runner_inputs().snapshot(),
        RunnerSnapshot::default(),
        "nothing was read for the runner"
    );
    assert!(linked.runner.lock().unwrap().started.is_empty());
    assert!(!world.root.join("work").exists(), "the load wrote nothing");
    assert!(!world.root.join("runs").exists());
}

#[test]
fn a_failed_health_or_mcp_refresh_keeps_the_last_snapshot() {
    // A `PATH` with nothing on it, so the checks find no program and run none.
    let env: BTreeMap<String, String> = [("PATH".to_string(), "/nonexistent".to_string())].into();
    let previous = RunnerSnapshot {
        claude: Some(Err(Failure::new(
            FailureReason::AgentNotInstalledOrLoggedOut,
            None,
            "the last check",
        ))),
        mcp_installed: [(AgentKind::Claude, BTreeSet::from(["github".to_string()]))].into(),
        base_env: env.clone(),
        ..RunnerSnapshot::default()
    };
    let reading = |state: Option<HealthState>, mcp: &[&str]| AppReading {
        settings: WorkflowsSettings::default(),
        health: state.map(|state| HealthReading {
            command: AgentCommand {
                command: "claude".to_string(),
                extra_args: Vec::new(),
            },
            health: Health {
                agent: Agent::Claude,
                state,
                fix: String::new(),
                chat_caps: None,
                caps: None,
            },
            env: [
                ("PATH".to_string(), "/nonexistent".to_string()),
                ("HOME".to_string(), "/home/test".to_string()),
            ]
            .into(),
        }),
        mcp: if mcp.is_empty() {
            BTreeMap::new()
        } else {
            [(
                AgentKind::Claude,
                mcp.iter().map(|server| server.to_string()).collect(),
            )]
            .into()
        },
    };
    let mut builder = SnapshotBuilder::default();

    // No health to read and no fresh MCP discovery: nothing is cleared.
    let next = builder.refresh(&previous, reading(None, &[]));
    assert_eq!(next.claude, previous.claude);
    assert_eq!(next.base_env, env);
    assert_eq!(next.mcp_installed, previous.mcp_installed);

    // A health check that did not answer keeps the last check and environment too.
    let next = builder.refresh(&next, reading(Some(HealthState::Unchecked), &[]));
    assert_eq!(next.claude, previous.claude);
    assert_eq!(next.base_env, env);

    // A real answer and a fresh discovery replace them.
    let next = builder.refresh(&next, reading(Some(HealthState::NotFound), &["linear"]));
    assert_ne!(next.claude, previous.claude);
    assert!(matches!(next.claude, Some(Err(_))));
    assert_eq!(
        next.base_env.get("HOME").map(String::as_str),
        Some("/home/test")
    );
    assert_eq!(
        next.mcp_installed[&AgentKind::Claude],
        BTreeSet::from(["linear".to_string()])
    );
}

/// Task writes whose tree is not loaded until `ready` is set.
struct LateTree {
    inner: Arc<MemoryWrites>,
    ready: AtomicBool,
}

impl TaskWrites for LateTree {
    fn tree(&self, cx: &gpui::App) -> Option<Arc<WorkTree>> {
        if self.ready.load(Ordering::SeqCst) {
            self.inner.tree(cx)
        } else {
            None
        }
    }

    fn write(
        &self,
        ctx: Context,
        command: WriteCommand,
        cx: &mut gpui::App,
    ) -> gpui::Task<Result<Change, WriteError>> {
        self.inner.write(ctx, command, cx)
    }

    fn merge_is_ship(&self, task: &Task, cx: &gpui::App) -> bool {
        self.inner.merge_is_ship(task, cx)
    }
}

#[gpui::test]
fn the_runs_on_disk_load_once_at_the_first_work_tree(cx: &mut TestAppContext) {
    let world = World::new();
    let run = seed(&world, "single", mid_node);
    let linked = linked(&world, FakeRunner::new(), cx);
    let late = Arc::new(LateTree {
        inner: linked.writes.clone(),
        ready: AtomicBool::new(false),
    });
    let engine = linked.engine.with_task_writes(late.clone());
    cx.update(|cx| engine.attach(cx));
    cx.run_until_parked();

    advance(cx, 2);
    assert!(engine.lifecycle().all_runs().is_empty(), "no tree yet");

    late.ready.store(true, Ordering::SeqCst);
    advance(cx, 1);
    assert_eq!(engine.lifecycle().all_runs(), vec![run.clone()]);
    assert_eq!(engine.lifecycle().state(&run).unwrap().interrupted.len(), 1);

    advance(cx, 3);
    assert_eq!(engine.lifecycle().all_runs(), vec![run.clone()]);
    // It was loaded already: another load is refused as a duplicate.
    match engine.lifecycle().load_runs(&world.tree) {
        Err(crate::runtime::RuntimeError::Duplicate(id)) => assert_eq!(id, run),
        other => panic!("expected Duplicate, got {other:?}"),
    }
}

const FAILING_CHECKS: &str = r#"
schema = 1
name = "failing-checks"
start = "check"

[nodes.check]
kind = "program"
use = "checks"
routes = [
  { when = { verdict = "pass" }, to = "done" },
  { when = { verdict = "fail" }, to = "broken" },
]

[ends.done]
kind = "success"

[ends.broken]
kind = "failure"
reason = "checks failed"
"#;

#[gpui::test]
fn a_failed_checks_run_lists_its_failing_tests(cx: &mut TestAppContext) {
    let world = World::new();
    write_definition(world.profile(), "failing-checks", FAILING_CHECKS);
    let run = seed(&world, "failing-checks", |lifecycle, _| {
        lifecycle.runtime_mut().runner_mut().script(
            "check",
            serde_json::json!({
                "verdict": "fail",
                "failing": ["test"],
                "scope": "changed files",
                "evidence": [],
                "summary": "one slice failed",
                "failing_tests": ["check: test (slice)", "check: test (other)"],
                "failing_tests_more": 3,
            }),
        );
        settle(lifecycle);
        finish_all(lifecycle);
    });
    let linked = linked(&world, FakeRunner::new(), cx);
    linked.engine.lifecycle().load_runs(&world.tree).unwrap();

    assert_eq!(
        linked.engine.failing_tests(&run),
        ["check: test (slice)", "check: test (other)", "and 3 more"]
    );
    assert!(linked.engine.failing_tests("no-such-run").is_empty());
}

/// A project repository value over `folder`; nothing is read from it.
pub(super) fn project_repo(folder: &std::path::Path) -> bongos_project_repo::ProjectRepo {
    let location = bongos_project_repo::Location {
        id: "project-1".to_string(),
        folder: folder.to_path_buf(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        state: folder.join("state"),
        files: folder.join("files"),
        remote: None,
        converted_from: None,
    };
    let git = bongos_project_repo::Git::locate().expect("git is installed");
    bongos_project_repo::ProjectRepo::new(location, git)
}

#[gpui::test]
fn a_reloaded_run_of_a_refusing_project_refuses_unsandboxed_starts(cx: &mut TestAppContext) {
    let world = World::new();
    let run = seed(&world, "single", mid_node);
    let linked = linked(&world, FakeRunner::new(), cx);
    let repo = project_repo(&world.root.join("project"));
    let engine = linked.engine.with_project_lookup(ProjectLookup {
        repo_of: Arc::new(move |_, _| Some(repo.clone())),
        switch_of: Arc::new(|_| Some(toml::Value::from("refuse"))),
    });
    cx.update(|cx| engine.attach(cx));
    cx.run_until_parked();

    advance(cx, 1);
    assert_eq!(engine.lifecycle().all_runs(), vec![run.clone()]);
    let snapshot = RunnerSnapshot {
        programs: crate::runner_program::ProgramSettings {
            unsandboxed: bongos_workflow_model::unsandboxed::Mode::Allow,
            ..crate::runner_program::ProgramSettings::default()
        },
        ..engine.runner_inputs().snapshot()
    };
    // The user allows unsandboxed starts; the project of the reloaded run refuses them.
    assert_eq!(
        snapshot.unsandboxed_mode(&run),
        bongos_workflow_model::unsandboxed::Mode::Refuse
    );
}

/// The placed path (the run found its project, which has no switch) stays Allow, so the
/// Refuse above comes from the switch and not from the unplaced fail-closed path.
#[gpui::test]
fn a_reloaded_run_of_a_project_without_the_switch_keeps_the_allow_mode(cx: &mut TestAppContext) {
    let world = World::new();
    let run = seed(&world, "single", mid_node);
    let linked = linked(&world, FakeRunner::new(), cx);
    let repo = project_repo(&world.root.join("project"));
    let engine = linked.engine.with_project_lookup(ProjectLookup {
        repo_of: Arc::new(move |_, _| Some(repo.clone())),
        switch_of: Arc::new(|_| None),
    });
    cx.update(|cx| engine.attach(cx));
    cx.run_until_parked();

    advance(cx, 1);
    assert_eq!(engine.lifecycle().all_runs(), vec![run.clone()]);
    let snapshot = RunnerSnapshot {
        programs: crate::runner_program::ProgramSettings {
            unsandboxed: bongos_workflow_model::unsandboxed::Mode::Allow,
            ..crate::runner_program::ProgramSettings::default()
        },
        ..engine.runner_inputs().snapshot()
    };
    assert_eq!(
        snapshot.unsandboxed_mode(&run),
        bongos_workflow_model::unsandboxed::Mode::Allow
    );
}

fn recorded_unattended(linked: &Linked, run: &str) -> Option<UnattendedChoice> {
    linked
        .engine
        .lifecycle()
        .shown(run)
        .unwrap()
        .record()
        .unattended
}

#[gpui::test]
fn a_hand_start_with_no_choice_records_the_unattended_project_default(cx: &mut TestAppContext) {
    let world = World::new();
    let linked = attached(&world, auto_runner(), cx);
    cx.update(|cx| crate::ProjectUnattended::set(|_, _| true, cx));
    let run = linked.start(StartRequest::new(LEAF), cx);
    assert_eq!(
        recorded_unattended(&linked, &run),
        Some(UnattendedChoice {
            value: true,
            source: UnattendedSource::Project,
        })
    );
}

#[gpui::test]
fn a_hand_start_records_the_unattended_project_default_whatever_it_is(cx: &mut TestAppContext) {
    let world = World::new();
    let linked = attached(&world, auto_runner(), cx);
    cx.update(|cx| crate::ProjectUnattended::set(|_, _| false, cx));
    let run = linked.start(StartRequest::new(LEAF), cx);
    assert_eq!(
        recorded_unattended(&linked, &run),
        Some(UnattendedChoice {
            value: false,
            source: UnattendedSource::Project,
        })
    );
}

#[gpui::test]
fn a_hand_start_with_the_unattended_toggle_off_records_the_start_choice(cx: &mut TestAppContext) {
    let world = World::new();
    let linked = attached(&world, auto_runner(), cx);
    cx.update(|cx| {
        crate::ProjectUnattended::set(|_, _| true, cx);
        let mut toggled = std::collections::BTreeMap::new();
        toggled.insert("flip".to_string(), false);
        crate::present::summary::SummaryChoices::register(
            "flip",
            |_, _| None,
            |request, value| {
                request.unattended = Some(UnattendedChoice {
                    value,
                    source: UnattendedSource::Start,
                })
            },
            cx,
        );
        let mut request = StartRequest::new(LEAF);
        crate::present::summary::SummaryChoices::apply(&toggled, &mut request, cx);
        assert_eq!(request.unattended.map(|choice| choice.value), Some(false));
    });
    let mut request = StartRequest::new(LEAF);
    request.unattended = Some(UnattendedChoice {
        value: false,
        source: UnattendedSource::Start,
    });
    let run = linked.start(request, cx);
    assert_eq!(
        recorded_unattended(&linked, &run),
        Some(UnattendedChoice {
            value: false,
            source: UnattendedSource::Start,
        })
    );
}

#[gpui::test]
async fn push_queue_item_on_a_run_that_is_not_loaded_is_refused(cx: &mut TestAppContext) {
    let engine = WorkflowEngine::new(Default::default());
    let node = NodeKey::new("work", 1);
    let refusal = cx
        .update(|cx| {
            engine.push_queue_item(
                "run-missing",
                &node,
                crate::project_writes::QueuePushArgs {
                    queue: "work".to_string(),
                    ..Default::default()
                },
                cx,
            )
        })
        .await
        .unwrap_err();
    assert_eq!(refusal.reason, FailureReason::QueuePushRefused);
    assert_eq!(refusal.node, Some(node));
    assert!(refusal.detail.contains("run-missing is not a loaded run"));
}

#[gpui::test]
fn a_new_engine_state_has_empty_maps(cx: &mut TestAppContext) {
    let world = crate::test_world::run_view::world();
    let engine = crate::test_world::run_view::engine_of(&world, cx);
    let state = engine.state();
    assert!(state.work_ahead.is_empty());
    assert!(state.start_refusals.is_empty());
    assert!(state.unplaced.is_empty());
    assert!(state.misread.is_empty());
    assert!(state.pinned.is_empty());
    assert!(state.settlements.is_empty());
    assert!(state.cancel_reasons.is_empty());
}

#[gpui::test]
fn a_poisoned_engine_state_lock_still_serves_reads(cx: &mut TestAppContext) {
    let world = crate::test_world::run_view::world();
    let engine = crate::test_world::run_view::engine_of(&world, cx);
    engine.refuse_starts("project-a", Some("Held for a test.".to_string()));
    let attempt = crate::engine::AttemptId::new("run-a", 2);
    let landing = crate::engine::EndSettlement {
        phase: crate::engine::SettlePhase::Landing { cancel: false },
        resettle: false,
    };
    engine.state().settlements.insert(attempt.clone(), landing);
    let clone = engine.clone();
    let poisoned = std::thread::spawn(move || {
        let _guard = clone.state();
        panic!("poisoning the engine state");
    })
    .join();
    assert!(
        poisoned.is_err(),
        "the thread panicked holding the state's guard"
    );
    // Reads and writes go on through the recovered lock the clone poisoned.
    assert_eq!(
        engine.state().start_refusals.get("project-a").cloned(),
        Some("Held for a test.".to_string())
    );
    assert_eq!(
        engine.state().settlements.get(&attempt).copied(),
        Some(landing)
    );
    engine.refuse_starts("project-a", None);
    assert!(engine.state().start_refusals.is_empty());
    assert_eq!(engine.cancel_reason("run-a"), None);
}
