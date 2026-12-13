//! Tests of environment waits in the runtime: an environment failure waits (no process, no
//! slot, no retry) instead of failing, the run's other branches finish and start nothing, a clear
//! reruns only the waiting key as a try not counted against `retries`, a check with no verdict
//! becomes a wait only a person clears through 47's resume, a crash during a wait comes back to
//! the same wait, the start gates, and the setting off. Logs live in temporary directories; the
//! runner is scripted and starts no process. Times are fixed strings, never the clock.

use std::path::Path;

use bongos_workflow_model::record::{EndState, Lifecycle};
use bongos_workflow_model::{
    Attention, ClearedBy, EnvWait, Event, Failure, FailureClass, FailureReason, Limits, NodeKey,
    WaitAction, parse,
};
use serde_json::json;
use tempfile::TempDir;

use crate::env_waits::NodeGo;
use crate::runtime::fake::FakeRunner;
use crate::runtime::{RunSpec, Runtime, RuntimeError};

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

const FAN: &str = r#"
schema = 1
name = "fan"
start = "split"

[nodes.split]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = ["a", "b", "c"] }]

[nodes.a]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "gather" }]

[nodes.b]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "gather" }]

[nodes.c]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "gather" }]

[nodes.gather]
kind = "agent"
join = { wait = "all" }
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

/// A check with no route for `no_verdict`; a failing check goes to a fix round.
const CHECKED: &str = r#"
schema = 1
name = "checked"
start = "check"

[nodes.check]
kind = "program"
use = "checks"
routes = [
  { when = { verdict = "pass" }, to = "done" },
  { when = { verdict = "fail" }, to = "fix" },
]

[nodes.fix]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "check" }]

[ends.done]
kind = "success"
"#;

const SINCE: &str = "2026-01-01T00:00:00Z";
const RUN: &str = "01890a5d-ac96-774b-bcce-b30200000001";

fn spec(root: &Path, text: &str) -> RunSpec {
    RunSpec {
        id: RUN.to_string(),
        definition: parse(text).unwrap(),
        attempt_dir: root.join(format!("runs/{RUN}/attempts/1")),
        loop_bound: 5,
    }
}

fn runtime_with(runner: FakeRunner, retries: u32, env_waits: bool) -> Runtime<FakeRunner> {
    let mut runtime = Runtime::new(
        Limits {
            retries,
            ..Limits::default()
        },
        runner,
    );
    runtime.set_env_waits(env_waits);
    runtime
}

fn auto() -> FakeRunner {
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    runner
}

fn ticks(runtime: &mut Runtime<FakeRunner>, n: usize) {
    for _ in 0..n {
        runtime.tick();
    }
}

/// Appends the waits due, each with action `Wait` (a check with no verdict is always `Ask`).
fn record(runtime: &mut Runtime<FakeRunner>) -> Vec<String> {
    runtime.record_env_waits(
        &|due: &crate::env_waits::WaitDue<'_>| {
            EnvWait::for_failure(due.failure, WaitAction::Wait, due.now)
        },
        SINCE,
    )
}

fn started(runtime: &Runtime<FakeRunner>) -> Vec<String> {
    runtime
        .runner()
        .started
        .iter()
        .map(|(_, key)| key.to_string())
        .collect()
}

fn key(node: &str) -> NodeKey {
    NodeKey::new(node, 1)
}

fn item(node: &str, index: u32) -> NodeKey {
    key(node).in_branch("split", index)
}

fn check_result(verdict: &str) -> serde_json::Value {
    json!({
        "verdict": verdict,
        "failing": [],
        "scope": "changed files",
        "evidence": [],
        "summary": "",
    })
}

#[test]
fn an_environment_failure_waits_with_no_process_no_slot_and_no_retry() {
    let temp = TempDir::new().unwrap();
    let mut runner = auto();
    runner.fail_as("work", 1, FailureReason::DiskBelowFloor);
    let mut runtime = runtime_with(runner, 2, true);
    runtime.add(spec(temp.path(), SINGLE)).unwrap();
    ticks(&mut runtime, 3);

    // The failed try is not retried, even with retries left, and nothing else starts.
    assert_eq!(started(&runtime), ["work#1"]);
    assert_eq!(runtime.env_waits_due(RUN).len(), 1);
    assert_eq!(record(&mut runtime), [RUN]);
    assert!(record(&mut runtime).is_empty(), "a wait is appended once");
    ticks(&mut runtime, 5);
    assert_eq!(started(&runtime), ["work#1"]);

    let state = runtime.state(RUN).unwrap();
    let wait = &state.env_waits[&Some(key("work"))];
    assert_eq!(wait.reason, FailureReason::DiskBelowFloor);
    assert_eq!(wait.class, FailureClass::Environment);
    assert_eq!(wait.action, WaitAction::Wait);
    assert_eq!(wait.since, SINCE);
    assert_eq!(state.ended, None);
    assert_eq!(state.lifecycle(), Lifecycle::Running);
    // No process, no session slot, no run slot.
    assert!(runtime.in_flight(RUN).is_empty());
    assert!(runtime.runner().in_flight().is_empty());
    assert_eq!(runtime.sessions_in_flight(), 0);
    assert!(!runtime.is_queued(RUN));
    assert_eq!(
        state.attention(),
        Some(Attention::WaitingOnEnvironment(
            "Waiting on environment: disk below floor, work: scripted failure".to_string()
        ))
    );
}

#[test]
fn other_branches_finish_start_nothing_and_a_clear_reruns_only_the_waiting_key() {
    let temp = TempDir::new().unwrap();
    let mut runner = FakeRunner::new();
    runner.fail_as("b", 1, FailureReason::NetworkUnavailable);
    let mut runtime = runtime_with(runner, 2, true);
    runtime.add(spec(temp.path(), FAN)).unwrap();
    runtime.tick();
    runtime.runner_mut().release_all();
    runtime.tick();
    assert_eq!(started(&runtime).len(), 4, "split, then a, b and c");

    // b fails on the network while a and c still run.
    runtime.runner_mut().release_node(RUN, "b");
    runtime.tick();
    assert_eq!(record(&mut runtime), [RUN]);
    assert_eq!(runtime.runner().in_flight().len(), 2);

    // a and c finish and are recorded; nothing new starts, the join least of all.
    runtime.runner_mut().release_all();
    ticks(&mut runtime, 5);
    let state = runtime.state(RUN).unwrap();
    assert!(state.running.is_empty());
    assert_eq!(state.finished.len(), 4);
    assert_eq!(started(&runtime).len(), 4);
    assert_eq!(runtime.sessions_in_flight(), 0);

    // The clear reruns b alone, as a new try; a and c keep their results.
    runtime
        .clear_wait(RUN, &Some(item("b", 1)), ClearedBy::Person, None)
        .unwrap();
    runtime.tick();
    assert_eq!(
        started(&runtime),
        [
            "split#1",
            "a[split=0]#1",
            "b[split=1]#1",
            "c[split=2]#1",
            "b[split=1]#1"
        ]
    );
    assert_eq!(
        runtime.state(RUN).unwrap().running[&item("b", 1)].try_number,
        2
    );
    runtime.runner_mut().auto_finish = true;
    ticks(&mut runtime, 10);
    let state = runtime.state(RUN).unwrap();
    assert_eq!(state.ended, Some((EndState::Succeeded, None)));
    let nodes: Vec<String> = started(&runtime);
    assert_eq!(nodes.len(), 6, "{nodes:?}");
    assert_eq!(nodes[5], "gather#1");
}

#[test]
fn a_cleared_environment_failure_is_not_counted_against_retries() {
    let temp = TempDir::new().unwrap();
    let mut runner = auto();
    runner.fail_as("work", 1, FailureReason::AgentNotInstalledOrLoggedOut);
    let mut runtime = runtime_with(runner, 1, true);
    runtime.add(spec(temp.path(), SINGLE)).unwrap();
    ticks(&mut runtime, 3);
    record(&mut runtime);

    // After the clear the rerun fails once on its own; its one retry is still there.
    runtime
        .runner_mut()
        .fail_as("work", 1, FailureReason::AgentExitedNonzero);
    runtime
        .clear_wait(RUN, &Some(key("work")), ClearedBy::Probe, None)
        .unwrap();
    ticks(&mut runtime, 10);
    let state = runtime.state(RUN).unwrap();
    assert_eq!(state.ended, Some((EndState::Succeeded, None)));
    assert_eq!(started(&runtime), ["work#1", "work#1", "work#1"]);
    assert!(state.env_waits.is_empty());
}

#[test]
fn with_environment_waits_off_the_run_fails_as_before_with_class_environment() {
    let temp = TempDir::new().unwrap();
    let mut runner = auto();
    runner.fail_as("work", 1, FailureReason::DiskBelowFloor);
    let mut runtime = runtime_with(runner, 0, false);
    runtime.add(spec(temp.path(), SINGLE)).unwrap();
    ticks(&mut runtime, 5);

    assert!(runtime.env_waits_due(RUN).is_empty());
    assert!(record(&mut runtime).is_empty());
    let state = runtime.state(RUN).unwrap();
    let Some((EndState::Failed, Some(failure))) = &state.ended else {
        panic!("the run did not fail: {:?}", state.ended);
    };
    assert_eq!(failure.reason, FailureReason::DiskBelowFloor);
    assert_eq!(failure.class, FailureClass::Environment);
    assert!(state.env_waits.is_empty());
    assert!(
        !runtime
            .events(RUN)
            .unwrap()
            .iter()
            .any(|event| matches!(event, Event::EnvWaitStarted { .. }))
    );
}

#[test]
fn a_check_with_no_verdict_waits_on_you_and_clears_through_resumed_with_no_fix_round() {
    let temp = TempDir::new().unwrap();
    let mut runner = auto();
    runner.script("check", check_result("no_verdict"));
    let mut runtime = runtime_with(runner, 2, true);
    runtime.add(spec(temp.path(), CHECKED)).unwrap();
    ticks(&mut runtime, 3);
    assert_eq!(record(&mut runtime), [RUN]);

    let state = runtime.state(RUN).unwrap();
    assert!(state.held.contains_key(&key("check")));
    let wait = &state.env_waits[&Some(key("check"))];
    assert_eq!(wait.reason, FailureReason::CheckNoVerdict);
    assert_eq!(
        wait.action,
        WaitAction::Ask,
        "the probe's action is not asked"
    );
    let Some(Attention::WaitingOnYou(text)) = state.attention() else {
        panic!("not waiting on you: {:?}", state.attention());
    };
    assert!(
        text.starts_with("Waiting on environment: check had no verdict, check: "),
        "{text}"
    );

    runtime.runner_mut().script("check", check_result("pass"));
    runtime
        .clear_wait(RUN, &Some(key("check")), ClearedBy::Person, None)
        .unwrap();
    let events = runtime.events(RUN).unwrap();
    assert!(matches!(
        &events[events.len() - 2..],
        [Event::EnvWaitCleared { .. }, Event::Resumed]
    ));
    ticks(&mut runtime, 10);
    let state = runtime.state(RUN).unwrap();
    assert_eq!(state.ended, Some((EndState::Succeeded, None)));
    assert_eq!(started(&runtime), ["check#1", "check#1"], "no fix round");
}

#[test]
fn a_crash_during_a_wait_comes_back_to_the_same_wait_with_no_process() {
    let temp = TempDir::new().unwrap();
    let mut runner = auto();
    runner.fail_as("b", 1, FailureReason::McpServerUnavailable);
    let mut runtime = runtime_with(runner, 2, true);
    runtime.add(spec(temp.path(), FAN)).unwrap();
    ticks(&mut runtime, 6);
    record(&mut runtime);
    ticks(&mut runtime, 3);
    let before = runtime.state(RUN).unwrap();
    assert_eq!(before.env_waits.len(), 1);
    drop(runtime);

    let mut runtime = runtime_with(FakeRunner::new(), 2, true);
    runtime.load(spec(temp.path(), FAN)).unwrap();
    ticks(&mut runtime, 5);
    let after = runtime.state(RUN).unwrap();
    assert_eq!(after.env_waits, before.env_waits);
    assert_eq!(
        after.finished, before.finished,
        "completed keys keep their results"
    );
    assert!(runtime.runner().started.is_empty(), "nothing started");
    assert!(record(&mut runtime).is_empty());
    assert!(!runtime.is_queued(RUN));

    // Cleared after the reload, only the waiting key reruns.
    runtime
        .clear_wait(RUN, &Some(item("b", 1)), ClearedBy::Person, None)
        .unwrap();
    runtime.tick();
    assert_eq!(started(&runtime), ["b[split=1]#1"]);
}

#[test]
fn a_crash_between_a_finish_and_its_wait_still_waits_and_never_retries() {
    let temp = TempDir::new().unwrap();
    let mut runner = auto();
    runner.fail_as("work", 1, FailureReason::DiskBelowFloor);
    let mut runtime = runtime_with(runner, 2, true);
    runtime.add(spec(temp.path(), SINGLE)).unwrap();
    ticks(&mut runtime, 3);
    // The finish is in the log; the process dies before the wait is appended.
    drop(runtime);

    let mut runtime = runtime_with(auto(), 2, true);
    runtime.load(spec(temp.path(), SINGLE)).unwrap();
    ticks(&mut runtime, 3);
    assert!(runtime.runner().started.is_empty(), "not retried");
    assert_eq!(record(&mut runtime), [RUN]);
    let state = runtime.state(RUN).unwrap();
    assert_eq!(state.env_wait_count[&Some(key("work"))], 1);
    ticks(&mut runtime, 3);
    assert!(runtime.runner().started.is_empty());
}

#[test]
fn a_second_clear_or_a_clear_of_an_earlier_wait_is_refused_and_reruns_nothing() {
    let temp = TempDir::new().unwrap();
    let mut runner = FakeRunner::new();
    runner.fail_as("work", 1, FailureReason::DiskBelowFloor);
    let mut runtime = runtime_with(runner, 2, true);
    runtime.add(spec(temp.path(), SINGLE)).unwrap();
    runtime.tick();
    runtime.runner_mut().release_all();
    runtime.tick();
    record(&mut runtime);
    let wait = Some(key("work"));
    assert_eq!(runtime.env_wait(RUN, &wait).unwrap().1, 1);

    // A recheck of another wait of the key (a count it never had) clears nothing.
    assert!(matches!(
        runtime.clear_wait(RUN, &wait, ClearedBy::Recheck, Some(2)),
        Err(RuntimeError::NotWaiting(..))
    ));
    runtime
        .clear_wait(RUN, &wait, ClearedBy::Recheck, Some(1))
        .unwrap();
    assert!(matches!(
        runtime.clear_wait(RUN, &wait, ClearedBy::Person, None),
        Err(RuntimeError::NotWaiting(..))
    ));
    assert!(matches!(
        runtime.record_recheck(RUN, &wait, 1, false, "late".to_string()),
        Err(RuntimeError::NotWaiting(..))
    ));
    ticks(&mut runtime, 3);
    assert_eq!(started(&runtime), ["work#1", "work#1"], "one rerun");
    let clears = runtime
        .events(RUN)
        .unwrap()
        .iter()
        .filter(|event| matches!(event, Event::EnvWaitCleared { .. }))
        .count();
    assert_eq!(clears, 1);
}

#[test]
fn a_recheck_that_finds_it_still_down_keeps_the_wait_with_its_reading() {
    let temp = TempDir::new().unwrap();
    let mut runner = auto();
    runner.fail_as("work", 1, FailureReason::NetworkUnavailable);
    let mut runtime = runtime_with(runner, 2, true);
    runtime.add(spec(temp.path(), SINGLE)).unwrap();
    ticks(&mut runtime, 3);
    record(&mut runtime);
    let wait = Some(key("work"));

    runtime
        .record_recheck(RUN, &wait, 1, false, "no route to host".to_string())
        .unwrap();
    ticks(&mut runtime, 3);
    let state = runtime.state(RUN).unwrap();
    assert_eq!(
        state.env_waits[&wait].reading.as_deref(),
        Some("no route to host")
    );
    assert!(
        state
            .attention()
            .unwrap()
            .text()
            .ends_with("(last check: no route to host)")
    );
    assert_eq!(started(&runtime), ["work#1"]);
}

#[test]
fn a_persons_resume_clears_every_wait() {
    let temp = TempDir::new().unwrap();
    let mut runner = auto();
    runner.fail_as("work", 1, FailureReason::WorktreeUnavailable);
    let mut runtime = runtime_with(runner, 2, true);
    runtime.add(spec(temp.path(), SINGLE)).unwrap();
    ticks(&mut runtime, 3);
    record(&mut runtime);

    runtime.resume(RUN).unwrap();
    assert!(runtime.events(RUN).unwrap().iter().any(|event| matches!(
        event,
        Event::EnvWaitCleared {
            by: ClearedBy::Person,
            ..
        }
    )));
    ticks(&mut runtime, 5);
    let state = runtime.state(RUN).unwrap();
    assert_eq!(state.ended, Some((EndState::Succeeded, None)));
    assert_eq!(started(&runtime), ["work#1", "work#1"]);
}

#[test]
fn a_start_gate_wait_waits_without_a_session_and_its_clear_asks_again() {
    let temp = TempDir::new().unwrap();
    let mut runtime = runtime_with(auto(), 2, true);
    runtime.set_start_gates(true);
    runtime.add(spec(temp.path(), SINGLE)).unwrap();
    ticks(&mut runtime, 3);
    assert!(
        runtime.runner().started.is_empty(),
        "the gates have not answered"
    );
    let asked = runtime.start_gates_mut().take_requests();
    assert_eq!(asked, [(RUN.to_string(), key("work"))]);
    assert!(runtime.start_gates_mut().take_requests().is_empty());

    let failure = Failure::new(
        FailureReason::UsageLimit,
        Some(key("work")),
        "resets at 14:00",
    );
    runtime
        .start_gates_mut()
        .answer(RUN, &key("work"), NodeGo::Wait(failure));
    ticks(&mut runtime, 3);
    assert_eq!(record(&mut runtime), [RUN]);
    let events = runtime.events(RUN).unwrap();
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::NodeStarted { .. })),
        "no session: {events:?}"
    );
    let state = runtime.state(RUN).unwrap();
    assert_eq!(
        state.env_waits[&Some(key("work"))].reason,
        FailureReason::UsageLimit
    );
    assert!(runtime.runner().started.is_empty());

    // Cleared, the key asks the gates again; it starts once they say go.
    runtime
        .clear_wait(RUN, &Some(key("work")), ClearedBy::Probe, None)
        .unwrap();
    ticks(&mut runtime, 3);
    assert_eq!(
        runtime.start_gates_mut().take_requests(),
        [(RUN.to_string(), key("work"))]
    );
    runtime
        .start_gates_mut()
        .answer(RUN, &key("work"), NodeGo::Go);
    ticks(&mut runtime, 5);
    assert_eq!(started(&runtime), ["work#1"]);
    assert_eq!(
        runtime.state(RUN).unwrap().ended,
        Some((EndState::Succeeded, None))
    );
}

fn usage_limit() -> NodeGo {
    NodeGo::Wait(Failure::new(
        FailureReason::UsageLimit,
        Some(key("work")),
        "resets at 14:00",
    ))
}

/// Answers the one pending gate question about `work` with `answer`.
fn answer_work(runtime: &mut Runtime<FakeRunner>, answer: NodeGo) {
    assert_eq!(
        runtime.start_gates_mut().take_requests(),
        [(RUN.to_string(), key("work"))]
    );
    runtime.start_gates_mut().answer(RUN, &key("work"), answer);
}

#[test]
fn a_start_gate_wait_on_a_retry_step_of_a_failed_run_waits_and_its_clear_reruns_the_key() {
    let temp = TempDir::new().unwrap();
    let mut runner = auto();
    runner.fail_as("work", 1, FailureReason::AgentExitedNonzero);
    let mut runtime = runtime_with(runner, 0, true);
    runtime.add(spec(temp.path(), SINGLE)).unwrap();
    ticks(&mut runtime, 5);
    assert!(matches!(
        runtime.state(RUN).unwrap().ended,
        Some((EndState::Failed, _))
    ));

    runtime.set_start_gates(true);
    runtime.rerun(RUN, key("work")).unwrap();
    ticks(&mut runtime, 3);
    answer_work(&mut runtime, usage_limit());
    ticks(&mut runtime, 3);
    assert_eq!(record(&mut runtime), [RUN], "the wait is recorded");

    // The wait reopened the failed run: it waits on the environment, with nothing started.
    let state = runtime.state(RUN).unwrap();
    assert_eq!(state.ended, None);
    assert_eq!(
        state.env_waits[&Some(key("work"))].reason,
        FailureReason::UsageLimit
    );
    assert!(matches!(
        state.attention(),
        Some(Attention::WaitingOnEnvironment(_))
    ));
    assert_eq!(started(&runtime), ["work#1"]);

    runtime
        .clear_wait(RUN, &Some(key("work")), ClearedBy::Probe, None)
        .unwrap();
    ticks(&mut runtime, 3);
    answer_work(&mut runtime, NodeGo::Go);
    ticks(&mut runtime, 5);
    assert_eq!(started(&runtime), ["work#1", "work#1"]);
    assert_eq!(
        runtime.state(RUN).unwrap().ended,
        Some((EndState::Succeeded, None))
    );
}

#[test]
fn a_start_gate_wait_on_a_resumed_interrupted_key_reruns_it_on_the_clear_with_no_second_resume() {
    let temp = TempDir::new().unwrap();
    let mut runtime = runtime_with(FakeRunner::new(), 2, true);
    runtime.add(spec(temp.path(), SINGLE)).unwrap();
    runtime.tick();
    assert_eq!(started(&runtime), ["work#1"]);
    runtime.quit();
    drop(runtime);

    let mut runtime = runtime_with(auto(), 2, true);
    runtime.set_start_gates(true);
    runtime.load(spec(temp.path(), SINGLE)).unwrap();
    assert_eq!(runtime.resume(RUN).unwrap(), [key("work")]);
    ticks(&mut runtime, 3);
    answer_work(&mut runtime, usage_limit());
    ticks(&mut runtime, 3);
    assert_eq!(record(&mut runtime), [RUN], "the wait is recorded");
    let state = runtime.state(RUN).unwrap();
    assert!(state.env_waits.contains_key(&Some(key("work"))));
    assert!(runtime.runner().started.is_empty());

    runtime
        .clear_wait(RUN, &Some(key("work")), ClearedBy::Probe, None)
        .unwrap();
    ticks(&mut runtime, 3);
    answer_work(&mut runtime, NodeGo::Go);
    ticks(&mut runtime, 5);
    assert_eq!(started(&runtime), ["work#1"]);
    let state = runtime.state(RUN).unwrap();
    assert!(state.interrupted.is_empty());
    assert_eq!(state.ended, Some((EndState::Succeeded, None)));
}
