use std::fs;

use bongos_workflow_model::record::{EndState, Lifecycle};
use bongos_workflow_model::{Event, FailureReason, StopOptions, replay};
use tempfile::TempDir;

use crate::runtime::fake::FakeRunner;
use crate::runtime::{EVENTS_FILE, RuntimeError};
use crate::runtime_tests::{SINGLE, key, lifecycle, run_id, runtime, spec};

#[test]
fn a_routed_try_records_its_route_just_before_it_starts() {
    use bongos_workflow_model::record::{Route, RoutedTry};
    let temp = TempDir::new().unwrap();
    let routed = RoutedTry {
        route: Route {
            tier: "light".to_string(),
            runner: "claude".to_string(),
            model: Some("m-light".to_string()),
            effort: None,
            rule: "cheap work".to_string(),
            escalated_from: None,
        },
        commit: "c1".to_string(),
        effort_dropped: false,
    };
    let mut fake = FakeRunner::new();
    fake.routes.insert("work".to_string(), routed.clone());
    let mut runtime = runtime(fake);
    runtime.add(spec(temp.path(), 1, SINGLE)).unwrap();
    runtime.tick();

    let events = runtime.events(&run_id(1)).unwrap();
    let routed_at = events
        .iter()
        .position(|event| matches!(event, Event::NodeRouted { .. }))
        .expect("a NodeRouted event");
    assert!(matches!(events[routed_at + 1], Event::NodeStarted { .. }));
    assert_eq!(
        events[routed_at],
        Event::NodeRouted {
            key: key("work"),
            route: routed.route.clone(),
            commit: "c1".to_string(),
            effort_dropped: false,
        }
    );
    assert_eq!(runtime.runner().routed_starts[0].1, Some(routed));
}

#[test]
fn an_unrouted_try_records_no_route() {
    let temp = TempDir::new().unwrap();
    let mut runtime = runtime(FakeRunner::new());
    runtime.add(spec(temp.path(), 1, SINGLE)).unwrap();
    runtime.tick();
    let events = runtime.events(&run_id(1)).unwrap();
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::NodeRouted { .. }))
    );
}

const RETRIED: &str = r#"
schema = 1
name = "retried"
start = "work"

[nodes.work]
kind = "agent"
retries = 1
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

#[test]
fn a_stopped_stalled_try_fails_as_stalled_and_the_nodes_retry_follows() {
    let temp = TempDir::new().unwrap();
    let mut runtime = runtime(FakeRunner::new());
    runtime.add(spec(temp.path(), 1, RETRIED)).unwrap();
    runtime.tick();
    assert_eq!(runtime.runner().started.len(), 1);

    runtime
        .stop_try(
            &run_id(1),
            &key("work"),
            FailureReason::Stalled,
            StopOptions::default(),
        )
        .unwrap();
    let state = runtime.state(&run_id(1)).unwrap();
    let failure = state
        .last_finish(&key("work"))
        .unwrap()
        .failure
        .clone()
        .unwrap();
    assert_eq!(failure.reason, FailureReason::Stalled);
    assert_eq!(runtime.runner().stopped.len(), 1);
    assert!(runtime.in_flight(&run_id(1)).is_empty());

    // The retry starts; nothing else was halted.
    runtime.tick();
    assert_eq!(runtime.runner().started.len(), 2);
    assert_eq!(lifecycle(&runtime, 1), Lifecycle::Running);

    // A stall on every retry fails the run with a definition failure.
    runtime
        .stop_try(
            &run_id(1),
            &key("work"),
            FailureReason::Stalled,
            StopOptions::default(),
        )
        .unwrap();
    runtime.tick();
    let state = runtime.state(&run_id(1)).unwrap();
    let (end, failure) = state.ended.unwrap();
    assert_eq!(end, EndState::Failed);
    let failure = failure.unwrap();
    assert_eq!(failure.reason, FailureReason::Stalled);
    assert_eq!(
        failure.class,
        bongos_workflow_model::FailureClass::Definition
    );
}

/// A node with no retries of its own.
const NO_RETRIES: &str = r#"
schema = 1
name = "once"
start = "work"

[nodes.work]
kind = "agent"
retries = 0
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

/// Run `n`'s log as written to its file, replayed afresh.
fn replayed(temp: &TempDir, n: u32, text: &str) -> bongos_workflow_model::RunState {
    let path = spec(temp.path(), n, text).attempt_dir.join(EVENTS_FILE);
    let parsed = bongos_workflow_model::record::parse_log(fs::read(path).unwrap()).unwrap();
    replay(&parsed.events)
}

#[test]
fn an_uncounted_overrun_stop_uses_none_of_the_nodes_retries_and_replay_agrees() {
    let temp = TempDir::new().unwrap();
    let mut runtime = runtime(FakeRunner::new());
    runtime.add(spec(temp.path(), 1, NO_RETRIES)).unwrap();
    runtime.tick();
    assert_eq!(runtime.runner().started.len(), 1);

    let uncounted = StopOptions {
        uncounted: true,
        hold_retry: false,
    };
    runtime
        .stop_try(&run_id(1), &key("work"), FailureReason::Overrun, uncounted)
        .unwrap();
    let finish = runtime
        .state(&run_id(1))
        .unwrap()
        .last_finish(&key("work"))
        .cloned()
        .unwrap();
    assert_eq!(finish.failure.unwrap().reason, FailureReason::Overrun);
    assert_eq!(finish.stop, uncounted);
    // Replay of the written log reads the same option back.
    let replayed = replayed(&temp, 1, NO_RETRIES);
    assert_eq!(replayed.last_finish(&key("work")).unwrap().stop, uncounted);

    // With no retries of its own, the node still gets a new try: the stop used none.
    runtime.tick();
    assert_eq!(runtime.runner().started.len(), 2);
    assert_eq!(lifecycle(&runtime, 1), Lifecycle::Running);

    // A counted stop then fails the run, as a task failure (an overrun never becomes a
    // definition failure by itself).
    runtime
        .stop_try(
            &run_id(1),
            &key("work"),
            FailureReason::Overrun,
            StopOptions::default(),
        )
        .unwrap();
    runtime.tick();
    let (end, failure) = runtime.state(&run_id(1)).unwrap().ended.unwrap();
    assert_eq!(end, EndState::Failed);
    let failure = failure.unwrap();
    assert_eq!(failure.reason, FailureReason::Overrun);
    assert_eq!(failure.class, bongos_workflow_model::FailureClass::Task);
}

#[test]
fn an_overrun_stop_that_holds_the_retry_leaves_the_run_failed_and_replay_agrees() {
    let temp = TempDir::new().unwrap();
    let mut runtime = runtime(FakeRunner::new());
    runtime.add(spec(temp.path(), 1, RETRIED)).unwrap();
    runtime.tick();
    let held = StopOptions {
        uncounted: true,
        hold_retry: true,
    };
    runtime
        .stop_try(&run_id(1), &key("work"), FailureReason::Overrun, held)
        .unwrap();
    runtime.tick();
    // The node's own retry did not follow.
    assert_eq!(runtime.runner().started.len(), 1);
    let (end, failure) = runtime.state(&run_id(1)).unwrap().ended.unwrap();
    assert_eq!(end, EndState::Failed);
    assert_eq!(failure.unwrap().reason, FailureReason::Overrun);
    let replayed = replayed(&temp, 1, RETRIED);
    assert_eq!(replayed.last_finish(&key("work")).unwrap().stop, held);
    assert!(matches!(replayed.ended, Some((EndState::Failed, _))));
}

#[test]
fn stopping_a_try_that_does_not_run_is_refused() {
    let temp = TempDir::new().unwrap();
    let mut runtime = runtime(FakeRunner::new());
    runtime.add(spec(temp.path(), 1, RETRIED)).unwrap();
    runtime.tick();
    let refused = runtime
        .stop_try(
            &run_id(1),
            &key("other"),
            FailureReason::Stalled,
            StopOptions::default(),
        )
        .unwrap_err();
    assert!(matches!(refused, RuntimeError::NoTryRunning(..)));
    assert_eq!(runtime.runner().started.len(), 1);
}
