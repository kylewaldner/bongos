//! Tests of the engine runtime: the run and session limits, Queued, halt with a child that ignores
//! SIGTERM, quit and relaunch as interrupted, and the orphan kill at load. Logs live in temporary
//! directories; real processes are `sh` and `sleep` in their own sessions.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use bongos_workflow_model::record::{CapReached, EndState, Lifecycle};
use bongos_workflow_model::{Definition, Event, FailureReason, Limits, NodeKey, parse, replay};
use serde_json::json;
use tempfile::TempDir;

use crate::runtime::fake::FakeRunner;
use crate::runtime::{EVENTS_FILE, RunSpec, Runtime};

pub(crate) const SINGLE: &str = r#"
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

pub(crate) const FAN: &str = r#"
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

const GATED: &str = r#"
schema = 1
name = "gated"
start = "work"

[nodes.work]
kind = "agent"
gate = { when = "before", question = "Go ahead?" }
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

/// Two checks run side by side in a fan-out, neither with a route for `no_verdict`.
pub(crate) const CHECKED_FAN: &str = r#"
schema = 1
name = "checkedfan"
start = "split"

[nodes.split]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = ["lint", "test"] }]

[nodes.lint]
kind = "program"
use = "checks"
routes = [
  { when = { verdict = "pass" }, to = "gather" },
  { when = { verdict = "fail" }, to = "broken" },
]

[nodes.test]
kind = "program"
use = "checks"
routes = [
  { when = { verdict = "pass" }, to = "gather" },
  { when = { verdict = "fail" }, to = "broken" },
]

[nodes.gather]
kind = "agent"
join = { wait = "all" }
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"

[ends.broken]
kind = "failure"
reason = "checks failed"
"#;

fn definition(text: &str) -> Definition {
    parse(text).unwrap()
}

pub(crate) fn run_id(n: u32) -> String {
    format!("01890a5d-ac96-774b-bcce-b302{n:08x}")
}

pub(crate) fn spec(root: &Path, n: u32, text: &str) -> RunSpec {
    RunSpec {
        id: run_id(n),
        definition: definition(text),
        attempt_dir: root.join(format!("runs/{}/attempts/1", run_id(n))),
        loop_bound: 5,
    }
}

pub(crate) fn runtime(runner: FakeRunner) -> Runtime<FakeRunner> {
    Runtime::new(Limits::default(), runner)
}

pub(crate) fn lifecycle(runtime: &Runtime<FakeRunner>, n: u32) -> Lifecycle {
    runtime.state(&run_id(n)).unwrap().lifecycle()
}

pub(crate) fn key(node: &str) -> NodeKey {
    NodeKey::new(node, 1)
}

pub(crate) fn item(node: &str, index: u32) -> NodeKey {
    NodeKey::new(node, 1).in_branch("split", index)
}

/// Waits until `condition` holds, failing after `limit`.
pub(crate) fn wait_until(limit: Duration, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + limit;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out after {limit:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn four_runs_with_a_limit_of_three_queue_one() {
    let temp = TempDir::new().unwrap();
    let mut runtime = runtime(FakeRunner::new());
    for n in 1..=4 {
        runtime.add(spec(temp.path(), n, SINGLE)).unwrap();
    }
    runtime.tick();

    let started: Vec<String> = runtime
        .runner()
        .started
        .iter()
        .map(|(run, _)| run.clone())
        .collect();
    assert_eq!(started, vec![run_id(1), run_id(2), run_id(3)]);
    for n in 1..=3 {
        assert_eq!(lifecycle(&runtime, n), Lifecycle::Running);
    }
    assert_eq!(lifecycle(&runtime, 4), Lifecycle::Queued);
    assert!(runtime.is_queued(&run_id(4)));
    assert_eq!(
        runtime.events(&run_id(4)).unwrap(),
        &[Event::Created, Event::Queued]
    );
    // The Queued event is on disk too.
    let log = std::fs::read_to_string(spec(temp.path(), 4, SINGLE).attempt_dir.join(EVENTS_FILE))
        .unwrap();
    assert_eq!(log.lines().count(), 2, "{log}");

    // A run that ends frees its slot for the queued one, and only then does it start.
    runtime.runner_mut().release(&run_id(2));
    runtime.tick();
    assert_eq!(
        lifecycle(&runtime, 2),
        Lifecycle::Ended(EndState::Succeeded)
    );
    assert_eq!(lifecycle(&runtime, 4), Lifecycle::Running);
    assert!(!runtime.is_queued(&run_id(4)));
    assert_eq!(runtime.runner().started.len(), 4);
    assert_eq!(runtime.runner().started[3].0, run_id(4));

    runtime.runner_mut().auto_finish = true;
    runtime.tick();
    for n in 1..=4 {
        assert_eq!(
            lifecycle(&runtime, n),
            Lifecycle::Ended(EndState::Succeeded)
        );
    }
}

#[test]
fn sessions_are_capped_at_six_across_runs() {
    let temp = TempDir::new().unwrap();
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    let mut runtime = runtime(runner);
    assert_eq!(runtime.limits().session_limit(), 6);
    for n in 1..=3 {
        runtime.add(spec(temp.path(), n, FAN)).unwrap();
    }

    // Each run's split starts; once they finish, three runs want three branches each.
    runtime.tick();
    assert_eq!(runtime.sessions_in_flight(), 3);
    runtime.tick();
    assert_eq!(runtime.sessions_in_flight(), 6);
    assert_eq!(runtime.runner().in_flight().len(), 6);

    for _ in 0..20 {
        runtime.tick();
    }
    assert_eq!(runtime.runner().max_in_flight, 6);
    for n in 1..=3 {
        assert_eq!(
            lifecycle(&runtime, n),
            Lifecycle::Ended(EndState::Succeeded)
        );
    }
    // Every branch of every run ran.
    assert_eq!(runtime.runner().started.len(), 3 * 5);
}

#[test]
fn quit_then_reload_shows_interrupted_and_starts_nothing() {
    let temp = TempDir::new().unwrap();
    let mut runtime = runtime(FakeRunner::new());
    runtime.add(spec(temp.path(), 1, FAN)).unwrap();
    runtime.add(spec(temp.path(), 2, SINGLE)).unwrap();
    runtime.tick();
    runtime.runner_mut().release(&run_id(1));
    runtime.tick();
    let in_flight: BTreeSet<NodeKey> = [item("a", 0), item("b", 1), item("c", 2)].into();
    assert_eq!(
        runtime
            .state(&run_id(1))
            .unwrap()
            .running
            .keys()
            .cloned()
            .collect::<BTreeSet<_>>(),
        in_flight
    );

    runtime.quit();
    assert_eq!(runtime.runner().stopped.len(), 4);
    assert!(!runtime.tick());
    drop(runtime);

    let mut relaunched = Runtime::new(Limits::default(), FakeRunner::new());
    let orphans = relaunched
        .load_all(vec![
            spec(temp.path(), 1, FAN),
            spec(temp.path(), 2, SINGLE),
        ])
        .unwrap();
    assert_eq!(orphans.len(), 2, "one outcome list per run");
    relaunched.tick();
    assert!(relaunched.runner().started.is_empty());
    let first = relaunched.state(&run_id(1)).unwrap();
    assert_eq!(
        first.interrupted.keys().cloned().collect::<BTreeSet<_>>(),
        in_flight
    );
    assert!(first.running.is_empty());
    assert_eq!(
        relaunched
            .state(&run_id(2))
            .unwrap()
            .interrupted
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        vec![key("work")]
    );
    // Loading appended nothing: the quit already recorded the interruption.
    let interrupted = relaunched
        .events(&run_id(1))
        .unwrap()
        .iter()
        .filter(|event| matches!(event, Event::Interrupted { .. }))
        .count();
    assert_eq!(interrupted, 1);
}

#[test]
#[cfg(unix)]
fn load_all_skips_a_run_whose_log_cannot_be_opened() {
    use std::os::unix::fs::PermissionsExt;
    let temp = TempDir::new().unwrap();
    let mut runtime = runtime(FakeRunner::new());
    runtime.add(spec(temp.path(), 1, SINGLE)).unwrap();
    runtime.add(spec(temp.path(), 2, SINGLE)).unwrap();
    runtime.quit();
    drop(runtime);
    let locked = spec(temp.path(), 1, SINGLE).attempt_dir.join(EVENTS_FILE);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o444)).unwrap();
    let writable = fs::OpenOptions::new().append(true).open(&locked).is_ok();

    let mut relaunched = Runtime::new(Limits::default(), FakeRunner::new());
    let results = relaunched
        .load_all(vec![
            spec(temp.path(), 1, SINGLE),
            spec(temp.path(), 2, SINGLE),
        ])
        .unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o644)).unwrap();
    if writable {
        return;
    }
    assert_eq!(results.len(), 2, "one result per spec");
    assert!(results[0].is_err());
    assert!(results[1].is_ok());
    assert!(relaunched.state(&run_id(1)).is_none());
    assert!(relaunched.state(&run_id(2)).is_some());
}

#[test]
fn reload_after_a_crash_marks_every_started_key_interrupted() {
    let temp = TempDir::new().unwrap();
    let mut runtime = runtime(FakeRunner::new());
    runtime.add(spec(temp.path(), 1, FAN)).unwrap();
    runtime.tick();
    runtime.runner_mut().release_all();
    runtime.tick();
    // A crash: no quit, the runtime is gone with its tries recorded as running.
    drop(runtime);

    let mut relaunched = Runtime::new(Limits::default(), FakeRunner::new());
    relaunched.load(spec(temp.path(), 1, FAN)).unwrap();
    relaunched.tick();
    assert!(relaunched.runner().started.is_empty());
    let state = relaunched.state(&run_id(1)).unwrap();
    assert_eq!(
        state.interrupted.keys().cloned().collect::<BTreeSet<_>>(),
        [item("a", 0), item("b", 1), item("c", 2)].into()
    );
    assert!(matches!(
        relaunched.events(&run_id(1)).unwrap().last(),
        Some(Event::Interrupted { keys }) if keys.len() == 3
    ));
}

#[test]
fn a_gate_holds_its_branch_and_no_session() {
    let temp = TempDir::new().unwrap();
    let mut runtime = runtime(FakeRunner::new());
    runtime.add(spec(temp.path(), 1, GATED)).unwrap();
    runtime.tick();
    assert!(runtime.runner().started.is_empty());
    assert_eq!(runtime.sessions_in_flight(), 0);
    let state = runtime.state(&run_id(1)).unwrap();
    assert_eq!(state.open_gates.get(&key("work")).unwrap(), "Go ahead?");
    // Stepping again opens nothing twice.
    runtime.tick();
    let opened = runtime
        .events(&run_id(1))
        .unwrap()
        .iter()
        .filter(|event| matches!(event, Event::GateOpened { .. }))
        .count();
    assert_eq!(opened, 1);
}

#[test]
fn scripted_results_route() {
    let temp = TempDir::new().unwrap();
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    runner.script("work", json!({ "summary": "done" }));
    let mut runtime = runtime(runner);
    runtime.add(spec(temp.path(), 1, SINGLE)).unwrap();
    runtime.tick();
    runtime.tick();
    let state = runtime.state(&run_id(1)).unwrap();
    assert_eq!(state.ended, Some((EndState::Succeeded, None)));
    assert_eq!(
        state.last_finish(&key("work")).unwrap().result,
        Some(json!({ "summary": "done" }))
    );
}

#[test]
fn runs_waiting_at_gates_hold_no_run_slot() {
    let temp = TempDir::new().unwrap();
    let mut runtime = runtime(FakeRunner::new());
    for n in 1..=3 {
        runtime.add(spec(temp.path(), n, GATED)).unwrap();
    }
    runtime.add(spec(temp.path(), 4, SINGLE)).unwrap();
    runtime.tick();

    for n in 1..=3 {
        let state = runtime.state(&run_id(n)).unwrap();
        assert!(state.open_gates.contains_key(&key("work")));
    }
    // The three gated runs freed their slots, so the fourth started.
    assert_eq!(runtime.runner().started, vec![(run_id(4), key("work"))]);
    assert_eq!(lifecycle(&runtime, 4), Lifecycle::Running);
    assert!(!runtime.is_queued(&run_id(4)));

    // A fifth run starts too while the gated runs wait.
    runtime.add(spec(temp.path(), 5, SINGLE)).unwrap();
    runtime.tick();
    assert_eq!(runtime.runner().started.len(), 2);
    assert_eq!(runtime.runner().started[1].0, run_id(5));
}

const UNBOUNDED_LOOP: &str = r#"
schema = 1
name = "loop"
start = "work"

[nodes.work]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "again" }]

[nodes.again]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "work" }]

[ends.done]
kind = "success"
"#;

#[test]
fn a_loaded_attempt_keeps_its_recorded_loop_bound() {
    let temp = TempDir::new().unwrap();
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    runner.script("work", json!({ "summary": "w" }));
    runner.script("again", json!({ "summary": "a" }));
    let mut runtime = runtime(runner);
    // The settings now say 9; the attempt recorded 2.
    runtime.set_limits(Limits {
        loop_bound: 9,
        ..Limits::default()
    });
    let mut spec = spec(temp.path(), 1, UNBOUNDED_LOOP);
    spec.loop_bound = 2;
    runtime.add(spec).unwrap();
    for _ in 0..20 {
        runtime.tick();
    }
    let state = runtime.state(&run_id(1)).unwrap();
    let (end, failure) = state.ended.unwrap();
    assert_eq!(end, EndState::Failed);
    assert_eq!(failure.unwrap().reason, FailureReason::LoopBoundReached);
    assert_eq!(state.passes.get("work"), Some(&2));
}

pub(crate) fn capped(cap: Option<f64>) -> Limits {
    Limits {
        run_max_cost_usd: cap,
        ..Limits::default()
    }
}

pub(crate) fn cap_events(runtime: &Runtime<FakeRunner>) -> Vec<Event> {
    runtime
        .events(&run_id(1))
        .unwrap()
        .iter()
        .filter(|event| matches!(event, Event::CapReached { .. } | Event::Halted))
        .cloned()
        .collect()
}

#[test]
fn no_cap_means_no_limit() {
    let temp = TempDir::new().unwrap();
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    runner.cost("work", 1_000_000.0);
    let mut runtime = runtime(runner);
    runtime.add(spec(temp.path(), 1, SINGLE)).unwrap();
    for _ in 0..5 {
        runtime.tick();
    }
    assert_eq!(
        lifecycle(&runtime, 1),
        Lifecycle::Ended(EndState::Succeeded)
    );
    assert_eq!(runtime.runner().budgets, [None]);
    assert_eq!(runtime.state(&run_id(1)).unwrap().cap_reached, None);
}

#[test]
fn a_run_with_no_finished_try_is_never_halted_by_the_cap() {
    let temp = TempDir::new().unwrap();
    let mut runtime = Runtime::new(capped(Some(0.0)), FakeRunner::new());
    runtime.add(spec(temp.path(), 1, SINGLE)).unwrap();
    runtime.tick();
    assert_eq!(lifecycle(&runtime, 1), Lifecycle::Running);
    assert!(cap_events(&runtime).is_empty());
}

#[test]
fn replay_treats_cap_reached_without_halted_as_halted_and_resumed_clears_it() {
    let reached = Event::CapReached {
        cap_usd: 5.0,
        cost_usd: 5.12,
        key: key("implement"),
    };
    let mut events = vec![Event::Created, reached];
    let state = replay(&events);
    assert_eq!(state.lifecycle(), Lifecycle::Halted);
    assert_eq!(
        state.cap_reached,
        Some(CapReached {
            cap_usd: 5.0,
            cost_usd: 5.12,
            key: key("implement"),
        })
    );
    assert_eq!(
        state.cap_reached.unwrap().reason(),
        "cost cap of $5.00 reached at node implement"
    );
    events.push(Event::Resumed);
    let state = replay(&events);
    assert!(!state.halted);
    assert_eq!(state.cap_reached, None);
}

#[test]
fn a_failed_run_is_not_halted_by_a_cap_set_afterwards() {
    let temp = TempDir::new().unwrap();
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    runner.cost("work", 1.0);
    runner.script("work", json!({ "summary": "w" }));
    runner.script("again", json!({ "summary": "a" }));
    let mut runtime = runtime(runner);
    let mut spec = spec(temp.path(), 1, UNBOUNDED_LOOP);
    spec.loop_bound = 2;
    runtime.add(spec).unwrap();
    for _ in 0..20 {
        runtime.tick();
    }
    assert_eq!(
        runtime.state(&run_id(1)).unwrap().ended.unwrap().0,
        EndState::Failed
    );
    runtime.set_limits(capped(Some(0.5)));
    runtime.tick();
    assert!(cap_events(&runtime).is_empty());
}

#[test]
fn two_runtimes_on_one_log_append_after_each_other_without_overwriting() {
    let temp = TempDir::new().unwrap();
    let mut a = runtime(FakeRunner::new());
    let mut b = runtime(FakeRunner::new());
    a.add(spec(temp.path(), 1, SINGLE)).unwrap();
    // The second writer opens the log after the first wrote `Created`.
    b.add(spec(temp.path(), 1, SINGLE)).unwrap();

    a.pause(&run_id(1)).unwrap();
    b.pause(&run_id(1)).unwrap();
    a.cancel(&run_id(1)).unwrap();

    let path = spec(temp.path(), 1, SINGLE).attempt_dir.join(EVENTS_FILE);
    let parsed = bongos_workflow_model::record::parse_log(fs::read(path).unwrap()).unwrap();
    assert!(!parsed.dropped_tail);
    assert_eq!(
        parsed.events,
        vec![
            Event::Created,
            Event::Paused,
            Event::Paused,
            Event::Cancelled
        ]
    );
}
