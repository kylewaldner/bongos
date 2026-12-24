//! Tests of the runtime side of a success end's verification: a verification process runs
//! through the runner under the pseudo key `verify/pre`, counts against `max_concurrent_runs`
//! while it runs, gets no command, is stopped by a drain (and starts again after it), and a
//! crash leaves it to the orphan kill at load. The end markers re-enter the settling list at a
//! load, and a log ending in a passed `Verified { Post }` is ended succeeded there. Runs use the
//! scripted runner; no process runs.

use std::path::Path;

use bongos_workflow_model::record::{EndState, Lifecycle};
use bongos_workflow_model::{
    EnvWait, Event, Failure, FailureReason, Limits, NodeKey, VerifyOutcome, VerifyPhase,
    WaitAction, parse,
};
use futures::channel::oneshot;
use tempfile::TempDir;

use crate::process::OrphanOutcome;
use crate::runtime::fake::FakeRunner;
use crate::runtime::{ProcessOutput, ProcessRequest, RunSpec, Runtime, Settlement};

const SINGLE: &str = r#"
schema = 1
name = "single"
start = "work"

[nodes.work]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

fn run_id(n: u32) -> String {
    format!("01890a5d-ac96-774b-bcce-b303{n:08x}")
}

fn spec(root: &Path, n: u32) -> RunSpec {
    RunSpec {
        id: run_id(n),
        definition: parse(SINGLE).unwrap(),
        attempt_dir: root.join(format!("runs/{}/attempts/1", run_id(n))),
        loop_bound: 5,
    }
}

/// A runtime that holds succeeded ends, with one run slot, whose tries finish at once and whose
/// verification processes finish only when released.
fn one_slot() -> Runtime<FakeRunner> {
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    runner.hold_processes = true;
    let limits = Limits {
        max_concurrent_runs: 1,
        ..Limits::default()
    };
    let mut runtime = Runtime::new(limits, runner);
    runtime.hold_success(true);
    runtime
}

fn request() -> ProcessRequest {
    ProcessRequest {
        program: "verify".to_string(),
        args: vec!["--claims".to_string()],
        ..ProcessRequest::default()
    }
}

/// Run 1 at its held success end, its checks begun (`Verifying { Pre }`).
fn at_end(runtime: &mut Runtime<FakeRunner>, root: &Path) {
    runtime.add(spec(root, 1)).unwrap();
    // The first tick starts `work`, the second takes its finish and holds the end.
    runtime.tick();
    runtime.tick();
    assert_eq!(runtime.take_settling(), [run_id(1)]);
    runtime
        .record_end_marker(
            &run_id(1),
            Event::Verifying {
                phase: VerifyPhase::Pre,
            },
        )
        .unwrap();
}

/// The answer the receiver got, if any yet.
fn answered(
    receiver: &mut oneshot::Receiver<Result<ProcessOutput, Failure>>,
) -> Option<Result<ProcessOutput, Failure>> {
    receiver.try_recv().ok().flatten()
}

#[test]
fn verify_process_counts_against_the_run_limit_and_gets_no_command() {
    let temp = TempDir::new().unwrap();
    let mut runtime = one_slot();
    at_end(&mut runtime, temp.path());
    let mut receiver = runtime.request_process(&run_id(1), request()).unwrap();
    assert!(
        runtime.request_process(&run_id(1), request()).is_err(),
        "one process at a time"
    );
    runtime.tick();
    assert_eq!(runtime.runner().processes_started.len(), 1);
    assert_eq!(runtime.runner().processes_started[0].1, request());
    assert_eq!(runtime.in_flight(&run_id(1)), [NodeKey::verify_pre()]);
    let state = runtime.state(&run_id(1)).unwrap();
    assert!(state.verify_running.is_some());
    assert!(state.running.is_empty());

    // The one slot is taken: a new run waits Queued while the process runs.
    runtime.add(spec(temp.path(), 2)).unwrap();
    runtime.tick();
    assert!(runtime.is_queued(&run_id(2)));
    assert_eq!(
        runtime.runner().started.len(),
        1,
        "only run 1's work started"
    );
    // The run executing for its process got no command: it was not offered for settling again.
    assert!(runtime.take_settling().is_empty());

    runtime
        .runner_mut()
        .release_node(&run_id(1), bongos_workflow_model::VERIFY_PRE_NODE);
    runtime.tick();
    let answer = answered(&mut receiver).expect("answered").unwrap();
    assert!(answer.succeeded());
    // The slot is back: run 2 starts.
    assert!(!runtime.is_queued(&run_id(2)));
    assert_eq!(runtime.runner().started.len(), 2);
    let state = runtime.state(&run_id(1)).unwrap();
    assert!(state.verify_running.is_none());
    assert_eq!(
        state.finished.len(),
        1,
        "the process is no finish of a node"
    );
    assert_eq!(state.lifecycle(), Lifecycle::Running);
}

#[test]
fn verify_process_is_stopped_by_a_drain_and_starts_again_after_it() {
    let temp = TempDir::new().unwrap();
    let mut runtime = one_slot();
    at_end(&mut runtime, temp.path());
    let mut receiver = runtime.request_process(&run_id(1), request()).unwrap();
    runtime.tick();
    assert_eq!(runtime.nodes_in_flight(), 1);

    let mut drained = runtime.drain();
    assert_eq!(
        runtime.runner().stopped,
        [(run_id(1), NodeKey::verify_pre())]
    );
    assert_eq!(runtime.nodes_in_flight(), 0);
    assert_eq!(drained.try_recv(), Ok(Some(())), "nothing runs any more");
    assert!(answered(&mut receiver).is_none(), "the check still waits");
    let events = runtime.events(&run_id(1)).unwrap();
    assert_eq!(
        events.last(),
        Some(&Event::Interrupted {
            keys: vec![NodeKey::verify_pre()]
        })
    );
    runtime.tick();
    assert_eq!(
        runtime.runner().processes_started.len(),
        1,
        "nothing starts while draining"
    );

    runtime.undrain();
    runtime.tick();
    assert_eq!(runtime.runner().processes_started.len(), 2);
    runtime.runner_mut().release(&run_id(1));
    runtime.tick();
    assert!(answered(&mut receiver).expect("answered").is_ok());
    assert_eq!(runtime.process_stops(&run_id(1)), 0);
}

#[test]
fn verify_process_stopped_by_a_quit_is_killed_as_an_orphan_and_closed_at_load() {
    let temp = TempDir::new().unwrap();
    let mut runtime = one_slot();
    at_end(&mut runtime, temp.path());
    let mut receiver = runtime.request_process(&run_id(1), request()).unwrap();
    runtime.tick();
    // A crash: the runtime is dropped with the process recorded running.
    drop(runtime);
    assert!(matches!(receiver.try_recv(), Err(oneshot::Canceled)));

    let mut reloaded = one_slot();
    let outcomes = reloaded.load(spec(temp.path(), 1)).unwrap();
    // The fake's record has no start time, so nothing is killed, but it is looked at.
    assert_eq!(outcomes, [(NodeKey::verify_pre(), OrphanOutcome::Unknown)]);
    let state = reloaded.state(&run_id(1)).unwrap();
    assert!(state.verify_running.is_none());
    assert!(state.interrupted.is_empty(), "nothing waits for a resume");
    assert_eq!(state.verifying, Some(VerifyPhase::Pre));
    // Its checks run again: the engine is offered the run, which is never queued.
    assert_eq!(reloaded.take_settling(), [run_id(1)]);
    assert!(!reloaded.is_queued(&run_id(1)));

    // A quit stops a process for good: the check's answer is no verdict.
    let mut receiver = reloaded.request_process(&run_id(1), request()).unwrap();
    reloaded.tick();
    reloaded.quit();
    assert_eq!(reloaded.process_stops(&run_id(1)), 1);
    assert!(matches!(receiver.try_recv(), Err(oneshot::Canceled)));
    assert!(reloaded.is_quitting());
}

#[test]
fn verify_markers_reenter_settling_at_load_and_a_passed_post_ends_succeeded() {
    let temp = TempDir::new().unwrap();
    let mut runtime = one_slot();
    at_end(&mut runtime, temp.path());
    for event in [
        Event::Verified {
            phase: VerifyPhase::Pre,
            outcome: VerifyOutcome::Passed,
        },
        Event::Advancing {
            todo_id: Some("todo-1".to_string()),
        },
        Event::Verifying {
            phase: VerifyPhase::Post,
        },
        Event::Verified {
            phase: VerifyPhase::Post,
            outcome: VerifyOutcome::Passed,
        },
    ] {
        runtime.record_end_marker(&run_id(1), event).unwrap();
    }
    assert!(
        runtime
            .record_end_marker(&run_id(1), Event::Paused)
            .is_err(),
        "only markers"
    );
    drop(runtime);

    let mut reloaded = one_slot();
    reloaded.load(spec(temp.path(), 1)).unwrap();
    assert_eq!(
        reloaded.state(&run_id(1)).unwrap().lifecycle(),
        Lifecycle::Ended(EndState::Succeeded)
    );
    assert!(reloaded.take_settling().is_empty(), "nothing runs again");
    let events = reloaded.events(&run_id(1)).unwrap();
    assert_eq!(
        events.last(),
        Some(&Event::Ended {
            state: EndState::Succeeded,
            failure: None,
            note: None
        })
    );
}

#[test]
fn verify_wait_of_the_whole_run_wins_at_load_and_its_clear_reenters_settling() {
    let temp = TempDir::new().unwrap();
    let mut runtime = one_slot();
    at_end(&mut runtime, temp.path());
    let failure = Failure::new(FailureReason::NetworkUnavailable, None, "github.com");
    let wait = EnvWait::for_failure(&failure, WaitAction::Wait, "2026-01-02T03:04:05Z");
    runtime
        .settle(&run_id(1), Settlement::EnvWait(wait))
        .unwrap();
    drop(runtime);

    let mut reloaded = one_slot();
    reloaded.load(spec(temp.path(), 1)).unwrap();
    let state = reloaded.state(&run_id(1)).unwrap();
    assert!(state.env_waits.contains_key(&None));
    assert_eq!(state.verifying, Some(VerifyPhase::Pre));
    assert!(reloaded.take_settling().is_empty(), "held in the wait");
    reloaded.tick();
    assert!(reloaded.take_settling().is_empty());

    reloaded
        .clear_wait(
            &run_id(1),
            &None,
            bongos_workflow_model::ClearedBy::Probe,
            None,
        )
        .unwrap();
    assert_eq!(
        reloaded.take_settling(),
        [run_id(1)],
        "its phase runs again"
    );
    assert!(!reloaded.is_queued(&run_id(1)));
}

/// A runtime like [`one_slot`] with `runs` run slots and one session slot.
fn one_session(runs: u32) -> Runtime<FakeRunner> {
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    runner.hold_processes = true;
    let limits = Limits {
        max_concurrent_runs: runs,
        max_concurrent_sessions: Some(1),
        ..Limits::default()
    };
    let mut runtime = Runtime::new(limits, runner);
    runtime.hold_success(true);
    runtime
}

#[test]
fn verify_process_takes_a_run_slot_but_no_session_slot() {
    let temp = TempDir::new().unwrap();
    let mut runtime = one_session(2);
    at_end(&mut runtime, temp.path());
    let _receiver = runtime.request_process(&run_id(1), request()).unwrap();
    runtime.tick();
    assert_eq!(runtime.in_flight(&run_id(1)), [NodeKey::verify_pre()]);

    // The one session slot is free while the process runs: run 2's agent starts.
    runtime.add(spec(temp.path(), 2)).unwrap();
    runtime.tick();
    assert!(!runtime.is_queued(&run_id(2)));
    assert_eq!(runtime.runner().started.len(), 2, "run 2's work started");
}

#[test]
fn verify_wait_at_pre_with_no_process_holds_no_run_slot_and_no_session_slot() {
    let temp = TempDir::new().unwrap();
    // One run slot and one session slot.
    let mut runtime = one_session(1);
    at_end(&mut runtime, temp.path());
    let failure = Failure::new(FailureReason::NetworkUnavailable, None, "github.com");
    let wait = EnvWait::for_failure(&failure, WaitAction::Wait, "2026-01-02T03:04:05Z");
    runtime
        .settle(&run_id(1), Settlement::EnvWait(wait))
        .unwrap();
    assert!(runtime.in_flight(&run_id(1)).is_empty());

    runtime.add(spec(temp.path(), 2)).unwrap();
    runtime.tick();
    assert!(
        !runtime.is_queued(&run_id(2)),
        "the waiting run holds no run slot"
    );
    assert_eq!(
        runtime.runner().started.len(),
        2,
        "and no session slot: run 2's agent started"
    );
    assert!(
        runtime
            .state(&run_id(1))
            .unwrap()
            .env_waits
            .contains_key(&None),
        "run 1 still waits"
    );
}

#[test]
fn verify_process_stopped_by_an_interrupt_offers_the_run_for_settling_again() {
    let temp = TempDir::new().unwrap();
    let mut runtime = one_slot();
    at_end(&mut runtime, temp.path());
    let mut receiver = runtime.request_process(&run_id(1), request()).unwrap();
    runtime.tick();
    assert!(runtime.take_settling().is_empty());

    runtime.interrupt_runs(&[run_id(1)]);
    assert_eq!(runtime.process_stops(&run_id(1)), 1);
    assert!(matches!(receiver.try_recv(), Err(oneshot::Canceled)));
    assert_eq!(
        runtime.take_settling(),
        [run_id(1)],
        "its phase runs again, with no reload"
    );
    assert!(runtime.in_flight(&run_id(1)).is_empty());
}

/// The judge's process: an agent's, holding a session slot.
fn judge_request() -> ProcessRequest {
    ProcessRequest {
        program: "claude".to_string(),
        session: true,
        ..ProcessRequest::default()
    }
}

#[test]
fn verify_judge_process_takes_a_run_slot_and_a_session_slot() {
    let temp = TempDir::new().unwrap();
    // Two run slots and one session slot.
    let mut runtime = one_session(2);
    at_end(&mut runtime, temp.path());
    let mut receiver = runtime
        .request_process(&run_id(1), judge_request())
        .unwrap();
    runtime.tick();
    assert_eq!(runtime.in_flight(&run_id(1)), [NodeKey::verify_pre()]);
    assert_eq!(
        runtime.sessions_in_flight(),
        1,
        "the judge holds the session slot"
    );

    // Run 2 gets the second run slot, but its agent waits for the session slot.
    runtime.add(spec(temp.path(), 2)).unwrap();
    runtime.tick();
    assert!(!runtime.is_queued(&run_id(2)));
    assert_eq!(
        runtime.runner().started.len(),
        1,
        "only run 1's work started"
    );

    runtime.runner_mut().release(&run_id(1));
    runtime.tick();
    assert!(answered(&mut receiver).expect("answered").is_ok());
    assert_eq!(runtime.runner().started.len(), 2, "run 2's work started");

    // With one run slot, a run waits Queued while a judge runs.
    let temp = TempDir::new().unwrap();
    let mut runtime = one_slot();
    at_end(&mut runtime, temp.path());
    let _receiver = runtime
        .request_process(&run_id(1), judge_request())
        .unwrap();
    runtime.tick();
    runtime.add(spec(temp.path(), 2)).unwrap();
    runtime.tick();
    assert!(runtime.is_queued(&run_id(2)));
}

#[test]
fn verify_judge_process_waits_for_a_free_session_slot() {
    let temp = TempDir::new().unwrap();
    let mut runner = FakeRunner::new();
    runner.hold_processes = true;
    let limits = Limits {
        max_concurrent_runs: 2,
        max_concurrent_sessions: Some(1),
        ..Limits::default()
    };
    let mut runtime = Runtime::new(limits, runner);
    runtime.hold_success(true);
    runtime.add(spec(temp.path(), 1)).unwrap();
    runtime.tick();
    runtime.runner_mut().release_node(&run_id(1), "work");
    runtime.tick();
    assert_eq!(runtime.take_settling(), [run_id(1)]);
    runtime
        .record_end_marker(
            &run_id(1),
            Event::Verifying {
                phase: VerifyPhase::Pre,
            },
        )
        .unwrap();
    // Run 2's agent takes the one session slot.
    runtime.add(spec(temp.path(), 2)).unwrap();
    runtime.tick();
    assert_eq!(runtime.runner().started.len(), 2);

    let _receiver = runtime
        .request_process(&run_id(1), judge_request())
        .unwrap();
    runtime.tick();
    assert!(
        runtime.runner().processes_started.is_empty(),
        "no session slot is free"
    );
    runtime.runner_mut().release_node(&run_id(2), "work");
    runtime.tick();
    assert_eq!(runtime.runner().processes_started.len(), 1);
    assert_eq!(runtime.in_flight(&run_id(1)), [NodeKey::verify_pre()]);
}

#[test]
fn verify_judge_halt_holds_the_run_and_a_reload_keeps_it_halted() {
    let temp = TempDir::new().unwrap();
    let mut runtime = one_slot();
    at_end(&mut runtime, temp.path());
    runtime
        .record_judged(
            &run_id(1),
            bongos_workflow_model::JudgeVerdict::Halt,
            "tests never ran".to_string(),
        )
        .unwrap();
    let state = runtime.state(&run_id(1)).unwrap();
    assert!(state.halted);
    assert_eq!(state.lifecycle(), Lifecycle::Halted);
    assert!(
        runtime
            .record_judged(
                &run_id(1),
                bongos_workflow_model::JudgeVerdict::Pass,
                "again".to_string(),
            )
            .is_err(),
        "a halted run is not judged again"
    );
    runtime.tick();
    assert!(runtime.take_settling().is_empty());
    drop(runtime);

    let mut reloaded = one_slot();
    reloaded.load(spec(temp.path(), 1)).unwrap();
    let state = reloaded.state(&run_id(1)).unwrap();
    assert!(state.halted);
    assert!(!state.pre_passed);
    assert!(
        reloaded.take_settling().is_empty(),
        "nothing of its end runs again"
    );
    assert!(!reloaded.is_queued(&run_id(1)));
    reloaded.tick();
    assert!(reloaded.take_settling().is_empty());
}
