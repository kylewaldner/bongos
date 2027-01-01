use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use bongos_workflow_model::record::Lifecycle;
use bongos_workflow_model::{Event, Limits};
use tempfile::TempDir;

use crate::process::{self, NodeProcess, OrphanOutcome, ProcessRecord, STOP_GRACE};
use crate::runtime::fake::FakeRunner;
use crate::runtime::{EVENTS_FILE, Runtime};
use crate::runtime_tests::{FAN, SINGLE, item, key, lifecycle, run_id, runtime, spec, wait_until};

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
