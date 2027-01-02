//! Tests of the engine runtime: the run and session limits, Queued, halt with a child that ignores
//! SIGTERM, quit and relaunch as interrupted, and the orphan kill at load. Logs live in temporary
//! directories; real processes are `sh` and `sleep` in their own sessions.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use bongos_project_repo_model::hosted_approvals::unattended_line;
use bongos_workflow_model::record::{CapReached, EndState, Lifecycle, parse_log};
use bongos_workflow_model::{
    Definition, Event, FailureReason, Limits, NodeKey, StopOptions, parse, replay,
};
use serde_json::json;
use tempfile::TempDir;

use crate::gate_policy::{
    BY_POLICY, DEPLOY_NOT_CONFIRMED, FixedGateRules, GateFacts, GateRule, GateRules,
    UNATTENDED_REASON,
};
use crate::process::{self, NodeProcess, OrphanOutcome, ProcessRecord, STOP_GRACE};
use crate::runtime::fake::FakeRunner;
use crate::runtime::{
    EVENTS_FILE, RunBinding, RunSetup, RunSpec, Runtime, RuntimeError, Settlement,
};
use crate::task_link::{
    self, DEPLOY_GATE, DEPLOY_QUESTION, MERGE_GATE, MERGE_QUESTION, REFUSED_GATE, TODO_GATE,
    TODO_MOVED, gate_key,
};
use crate::worktrees::{RunWorktree, TaskCheckout};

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
const CHECKED_FAN: &str = r#"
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

fn run_id(n: u32) -> String {
    format!("01890a5d-ac96-774b-bcce-b302{n:08x}")
}

fn spec(root: &Path, n: u32, text: &str) -> RunSpec {
    RunSpec {
        id: run_id(n),
        definition: definition(text),
        attempt_dir: root.join(format!("runs/{}/attempts/1", run_id(n))),
        loop_bound: 5,
    }
}

fn runtime(runner: FakeRunner) -> Runtime<FakeRunner> {
    Runtime::new(Limits::default(), runner)
}

fn lifecycle(runtime: &Runtime<FakeRunner>, n: u32) -> Lifecycle {
    runtime.state(&run_id(n)).unwrap().lifecycle()
}

fn key(node: &str) -> NodeKey {
    NodeKey::new(node, 1)
}

fn item(node: &str, index: u32) -> NodeKey {
    NodeKey::new(node, 1).in_branch("split", index)
}

/// Waits until `condition` holds, failing after `limit`.
fn wait_until(limit: Duration, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + limit;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out after {limit:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A command that ignores SIGTERM, then writes `ready` and sleeps: only SIGKILL ends it.
fn stubborn_command(ready: &Path) -> Vec<String> {
    vec![
        "sh".to_string(),
        "-c".to_string(),
        "trap '' TERM; : > \"$1\"; exec sleep 60".to_string(),
        "sh".to_string(),
        ready.to_string_lossy().into_owned(),
    ]
}

fn sleeper() -> NodeProcess {
    let mut command = Command::new("sleep");
    command.arg("60");
    NodeProcess::spawn(command, Stdio::null(), Stdio::null(), Stdio::null()).unwrap()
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
fn halt_ends_a_child_that_ignores_sigterm_within_five_seconds() {
    let temp = TempDir::new().unwrap();
    let ready = temp.path().join("ready");
    let mut runner = FakeRunner::new();
    runner.command = Some(stubborn_command(&ready));
    let mut runtime = runtime(runner);
    runtime.add(spec(temp.path(), 1, SINGLE)).unwrap();
    runtime.tick();
    wait_until(Duration::from_secs(5), || ready.exists());

    let record = runtime.runner_mut().processes().next().unwrap().record();
    assert_ne!(record.start_time, 0);
    let state = runtime.state(&run_id(1)).unwrap();
    let running = &state.running[&key("work")];
    assert_eq!(
        (running.pid, running.pid_start_time),
        (record.pid, record.start_time)
    );

    let started = Instant::now();
    runtime.halt(&run_id(1)).unwrap();
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(5), "halt took {elapsed:?}");
    // It ignored SIGTERM, so only SIGKILL after the grace ended it.
    assert!(elapsed >= STOP_GRACE, "halt took {elapsed:?}");
    let runner = runtime.runner_mut();
    assert_eq!(runner.stopped, vec![(run_id(1), key("work"))]);
    assert!(runner.stopped_processes[0].has_exited());
    assert_ne!(process::start_time(record.pid), Some(record.start_time));

    let state = runtime.state(&run_id(1)).unwrap();
    assert_eq!(state.lifecycle(), Lifecycle::Halted);
    // The halted key stays recorded running, so a resume reruns it; nothing else starts.
    assert!(state.running.contains_key(&key("work")));
    runtime.tick();
    assert_eq!(runtime.runner().started.len(), 1);
}

#[test]
fn cancel_stops_processes_and_closes_the_run() {
    let temp = TempDir::new().unwrap();
    let ready = temp.path().join("ready");
    let mut runner = FakeRunner::new();
    runner.command = Some(stubborn_command(&ready));
    let mut runtime = runtime(runner);
    runtime.add(spec(temp.path(), 1, SINGLE)).unwrap();
    runtime.tick();
    wait_until(Duration::from_secs(5), || ready.exists());

    let started = Instant::now();
    runtime.cancel(&run_id(1)).unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(runtime.runner_mut().stopped_processes[0].has_exited());
    assert_eq!(lifecycle(&runtime, 1), Lifecycle::Cancelled);
    assert!(runtime.cancel(&run_id(1)).is_err());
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
fn a_leftover_process_is_killed_only_when_its_start_time_matches() {
    let temp = TempDir::new().unwrap();
    let mut matching = sleeper();
    let mut other = sleeper();
    wait_until(Duration::from_secs(5), || {
        process::start_time(matching.record().pid).is_some()
            && process::start_time(other.record().pid).is_some()
    });
    let matching_record = matching.record();
    let other_record = other.record();
    assert_ne!(matching_record.start_time, 0);

    // The log of a run that crashed with two tries running: one recorded with the live
    // process's start time, one whose pid now belongs to a process started at another time.
    let mut log = Event::Created.to_line();
    log.push_str(
        &Event::NodeStarted {
            key: item("a", 0),
            try_number: 1,
            pid: matching_record.pid,
            pid_start_time: matching_record.start_time,
        }
        .to_line(),
    );
    log.push_str(
        &Event::NodeStarted {
            key: item("b", 1),
            try_number: 1,
            pid: other_record.pid,
            pid_start_time: other_record.start_time + 1,
        }
        .to_line(),
    );
    let run = spec(temp.path(), 1, FAN);
    std::fs::create_dir_all(&run.attempt_dir).unwrap();
    std::fs::write(run.attempt_dir.join(EVENTS_FILE), log).unwrap();

    let mut relaunched = Runtime::new(Limits::default(), FakeRunner::new());
    let orphans = relaunched.load(run).unwrap();
    assert_eq!(
        orphans,
        vec![
            (item("a", 0), OrphanOutcome::Killed),
            (item("b", 1), OrphanOutcome::NotRunning),
        ]
    );
    wait_until(Duration::from_secs(5), || matching.has_exited());
    assert!(
        !other.has_exited(),
        "a different start time is never killed"
    );

    let state = relaunched.state(&run_id(1)).unwrap();
    assert_eq!(state.interrupted.len(), 2);
    relaunched.tick();
    assert!(relaunched.runner().started.is_empty());

    other.stop();
    assert!(other.has_exited());
}

#[test]
fn an_unknown_start_time_is_never_killed() {
    let mut child = sleeper();
    let record = ProcessRecord {
        pid: child.record().pid,
        start_time: 0,
    };
    assert_eq!(process::kill_orphan(record), OrphanOutcome::Unknown);
    assert!(!child.has_exited());
    child.stop();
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
fn a_merge_conflict_fails_the_join_and_starts_nothing_after() {
    let temp = TempDir::new().unwrap();
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    runner.merge_conflicts = true;
    let mut runtime = runtime(runner);
    runtime.add(spec(temp.path(), 1, FAN)).unwrap();
    for _ in 0..5 {
        runtime.tick();
    }

    let state = runtime.state(&run_id(1)).unwrap();
    let (end, failure) = state.ended.clone().unwrap();
    assert_eq!(end, EndState::Failed);
    let failure = failure.unwrap();
    assert_eq!(failure.reason, FailureReason::MergeConflict);
    assert_eq!(failure.node, Some(key("gather")));
    // The first conflict stopped the step: no other merge was tried and the join never ran.
    let runner = runtime.runner();
    assert_eq!(runner.merges.len(), 1);
    let started: Vec<&str> = runner
        .started
        .iter()
        .map(|(_, key)| key.node.as_str())
        .collect();
    assert_eq!(started, vec!["split", "a", "b", "c"]);
    // The conflict is recorded as a failed try of the join's key, with no process.
    let finish = state.last_finish(&key("gather")).unwrap();
    assert_eq!(
        finish.failure.as_ref().unwrap().reason,
        FailureReason::MergeConflict
    );
    assert!(finish.had_start);
    assert!(state.running.is_empty());
}

#[test]
fn a_merge_conflict_keeps_the_branches_merged_before_it() {
    let temp = TempDir::new().unwrap();
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    runner.merge_conflicts = true;
    runner.clean_merges = 1;
    let mut runtime = runtime(runner);
    runtime.add(spec(temp.path(), 1, FAN)).unwrap();
    for _ in 0..5 {
        runtime.tick();
    }

    let state = runtime.state(&run_id(1)).unwrap();
    let (end, failure) = state.ended.unwrap();
    assert_eq!(end, EndState::Failed);
    assert_eq!(failure.unwrap().reason, FailureReason::MergeConflict);
    // The first branch was merged into the run branch before the second conflicted, and the log
    // says so; the conflict stopped the third merge.
    let merged: Vec<_> = runtime
        .events(&run_id(1))
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            Event::BranchMerged { join, branch, .. } => Some((join.clone(), branch.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].0, "gather");
    assert_eq!(runtime.runner().merges.len(), 2);
    assert_eq!(merged[0].1, runtime.runner().merges[0].2);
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

/// A leader that exits on SIGTERM after starting a child that ignores it and stays in the group;
/// the child's pid is written to `$1`.
fn leader_leaving_a_child(pid_file: &Path) -> Command {
    let mut command = Command::new("sh");
    command.args([
        "-c",
        "(trap '' TERM; exec sleep 60) & echo $! > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; wait",
        "sh",
    ]);
    command.arg(pid_file);
    command
}

fn spawn_leader_leaving_a_child(temp: &TempDir) -> (NodeProcess, u32) {
    let pid_file = temp.path().join("child");
    let leader = NodeProcess::spawn(
        leader_leaving_a_child(&pid_file),
        Stdio::null(),
        Stdio::null(),
        Stdio::null(),
    )
    .unwrap();
    wait_until(Duration::from_secs(5), || pid_file.exists());
    let child: u32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    wait_until(Duration::from_secs(5), || {
        process::start_time(leader.record().pid).is_some()
    });
    (leader, child)
}

#[test]
fn stop_kills_a_child_left_in_the_group_when_the_leader_exits_on_sigterm() {
    let temp = TempDir::new().unwrap();
    let (mut leader, child) = spawn_leader_leaving_a_child(&temp);
    let group = leader.record().pid;
    assert!(process::group_alive(group));
    assert!(process::start_time(child).is_some());

    let started = Instant::now();
    leader.stop();
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(5), "stop took {elapsed:?}");
    // The child ignored SIGTERM, so it lived through the grace and only SIGKILL ended it.
    assert!(elapsed >= STOP_GRACE, "stop took {elapsed:?}");
    assert!(leader.has_exited());
    assert!(!process::group_alive(group), "the child outlived the stop");
}

#[test]
fn an_orphan_group_is_killed_even_when_its_leader_exits_on_sigterm() {
    let temp = TempDir::new().unwrap();
    let (mut leader, _child) = spawn_leader_leaving_a_child(&temp);
    let mut sleeping = sleeper();
    wait_until(Duration::from_secs(5), || {
        process::start_time(sleeping.record().pid).is_some()
    });
    let records = [leader.record(), sleeping.record()];

    let started = Instant::now();
    let outcomes = process::kill_orphans(&records);
    let elapsed = started.elapsed();
    assert_eq!(outcomes, vec![OrphanOutcome::Killed, OrphanOutcome::Killed]);
    // Both share one grace period.
    assert!(elapsed < Duration::from_secs(5), "took {elapsed:?}");
    assert!(!process::group_alive(records[0].pid));
    assert!(!process::group_alive(records[1].pid));
    assert!(leader.has_exited());
    assert!(sleeping.has_exited());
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

fn held_nodes(runtime: &Runtime<FakeRunner>) -> Vec<String> {
    let state = runtime.state(&run_id(1)).unwrap();
    state.held.keys().map(|key| key.node.clone()).collect()
}

#[test]
fn checks_without_a_verdict_in_two_branches_hold_the_run_one_at_a_time() {
    let temp = TempDir::new().unwrap();
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    runner
        .script("lint", check_result("no_verdict"))
        .script("test", check_result("no_verdict"));
    let mut runtime = runtime(runner);
    runtime.add(spec(temp.path(), 1, CHECKED_FAN)).unwrap();
    for _ in 0..5 {
        runtime.tick();
    }
    // Both checks came up without a verdict; the run is held on the first.
    assert_eq!(held_nodes(&runtime), ["lint"]);
    assert_eq!(runtime.state(&run_id(1)).unwrap().ended, None);
    assert_eq!(
        runtime.runner().started.len(),
        3,
        "a held run starts nothing"
    );

    // A resume reruns only the held check; the other's recorded result then holds the run.
    runtime.runner_mut().script("lint", check_result("pass"));
    assert_eq!(runtime.resume(&run_id(1)).unwrap().len(), 1);
    for _ in 0..5 {
        runtime.tick();
    }
    assert_eq!(held_nodes(&runtime), ["test"]);
    assert_eq!(runtime.runner().started.len(), 4);

    runtime.runner_mut().script("test", check_result("pass"));
    assert_eq!(runtime.resume(&run_id(1)).unwrap().len(), 1);
    for _ in 0..5 {
        runtime.tick();
    }
    let state = runtime.state(&run_id(1)).unwrap();
    assert_eq!(state.ended, Some((EndState::Succeeded, None)));
    assert!(state.held.is_empty());
    let started: Vec<&str> = runtime
        .runner()
        .started
        .iter()
        .map(|(_, key)| key.node.as_str())
        .collect();
    assert_eq!(started, ["split", "lint", "test", "lint", "test", "gather"]);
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

fn capped(cap: Option<f64>) -> Limits {
    Limits {
        run_max_cost_usd: cap,
        ..Limits::default()
    }
}

/// A fan run with `a`, `b` and `c` all in flight, under `cap`.
fn fan_in_flight(temp: &TempDir, cap: Option<f64>, runner: FakeRunner) -> Runtime<FakeRunner> {
    let mut runtime = Runtime::new(capped(cap), runner);
    runtime.add(spec(temp.path(), 1, FAN)).unwrap();
    runtime.tick();
    runtime.runner_mut().release_all();
    runtime.tick();
    assert_eq!(runtime.runner().in_flight().len(), 3);
    runtime
}

fn cap_events(runtime: &Runtime<FakeRunner>) -> Vec<Event> {
    runtime
        .events(&run_id(1))
        .unwrap()
        .iter()
        .filter(|event| matches!(event, Event::CapReached { .. } | Event::Halted))
        .cloned()
        .collect()
}

#[test]
fn a_run_crossing_the_cost_cap_halts_naming_the_node_and_stops_its_sibling() {
    let temp = TempDir::new().unwrap();
    let mut runner = FakeRunner::new();
    runner.cost("split", 0.25).cost("a", 1.5);
    let mut runtime = fan_in_flight(&temp, Some(1.0), runner);
    // The branches started with what the cap leaves after the split.
    assert_eq!(runtime.runner().budgets[1..], [Some(0.75); 3]);

    runtime.runner_mut().release_node(&run_id(1), "a");
    runtime.tick();
    let state = runtime.state(&run_id(1)).unwrap();
    assert_eq!(lifecycle(&runtime, 1), Lifecycle::Halted);
    let reached = state.cap_reached.clone().unwrap();
    assert_eq!(reached.key.node, "a");
    assert_eq!(reached.reason(), "cost cap of $1.00 reached at node a");
    assert_eq!(reached.cost_usd, 1.75);
    // The siblings were stopped, and stay recorded as running for a resume.
    assert!(runtime.runner().in_flight().is_empty());
    assert_eq!(runtime.runner().stopped.len(), 2);
    assert_eq!(state.running.len(), 2);
    assert!(runtime.in_flight(&run_id(1)).is_empty());
    assert!(!runtime.tick());
}

#[test]
fn resume_is_refused_over_the_cap_until_it_is_raised_then_the_run_finishes() {
    let temp = TempDir::new().unwrap();
    let mut runner = FakeRunner::new();
    runner.cost("a", 1.5);
    let mut runtime = fan_in_flight(&temp, Some(1.0), runner);
    runtime.runner_mut().release_node(&run_id(1), "a");
    runtime.tick();

    let refused = runtime.resume(&run_id(1)).unwrap_err();
    assert_eq!(
        refused,
        RuntimeError::OverCap {
            run: run_id(1),
            cost: 1.5
        }
    );
    assert_eq!(
        refused.to_string(),
        format!(
            "run {} is over its cost cap: raise workflows.run_max_cost_usd above $1.50 first",
            run_id(1)
        )
    );
    assert_eq!(lifecycle(&runtime, 1), Lifecycle::Halted);

    // Raising it to exactly the cost is still over it.
    runtime.set_limits(capped(Some(1.5)));
    assert!(runtime.resume(&run_id(1)).is_err());

    runtime.set_limits(capped(Some(5.0)));
    let keys = runtime.resume(&run_id(1)).unwrap();
    assert_eq!(keys.len(), 2);
    assert_eq!(runtime.state(&run_id(1)).unwrap().cap_reached, None);
    runtime.runner_mut().auto_finish = true;
    for _ in 0..10 {
        runtime.tick();
    }
    assert_eq!(
        lifecycle(&runtime, 1),
        Lifecycle::Ended(EndState::Succeeded)
    );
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
fn two_tries_finishing_in_one_tick_halt_the_run_once() {
    let temp = TempDir::new().unwrap();
    let mut runner = FakeRunner::new();
    runner.cost("a", 0.75).cost("b", 0.75);
    let mut runtime = fan_in_flight(&temp, Some(1.0), runner);
    runtime.runner_mut().release_node(&run_id(1), "a");
    runtime.runner_mut().release_node(&run_id(1), "b");
    runtime.tick();
    let events = cap_events(&runtime);
    assert_eq!(events.len(), 2);
    assert!(matches!(&events[0], Event::CapReached { key, cost_usd, .. }
        if key.node == "b" && *cost_usd == 1.5));
    assert_eq!(events[1], Event::Halted);
    runtime.tick();
    assert_eq!(cap_events(&runtime).len(), 2);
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
fn rerun_is_refused_over_the_cap() {
    let temp = TempDir::new().unwrap();
    let mut runner = FakeRunner::new();
    runner.cost("a", 1.5);
    let mut runtime = fan_in_flight(&temp, Some(1.0), runner);
    runtime.runner_mut().release_node(&run_id(1), "a");
    runtime.tick();
    let key = runtime.state(&run_id(1)).unwrap().finished[0].key.clone();
    assert_eq!(
        runtime.rerun(&run_id(1), key).unwrap_err(),
        RuntimeError::OverCap {
            run: run_id(1),
            cost: 1.5
        }
    );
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

// The run-end gates under unattended approvals: a run held at its succeeded end is settled with
// the wait the engine would open, and the run's project switched on (or not) through the gate
// source.

const UNATTENDED_AT: &str = "0123456789abcdef0123";

fn end_facts() -> GateFacts {
    GateFacts {
        workflow: "single".to_string(),
        layer: "project".to_string(),
        definition_hash: "hash-of-the-attempt".to_string(),
        repository: None,
    }
}

fn end_binding(root: &Path) -> RunBinding {
    RunBinding {
        workflow: "single".to_string(),
        task_id: "task-1".to_string(),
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
            slug: "task".to_string(),
            worktree: Some(root.to_path_buf()),
            branch: Some("task".to_string()),
        },
        inputs: Vec::new(),
        setup: RunSetup {
            gate: Some(end_facts()),
            ..RunSetup::default()
        },
    }
}

/// A runtime holding run 1 of `SINGLE` at its succeeded end, its gate rules from `source`.
fn held_at_end(root: &Path, source: &FixedGateRules) -> Runtime<FakeRunner> {
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    let mut runtime = runtime(runner);
    runtime.hold_success(true);
    runtime.set_gate_rules(Box::new(source.clone()));
    runtime.add(spec(root, 1, SINGLE)).unwrap();
    runtime.bind(&run_id(1), end_binding(root));
    let mut settling = Vec::new();
    for _ in 0..4 {
        runtime.tick();
        settling.extend(runtime.take_settling());
    }
    assert_eq!(settling, [run_id(1)], "held at its end");
    runtime
}

fn unattended_source(rules: GateRules) -> FixedGateRules {
    let source = FixedGateRules::new(rules);
    source.set_unattended(Some(UNATTENDED_AT));
    source
}

fn wait(gate: &str, question: &str) -> Settlement {
    Settlement::Wait {
        key: gate_key(gate),
        question: question.to_string(),
    }
}

fn run_end_gates() -> [(&'static str, &'static str); 4] {
    [
        (MERGE_GATE, MERGE_QUESTION),
        (TODO_GATE, TODO_MOVED),
        (DEPLOY_GATE, DEPLOY_QUESTION),
        (REFUSED_GATE, "login cannot ship before api is Done"),
    ]
}

fn end_log(root: &Path) -> Vec<Event> {
    parse_log(fs::read(end_log_path(root)).unwrap())
        .unwrap()
        .events
}

fn end_log_path(root: &Path) -> std::path::PathBuf {
    spec(root, 1, SINGLE).attempt_dir.join(EVENTS_FILE)
}

#[test]
fn unattended_closes_the_merge_and_todo_gates_in_one_write_and_offers_the_end_again() {
    for (gate, question) in [(MERGE_GATE, MERGE_QUESTION), (TODO_GATE, TODO_MOVED)] {
        let temp = TempDir::new().unwrap();
        let source = unattended_source(GateRules::Read(Vec::new()));
        let mut runtime = held_at_end(temp.path(), &source);
        let before = runtime.events(&run_id(1)).unwrap().len();
        runtime.settle(&run_id(1), wait(gate, question)).unwrap();

        let events = runtime.events(&run_id(1)).unwrap()[before..].to_vec();
        assert_eq!(events.len(), 3, "{gate}: {events:?}");
        assert!(matches!(&events[0], Event::GateOpened { key, .. } if *key == gate_key(gate)));
        assert!(matches!(
            &events[1],
            Event::GateClosed { key, by, comment, .. }
                if *key == gate_key(gate)
                    && by == BY_POLICY
                    && comment.as_deref() == Some(unattended_line(UNATTENDED_AT).as_str())
        ));
        let state = runtime.state(&run_id(1)).unwrap();
        assert!(state.open_gates.is_empty(), "{gate}");
        assert!(task_link::approved(&state, gate), "{gate}");
        assert_eq!(state.decisions.len(), 1, "{gate}");
        let decision = &state.decisions[0];
        assert_eq!(decision.key, gate_key(gate));
        assert_eq!(decision.decision.question, question);
        assert_eq!(decision.decision.default, "approve");
        assert_eq!(decision.decision.why, UNATTENDED_REASON);
        // One write: the log replays to the same state.
        assert_eq!(replay(&end_log(temp.path())), state, "{gate}");

        // The scheduler offers the end again, as after a person's approval.
        let mut settling = Vec::new();
        for _ in 0..3 {
            runtime.tick();
            settling.extend(runtime.take_settling());
        }
        assert_eq!(settling, [run_id(1)], "{gate}");
        assert!(runtime.state(&run_id(1)).unwrap().ended.is_none());
    }
}

#[test]
fn unattended_ends_the_run_failed_instead_of_opening_refused_or_deploy() {
    let refusal = "login cannot ship before api is Done";
    for (gate, question, reason, detail) in [
        (
            REFUSED_GATE,
            refusal,
            FailureReason::UnfinishedWork,
            refusal,
        ),
        (
            DEPLOY_GATE,
            DEPLOY_QUESTION,
            FailureReason::ClaimNotVerified,
            DEPLOY_NOT_CONFIRMED,
        ),
    ] {
        let temp = TempDir::new().unwrap();
        let source = unattended_source(GateRules::Read(Vec::new()));
        let mut runtime = held_at_end(temp.path(), &source);
        runtime.settle(&run_id(1), wait(gate, question)).unwrap();
        let state = runtime.state(&run_id(1)).unwrap();
        assert!(state.open_gates.is_empty(), "{gate}");
        assert!(state.closed_gates.is_empty(), "{gate}");
        assert!(state.decisions.is_empty(), "{gate}");
        let (end, failure) = state.ended.clone().unwrap();
        assert_eq!(end, EndState::Failed, "{gate}");
        let failure = failure.unwrap();
        assert_eq!(failure.reason, reason, "{gate}");
        assert_eq!(failure.detail, detail, "{gate}");
        runtime.tick();
        assert!(
            runtime.take_settling().is_empty(),
            "{gate}: never settled again"
        );
    }
}

#[test]
fn unattended_off_or_unread_rules_leave_every_run_end_gate_asking() {
    let off = FixedGateRules::new(GateRules::Read(Vec::new()));
    for (name, source) in [
        ("nothing set", off),
        (
            "unread",
            unattended_source(GateRules::Unread("broken".to_string())),
        ),
        ("off", unattended_source(GateRules::Off)),
    ] {
        for (gate, question) in run_end_gates() {
            let temp = TempDir::new().unwrap();
            let mut runtime = held_at_end(temp.path(), &source);
            runtime.settle(&run_id(1), wait(gate, question)).unwrap();
            let state = runtime.state(&run_id(1)).unwrap();
            assert_eq!(
                state.open_gates.get(&gate_key(gate)).map(String::as_str),
                Some(question),
                "{name} {gate}"
            );
            assert!(state.closed_gates.is_empty(), "{name} {gate}");
            assert!(state.decisions.is_empty(), "{name} {gate}");
            assert!(state.ended.is_none(), "{name} {gate}");
        }
    }
}

#[test]
fn an_ask_rule_naming_a_run_end_gate_keeps_it_asking_with_unattended_on() {
    for (gate, question) in run_end_gates() {
        let rule = GateRule {
            workflow: "single".to_string(),
            layer: "project".to_string(),
            hash: "hash-of-the-attempt".to_string(),
            node: gate.to_string(),
            repository: None,
            ask: true,
        };
        let temp = TempDir::new().unwrap();
        let source = unattended_source(GateRules::Read(vec![rule]));
        let mut runtime = held_at_end(temp.path(), &source);
        runtime.settle(&run_id(1), wait(gate, question)).unwrap();
        let state = runtime.state(&run_id(1)).unwrap();
        assert!(state.open_gates.contains_key(&gate_key(gate)), "{gate}");
        assert!(state.decisions.is_empty(), "{gate}");
        assert!(state.ended.is_none(), "{gate}");
    }
}

#[test]
fn a_log_cut_after_an_unattended_run_end_open_replays_as_a_gate_that_asks() {
    let temp = TempDir::new().unwrap();
    let source = unattended_source(GateRules::Read(Vec::new()));
    {
        let mut runtime = held_at_end(temp.path(), &source);
        runtime
            .settle(&run_id(1), wait(MERGE_GATE, MERGE_QUESTION))
            .unwrap();
        runtime.quit();
    }
    // Cut the log inside the close, as a write torn by a crash would leave it.
    let path = end_log_path(temp.path());
    let text = fs::read_to_string(&path).unwrap();
    let close = text.rfind("GateClosed").unwrap();
    let line_start = text[..close].rfind('\n').map_or(0, |at| at + 1);
    let line_len = text[line_start..].find('\n').unwrap();
    fs::write(&path, &text[..line_start + line_len / 2]).unwrap();
    assert!(matches!(
        end_log(temp.path()).last(),
        Some(Event::GateOpened { .. })
    ));

    let mut relaunched = runtime(FakeRunner::new());
    relaunched.hold_success(true);
    relaunched.set_gate_rules(Box::new(source));
    relaunched.load(spec(temp.path(), 1, SINGLE)).unwrap();
    relaunched.bind(&run_id(1), end_binding(temp.path()));
    relaunched.tick();
    relaunched.tick();
    let state = relaunched.state(&run_id(1)).unwrap();
    assert_eq!(
        state
            .open_gates
            .get(&gate_key(MERGE_GATE))
            .map(String::as_str),
        Some(MERGE_QUESTION)
    );
    assert!(state.closed_gates.is_empty());
    assert!(state.decisions.is_empty());
    // Nothing settles it while the gate is open: it waits on a person.
    assert!(
        relaunched
            .settle(&run_id(1), wait(MERGE_GATE, MERGE_QUESTION))
            .is_err()
    );
}

#[test]
fn typed_key_errors_render_the_fan_key_as_before() {
    use crate::lifecycle::Refusal;
    let fan = item("review", 2);
    assert_eq!(fan.to_string(), "review[split=2]#1");
    let tried = RuntimeError::NoTryRunning("r".to_string(), fan.clone());
    assert_eq!(
        tried.to_string(),
        "run r has no try of review[split=2]#1 in flight"
    );
    let asked = RuntimeError::NoQuestion("r".to_string(), fan.clone());
    assert_eq!(
        asked.to_string(),
        "run r has no question held at review[split=2]#1"
    );
    let blocked = RuntimeError::NotBlocked("r".to_string(), fan);
    assert_eq!(
        blocked.to_string(),
        "run r has no blocked step review[split=2]#1"
    );
    assert_eq!(
        Refusal::from(asked).message,
        "Run r has no question waiting at review[split=2]#1."
    );
    assert_eq!(
        Refusal::from(blocked).message,
        "Run r has no step blocked at review[split=2]#1."
    );
    assert_eq!(
        Refusal::from(tried).message,
        "run r has no try of review[split=2]#1 in flight"
    );
}

#[test]
fn wait_errors_name_the_key_or_the_run() {
    let at = Some(item("review", 2));
    for error in [
        RuntimeError::NotWaiting("r".to_string(), at.clone()),
        RuntimeError::NoWaitHeld("r".to_string(), at),
    ] {
        assert_eq!(
            error.to_string(),
            "run r has no environment wait at review[split=2]#1"
        );
    }
    for error in [
        RuntimeError::NotWaiting("r".to_string(), None),
        RuntimeError::NoWaitHeld("r".to_string(), None),
    ] {
        assert_eq!(
            error.to_string(),
            "run r has no environment wait of the run"
        );
    }
}

#[test]
fn no_prereq_wait_names_the_run_and_the_key() {
    assert_eq!(
        RuntimeError::NoPrereqWait("r".to_string(), item("review", 2)).to_string(),
        "run r has no environment wait at review[split=2]#1"
    );
}

const GIVES_BACK: &str = r#"
schema = 1
name = "givesback"
start = "work"

[nodes.work]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "later" }]

[ends.done]
kind = "success"

[ends.later]
kind = "give_back"
reason = "no hosted job is free"
"#;

// A run outside a hosted job has no placement to cancel it, so reaching a give back end ends it.
#[test]
fn a_local_run_reaching_a_give_back_end_ends_failed_with_the_given_back_note() {
    let temp = TempDir::new().unwrap();
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    runner.script("work", json!({ "summary": "done" }));
    let mut runtime = runtime(runner);
    runtime.add(spec(temp.path(), 1, GIVES_BACK)).unwrap();
    runtime.tick();
    runtime.tick();
    runtime.tick();
    let ended = runtime
        .events(&run_id(1))
        .unwrap()
        .iter()
        .filter(|event| matches!(event, Event::Ended { .. }))
        .count();
    assert_eq!(ended, 1, "the run ends once and stays ended");
    let state = runtime.state(&run_id(1)).unwrap();
    let (end, failure) = state.ended.expect("the run ended");
    assert_eq!(end, EndState::Failed);
    assert_eq!(
        failure.unwrap().detail,
        "given back (given-back): later: no hosted job is free"
    );
    assert_eq!(
        runtime.given_back(&run_id(1)),
        None,
        "nothing is left to read"
    );
}

// A hosted job with no fan placement seam still reads the give-back and cancels the run: the
// record stays and nothing ends the run until that cancel.
#[test]
fn a_hosted_run_without_a_placement_keeps_its_give_back_until_the_cancel() {
    let temp = TempDir::new().unwrap();
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    runner.script("work", json!({ "summary": "done" }));
    let mut runtime = runtime(runner);
    runtime.set_give_back_consumer(true);
    runtime.add(spec(temp.path(), 1, GIVES_BACK)).unwrap();
    runtime.tick();
    runtime.tick();
    runtime.tick();
    let ends = |runtime: &Runtime<FakeRunner>| {
        runtime
            .events(&run_id(1))
            .unwrap()
            .iter()
            .filter(|event| matches!(event, Event::Ended { .. }))
            .count()
    };
    assert_eq!(ends(&runtime), 0, "no end is written before the cancel");
    assert!(!runtime.state(&run_id(1)).unwrap().is_over());
    let given = runtime
        .given_back(&run_id(1))
        .cloned()
        .expect("the record stays");
    assert_eq!(given.class, "given-back");
    assert_eq!(given.reason, "later: no hosted job is free");
    runtime.cancel(&run_id(1)).unwrap();
    assert_eq!(ends(&runtime), 1, "the cancel ends the run once");
    let (end, failure) = runtime.state(&run_id(1)).unwrap().ended.expect("ended");
    assert_eq!(end, EndState::Failed);
    assert_eq!(
        failure.unwrap().detail,
        "given back (given-back): later: no hosted job is free"
    );
    assert_eq!(runtime.given_back(&run_id(1)), None);
}

fn finished_with_refusals(node: &str, try_number: u32, refusals: &[&str]) -> Event {
    Event::NodeFinished {
        key: key(node),
        try_number,
        result: Some(json!({})),
        failure: None,
        cost_usd: 0.0,
        turns: None,
        elapsed_ms: 0,
        session_id: None,
        confinement_refusals: refusals.iter().map(ToString::to_string).collect(),
        tokens: None,
        stop: StopOptions::default(),
    }
}

/// A try that recovered from refused calls, then blocked for another reason, names the refused
/// calls in its stop line; a denial failure already in the stop's label is not repeated.
#[test]
fn stop_line_names_recovered_refusals() {
    use crate::runtime::{recovered_refusals, refused_suffix};
    let events = vec![
        finished_with_refusals(
            "work",
            1,
            &["permission denied, recovered: Bash: rm -rf old"],
        ),
        finished_with_refusals(
            "work",
            2,
            &[
                "write outside the worktree: /etc/x",
                "permission denied, recovered: Bash: git push --force",
            ],
        ),
    ];
    let recovered = recovered_refusals(&events, Some((&key("work"), 2)));
    assert_eq!(recovered, vec!["Bash: git push --force".to_string()]);
    assert_eq!(
        refused_suffix("deletions: work deleted 3 files", None, &recovered),
        " (refused: Bash: git push --force)"
    );
    let denied = bongos_workflow_model::Failure::new(
        FailureReason::PermissionDenied,
        Some(key("work")),
        "Bash: curl evil",
    );
    assert_eq!(
        refused_suffix(
            "permission-no-route: work: \"permission denied: Bash: curl evil\"",
            Some(&denied),
            &[],
        ),
        "",
        "the label already holds the denial"
    );
    assert_eq!(refused_suffix("fix-rounds: work", None, &[]), "");
}

/// A halted run's log line lists every call its agents were refused and recovered from.
#[test]
fn halt_line_names_recovered_refusals() {
    use crate::runtime::halt_line;
    let events = vec![
        finished_with_refusals(
            "work",
            1,
            &["permission denied, recovered: Bash: rm -rf old"],
        ),
        finished_with_refusals(
            "work",
            2,
            &["permission denied, recovered: Bash: rm -rf old"],
        ),
        finished_with_refusals(
            "review",
            1,
            &["permission denied, recovered: Edit: /etc/hosts"],
        ),
    ];
    assert_eq!(
        halt_line("r1", &events),
        "workflows: run r1 halted (refused: Bash: rm -rf old; Edit: /etc/hosts)"
    );
    assert_eq!(
        halt_line("r1", &[finished_with_refusals("work", 1, &[])]),
        "workflows: run r1 halted"
    );
}

/// The value of `BONGOS_JOB_DEADLINE` among `edits`, the last that sets it.
fn job_deadline_in(edits: &[bongos_workflow_model::EnvEdit]) -> Option<String> {
    edits.iter().rev().find_map(|edit| match edit {
        bongos_workflow_model::EnvEdit::Set { name, value } if name == "BONGOS_JOB_DEADLINE" => {
            Some(value.clone())
        }
        _ => None,
    })
}

#[test]
fn a_node_started_in_a_hosted_job_is_handed_the_job_deadline() {
    let temp = TempDir::new().unwrap();
    let mut runtime = runtime(FakeRunner::new());
    runtime.set_job_deadline(Some(1_700_000_000));
    runtime.add(spec(temp.path(), 1, SINGLE)).unwrap();
    runtime.bind(&run_id(1), end_binding(temp.path()));
    runtime.tick();

    let starts = &runtime.runner().start_edits;
    assert_eq!(starts.len(), 1, "{starts:#?}");
    let edits = starts[0]
        .1
        .as_deref()
        .expect("the start had the run's binding");
    assert_eq!(job_deadline_in(edits).as_deref(), Some("1700000000"));
}

#[test]
fn a_node_started_outside_a_hosted_job_has_no_job_deadline() {
    let temp = TempDir::new().unwrap();
    let mut runtime = runtime(FakeRunner::new());
    runtime.add(spec(temp.path(), 1, SINGLE)).unwrap();
    runtime.bind(&run_id(1), end_binding(temp.path()));
    runtime.tick();

    let starts = &runtime.runner().start_edits;
    assert_eq!(starts.len(), 1, "{starts:#?}");
    let edits = starts[0]
        .1
        .as_deref()
        .expect("the start had the run's binding");
    assert_eq!(job_deadline_in(edits), None);
}
