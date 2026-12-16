//! Tests of a refused start that waits on the environment: with the policy choosing `Wait` the run
//! exists and waits as a whole with no tree, pool, session or run slot, and goes on at its trees
//! on a clear without asking the preflight again; a reload keeps the wait; with no policy, or the
//! policy choosing `End`, the run ends as before. A child of the lifecycle tests, so it shares
//! their world and scripted runner. The preflight answers at once; nothing sleeps.

use std::sync::Mutex;

use bongos_workflow_model::record::{EndState, Event, StartedBy};
use bongos_workflow_model::{
    ClearedBy, DeferredStart, Failure, FailureClass, FailureReason, RunToml, WaitAction,
};
use gpui::{App, BorrowAppContext as _, Task as GpuiTask, TestAppContext};

use super::task_link_tests::{Linked, auto_runner, linked};
use super::*;
use crate::admission::{Admission, NodeAdmission};
use crate::process::ProcessRecord;
use crate::start_preflight::{ProjectId, StartPreflight, StartPreflights};
use crate::start_refusal::{OnRefusal, StartRefusalPolicy};
use crate::{StartOutcome, WorkflowsSettings};

const PROBLEMS: &str = "drive 'fast' is not mounted\ntool cargo is missing";
const FIRST: &str = "drive 'fast' is not mounted";

/// A preflight that refuses with [`PROBLEMS`] and counts how often it was asked.
#[derive(Clone, Default)]
struct Refusing {
    asked: Arc<Mutex<usize>>,
}

impl Refusing {
    fn asked(&self) -> usize {
        *self.asked.lock().unwrap()
    }
}

impl StartPreflight for Refusing {
    fn check(
        &self,
        _project: &ProjectId,
        _run: &RunToml,
        _cx: &mut App,
    ) -> GpuiTask<Result<(), String>> {
        *self.asked.lock().unwrap() += 1;
        GpuiTask::ready(Err(PROBLEMS.to_string()))
    }
}

/// The policy 53 sets, with this crate's reading of `unattended_runs.enabled`.
fn wait_while_on(_run: &RunToml, _failure: &Failure, cx: &App) -> OnRefusal {
    if WorkflowsSettings::get_global(cx).env_waits {
        OnRefusal::Wait
    } else {
        OnRefusal::End
    }
}

fn set_unattended(on: bool, cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.unattended_runs.get_or_insert_default().enabled = Some(on);
            });
        });
    });
}

/// An engine over `world` whose start preflight refuses, with unattended runs `on` and the
/// policy set when `policy`.
fn refusing_engine(
    world: &World,
    on: bool,
    policy: bool,
    cx: &mut TestAppContext,
) -> (Linked, Refusing) {
    let linked = linked(world, auto_runner(), cx);
    set_unattended(on, cx);
    let mut settings = world.settings();
    settings.env_waits = on;
    linked.engine.lifecycle().set_settings(settings);
    let check = Refusing::default();
    cx.update(|cx| {
        StartPreflights::register(Arc::new(check.clone()), cx);
        if policy {
            StartRefusalPolicy::set(wait_while_on, cx);
        }
    });
    (linked, check)
}

fn runs_made(world: &World) -> usize {
    fs::read_dir(world.root.join("runs")).map_or(0, |entries| entries.count())
}

fn logged(world: &World, run: &str) -> Vec<Event> {
    let bytes = fs::read(events_of(world, run)).unwrap();
    bongos_workflow_model::record::parse_log(&bytes)
        .unwrap()
        .events
}

fn waiting_line(run: &str) -> String {
    format!("run {run} is waiting on the environment: {FIRST}")
}

#[gpui::test]
fn with_the_setting_on_a_refused_start_waits_with_nothing_made_and_goes_on_at_a_clear(
    cx: &mut TestAppContext,
) {
    let world = World::new();
    let (linked, check) = refusing_engine(&world, true, true, cx);
    let run = linked.start(StartRequest::new(LEAF), cx);
    linked.drive(cx);

    // The run exists and waits as a whole on the refusal's problems.
    assert_eq!(check.asked(), 1);
    let status = linked.status(&run);
    assert!(status.is_active(), "{status:?}");
    let state = linked.engine.lifecycle().state(&run).unwrap();
    assert!(state.ended.is_none() && !state.cancelled);
    let wait = state.env_waits.get(&None).expect("a wait of the whole run");
    assert_eq!(wait.reason, FailureReason::ProfileVerifyFailed);
    assert_eq!(wait.class, FailureClass::Environment);
    assert_eq!(wait.action, WaitAction::Ask);
    assert_eq!(wait.waits_for, PROBLEMS);
    // No tree, worktree, session or run slot.
    assert_eq!(runs_made(&world), 0);
    {
        let lifecycle = linked.engine.lifecycle();
        assert!(
            lifecycle
                .worktree(&run)
                .unwrap()
                .path
                .as_os_str()
                .is_empty()
        );
        assert!(!lifecycle.runtime().is_queued(&run));
        assert!(!lifecycle.runtime().has_begun(&run));
        assert_eq!(lifecycle.runtime().sessions_in_flight(), 0);
        assert!(lifecycle.is_gated(&run));
    }
    assert!(linked.runner.lock().unwrap().started.is_empty());
    let events = logged(&world, &run);
    assert!(events.iter().any(|event| matches!(
        event,
        Event::StartDeferred {
            trees: DeferredStart::Task { .. }
        }
    )));
    assert!(
        events
            .iter()
            .all(|event| !matches!(event, Event::Ended { .. } | Event::Cancelled))
    );

    // Whoever asks how the start settled hears that it waits.
    let started = linked.engine.started(&run);
    assert_eq!(
        cx.foreground_executor().block_test(started),
        Ok(StartOutcome::Waiting(waiting_line(&run)))
    );

    // The clear makes its trees and starts it, with no second preflight.
    cx.update(|cx| linked.engine.clear_wait(&run, &None, ClearedBy::Person, cx))
        .unwrap();
    linked.drive(cx);
    assert_eq!(check.asked(), 1);
    assert_eq!(runs_made(&world), 1);
    assert!(
        linked
            .engine
            .lifecycle()
            .worktree(&run)
            .unwrap()
            .path
            .exists()
    );
    assert_eq!(linked.finished(&run), ["work"]);
    assert!(!linked.engine.lifecycle().is_gated(&run));
    // A second clear finds nothing.
    assert!(
        cx.update(|cx| { linked.engine.clear_wait(&run, &None, ClearedBy::Person, cx) })
            .is_err()
    );
}

#[gpui::test]
fn a_resume_of_a_start_that_waits_goes_on_at_its_trees(cx: &mut TestAppContext) {
    let world = World::new();
    let (linked, check) = refusing_engine(&world, true, true, cx);
    let run = linked.start(StartRequest::new(LEAF), cx);
    cx.update(|cx| linked.engine.resume(&run, cx)).unwrap();
    linked.drive(cx);
    assert_eq!(check.asked(), 1);
    assert_eq!(runs_made(&world), 1);
    assert_eq!(linked.finished(&run), ["work"]);
}

#[gpui::test]
fn a_cancelled_start_that_waits_makes_nothing(cx: &mut TestAppContext) {
    let world = World::new();
    let (linked, _check) = refusing_engine(&world, true, true, cx);
    let run = linked.start(StartRequest::new(LEAF), cx);
    cx.update(|cx| linked.engine.cancel(&run, cx)).unwrap();
    linked.drive(cx);
    assert_eq!(linked.status(&run), RunStatus::Cancelled);
    assert!(!linked.engine.lifecycle().is_gated(&run));
    assert_eq!(runs_made(&world), 0);
    assert!(linked.runner.lock().unwrap().started.is_empty());
}

#[gpui::test]
fn with_the_setting_off_or_no_policy_a_refused_start_ends_as_before(cx: &mut TestAppContext) {
    for (on, policy) in [(false, true), (true, false), (false, false)] {
        let world = World::new();
        let (linked, check) = refusing_engine(&world, on, policy, cx);
        let run = linked.start(StartRequest::new(LEAF), cx);
        assert_eq!(check.asked(), 1);
        assert_eq!(linked.status(&run), RunStatus::Cancelled, "{on} {policy}");
        let state = linked.engine.lifecycle().state(&run).unwrap();
        let (end, failure) = state.ended.clone().unwrap();
        let failure = failure.unwrap();
        assert_eq!(end, EndState::Failed);
        assert_eq!(failure.reason, FailureReason::ProfileVerifyFailed);
        assert_eq!(failure.class, FailureClass::Environment);
        assert!(state.env_waits.is_empty());
        assert!(
            logged(&world, &run)
                .iter()
                .all(|event| !matches!(event, Event::StartDeferred { .. }))
        );
        assert_eq!(runs_made(&world), 0);
        // The next settings test sets the policy afresh.
        cx.update(|cx| {
            cx.set_global(StartRefusalPolicy::default());
            cx.set_global(StartPreflights::default());
        });
    }
}

#[gpui::test]
fn runs_another_source_checks_never_reach_the_policy(cx: &mut TestAppContext) {
    for started_by in [StartedBy::Landing, StartedBy::Lane, StartedBy::Trigger] {
        let world = World::new();
        let (linked, check) = refusing_engine(&world, true, true, cx);
        let request = StartRequest {
            started_by,
            ..StartRequest::new(LEAF)
        };
        let run = linked.start(request, cx);
        assert_eq!(check.asked(), 0, "{started_by:?}");
        let state = linked.engine.lifecycle().state(&run).unwrap();
        assert!(state.env_waits.is_empty(), "{started_by:?}");
        assert_eq!(runs_made(&world), 1, "{started_by:?}");
        cx.update(|cx| cx.set_global(StartPreflights::default()));
    }
}

fn enable_workflows(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.workflows.get_or_insert_default().enabled = Some(true);
            });
        });
    });
}

// `bongos run` prints the host's `Workflow(Start)` reply and exits 0 on `Ok`: the reply of a
// start that waits is the waiting line, not a refusal.
#[gpui::test]
fn the_start_command_replies_that_a_refused_run_waits(cx: &mut TestAppContext) {
    let world = World::new();
    let (linked, _check) = refusing_engine(&world, true, true, cx);
    enable_workflows(cx);
    cx.update(|cx| linked.engine.attach(cx));
    let payload = crate::WorkflowPayload {
        task_id: Some(LEAF.to_string()),
        ..Default::default()
    };
    let reply =
        cx.update(|cx| crate::execute_awaited(crate::WorkflowVerb::Start, payload, true, cx));
    cx.run_until_parked();
    let message = cx.foreground_executor().block_test(reply).unwrap();
    let run = linked.engine.active_runs().pop().expect("the run exists");
    assert_eq!(message, waiting_line(&run));
}

#[gpui::test]
fn the_start_toast_says_how_the_start_settled(_cx: &mut TestAppContext) {
    use crate::views::picker::start_toast;
    assert_eq!(
        start_toast(Ok(StartOutcome::Started)),
        "Workflow run started"
    );
    assert_eq!(
        start_toast(Ok(StartOutcome::Waiting(waiting_line("r1")))),
        waiting_line("r1")
    );
    assert_eq!(start_toast(Err("refused".to_string())), "refused");
}

/// An admission that records every key it was asked to admit.
#[derive(Clone, Default)]
struct Recording {
    admitted: Arc<Mutex<Vec<String>>>,
}

impl NodeAdmission for Recording {
    fn admit(
        &mut self,
        run: &str,
        _definition: &bongos_workflow_model::Definition,
        key: &NodeKey,
    ) -> Admission {
        self.admitted
            .lock()
            .unwrap()
            .push(format!("{run} {}", key.node));
        Admission::Go
    }

    fn started(&mut self, _run: &str, _key: &NodeKey, _process: ProcessRecord) {}

    fn finished(&mut self, _run: &str, _key: &NodeKey) {}

    fn run_waiting(&mut self, _run: &str) {}

    fn run_ended(&mut self, _run: &str) {}
}

/// A lifecycle that holds starts for their preflight, with a recording admission.
fn gating_lifecycle(world: &World) -> (Lifecycle<FakeRunner>, Recording) {
    let mut lifecycle = world.lifecycle();
    lifecycle.set_gating(true);
    let admission = Recording::default();
    lifecycle
        .runtime_mut()
        .set_admission(Box::new(admission.clone()));
    (lifecycle, admission)
}

fn refusal() -> Failure {
    Failure::new(FailureReason::ProfileVerifyFailed, None, PROBLEMS)
}

#[test]
fn a_reload_keeps_the_wait_of_a_refused_start_and_a_clear_then_makes_its_trees() {
    let world = World::new();
    let run = {
        let (mut lifecycle, admission) = gating_lifecycle(&world);
        let run = world
            .start(&mut lifecycle, with_workflow("single"))
            .unwrap();
        assert!(lifecycle.wait_gate(&run, refusal()));
        finish_all(&mut lifecycle);
        assert!(admission.admitted.lock().unwrap().is_empty(), "no pool");
        assert!(lifecycle.runtime().runner().started.is_empty());
        run
    };

    // The app quits and comes back: the run waits again, held with nothing made.
    let (mut lifecycle, admission) = gating_lifecycle(&world);
    let report = lifecycle.load_runs(&world.tree).unwrap();
    assert_eq!(report.loaded, std::slice::from_ref(&run));
    assert!(lifecycle.is_gated(&run));
    assert_eq!(lifecycle.start_wait(&run).as_deref(), Some(PROBLEMS));
    finish_all(&mut lifecycle);
    assert!(lifecycle.status(&run).unwrap().is_active());
    assert!(lifecycle.state(&run).unwrap().ended.is_none());
    assert!(!lifecycle.runtime().is_queued(&run));
    assert!(admission.admitted.lock().unwrap().is_empty(), "no pool");
    assert!(lifecycle.runtime().runner().started.is_empty());
    assert_eq!(runs_made(&world), 0);

    lifecycle
        .clear_wait(&run, &None, ClearedBy::Probe, None)
        .unwrap();
    finish_all(&mut lifecycle);
    assert!(!lifecycle.is_gated(&run));
    assert!(lifecycle.worktree(&run).unwrap().path.exists());
    assert_eq!(started_nodes(&lifecycle), ["work"]);
    assert_eq!(
        admission.admitted.lock().unwrap().as_slice(),
        [format!("{run} work")]
    );
}

#[test]
fn a_crash_after_the_clear_and_before_the_trees_makes_them_at_the_reload() {
    let world = World::new();
    let run = {
        let (mut lifecycle, _) = gating_lifecycle(&world);
        let run = world
            .start(&mut lifecycle, with_workflow("single"))
            .unwrap();
        assert!(lifecycle.wait_gate(&run, refusal()));
        // Only the clear is written, as a crash right after it would leave the log.
        lifecycle
            .runtime_mut()
            .clear_wait(&run, &None, ClearedBy::Person, None)
            .unwrap();
        run
    };
    assert_eq!(runs_made(&world), 0);

    let (mut lifecycle, _) = gating_lifecycle(&world);
    lifecycle.load_runs(&world.tree).unwrap();
    finish_all(&mut lifecycle);
    assert!(lifecycle.worktree(&run).unwrap().path.exists());
    assert_eq!(started_nodes(&lifecycle), ["work"]);
}

#[test]
fn a_crash_before_the_wait_was_written_closes_the_run_out_at_the_reload() {
    let world = World::new();
    let run = {
        let (mut lifecycle, _) = gating_lifecycle(&world);
        // The app quit while the preflight ran: nothing but the run's start is in the log.
        world
            .start(&mut lifecycle, with_workflow("single"))
            .unwrap()
    };
    let (mut lifecycle, _) = gating_lifecycle(&world);
    lifecycle.load_runs(&world.tree).unwrap();
    assert!(!lifecycle.is_gated(&run));
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Cancelled));
    assert!(lifecycle.runtime().runner().started.is_empty());
}

#[test]
fn a_crash_between_the_deferral_and_its_wait_closes_the_run_out_at_the_reload() {
    let world = World::new();
    let run = {
        let (mut lifecycle, _) = gating_lifecycle(&world);
        let run = world
            .start(&mut lifecycle, with_workflow("single"))
            .unwrap();
        assert!(lifecycle.wait_gate(&run, refusal()));
        run
    };
    // Only `StartDeferred` is written, as a crash before the run's wait would leave the log.
    let log = events_of(&world, &run);
    let text = fs::read_to_string(&log).unwrap();
    let last = text.trim_end_matches('\n').rfind('\n').unwrap() + 1;
    assert!(text[last..].contains("EnvWaitStarted"), "{}", &text[last..]);
    fs::write(&log, &text[..last]).unwrap();
    assert!(matches!(
        logged(&world, &run).last(),
        Some(Event::StartDeferred { .. })
    ));

    let (mut lifecycle, admission) = gating_lifecycle(&world);
    lifecycle.load_runs(&world.tree).unwrap();
    finish_all(&mut lifecycle);
    assert!(!lifecycle.is_gated(&run));
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Cancelled));
    assert!(lifecycle.runtime().runner().started.is_empty());
    assert!(admission.admitted.lock().unwrap().is_empty(), "no pool");
    assert_eq!(runs_made(&world), 0);
}
