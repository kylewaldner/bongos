//! Tests of the workflow step that runs checks: the real built-in on the fixture scripts, driven by
//! the workflow runtime with a stand-in for the agent runners. Time is the engine's fake clock; real
//! time only bounds how long a test waits for real processes.

use std::collections::BTreeSet;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use bongos_workflow::process::ProcessRecord;
use bongos_workflow::run_view::{Mode, RunData, Snapshot};
use bongos_workflow::runtime::{Finish, RunSpec, Runner, Runtime};
use bongos_workflow::{BuiltinNodes, NodeStatusSources};
use bongos_workflow_model::record::EndState;
use bongos_workflow_model::scheduler::Branch;
use bongos_workflow_model::{Definition, Failure, FailureReason, Limits, NodeKey, RunState, parse};
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::SettingsStore;
use tempfile::TempDir;

use crate::engine_tests::{DRAIN_CHECKS, World, finish, live_keys, set_kill_grace, when_blocked};
use crate::pools::CheckPoolsRegistry;
use crate::pools_tests::{FakeClock, FakePool};
use crate::workflow_node::ChecksNode;

/// A checks node running `suite` (four parts, each needing the `gpu` pool): a pass ends the
/// run, a fail fails it, and no verdict is not routed, so it holds the run.
const VERIFY: &str = r#"
schema = 1
name = "verify"
start = "verify"

[nodes.verify]
kind = "program"
use = "checks"
with = { checks = ["suite"] }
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

/// One agent node.
const AGENT: &str = r#"
schema = 1
name = "agent"
start = "work"

[nodes.work]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

/// Stands in for the agent and program runners: starts are recorded and never finish.
#[derive(Default)]
struct Agents {
    started: Vec<(String, NodeKey)>,
    stopped: Vec<(String, NodeKey)>,
}

impl Runner for Agents {
    fn start(
        &mut self,
        run: &str,
        _: &Definition,
        key: &NodeKey,
        _: u32,
    ) -> Result<ProcessRecord, Failure> {
        self.started.push((run.to_string(), key.clone()));
        Ok(ProcessRecord {
            pid: 0,
            start_time: 0,
        })
    }

    fn poll(&mut self) -> Vec<Finish> {
        Vec::new()
    }

    fn stop(&mut self, tries: &[(String, NodeKey)]) {
        self.stopped.extend(tries.iter().cloned());
    }

    fn merge_branch(&mut self, _: &str, _: &str, _: &Branch) -> Result<String, Failure> {
        Err(Failure::new(
            FailureReason::MergeConflict,
            None,
            "no merges here",
        ))
    }
}

fn run_id(n: u32) -> String {
    format!("01890a5d-ac96-774b-bcce-b302{n:08x}")
}

fn spec(root: &Path, n: u32, text: &str) -> RunSpec {
    RunSpec {
        id: run_id(n),
        definition: parse(text).unwrap(),
        attempt_dir: root.join(format!("runs/{}/attempts/1", run_id(n))),
        loop_bound: 5,
    }
}

fn verify_key() -> NodeKey {
    NodeKey::new("verify", 1)
}

fn limits(sessions: u32) -> Limits {
    Limits {
        max_concurrent_runs: 1,
        max_concurrent_sessions: Some(sessions),
        ..Limits::default()
    }
}

/// A runtime with the checks built-in of `world`'s engine registered, and the folder of its logs.
fn runtime(world: &World, cx: &mut TestAppContext, limits: Limits) -> (Runtime<Agents>, TempDir) {
    let builtins = cx.update(|cx| {
        ChecksNode::register(&world.engine, cx);
        BuiltinNodes::global(cx)
    });
    let mut runtime = Runtime::new(limits, Agents::default());
    runtime.set_builtins(builtins);
    (runtime, TempDir::new().unwrap())
}

fn no_reruns(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content
                    .task_checks
                    .get_or_insert_default()
                    .no_verdict_reruns = Some(0);
            });
        });
    });
}

/// Ticks the runtime and lets the app run until `until` holds, waiting for real processes.
fn drive<R: Runner>(
    cx: &mut TestAppContext,
    runtime: &mut Runtime<R>,
    mut until: impl FnMut(&mut Runtime<R>) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        runtime.tick();
        cx.run_until_parked();
        runtime.tick();
        if until(runtime) {
            return;
        }
        assert!(Instant::now() < deadline, "the runtime never got there");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Lets the app and the parts run for a moment of real time, ticking the runtime.
fn settle<R: Runner>(cx: &mut TestAppContext, runtime: &mut Runtime<R>) {
    for _ in 0..10 {
        runtime.tick();
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn state(runtime: &Runtime<impl Runner>, n: u32) -> RunState {
    runtime.state(&run_id(n)).unwrap()
}

fn engine_idle(world: &World, cx: &mut TestAppContext) -> bool {
    !world
        .engine
        .read_with(cx, |engine, _| engine.is_running(crate::engine_tests::TASK))
}

/// Waits until the engine has no run of the task.
fn wait_idle(world: &World, cx: &mut TestAppContext) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !engine_idle(world, cx) {
        cx.run_until_parked();
        assert!(Instant::now() < deadline, "the checks never ended");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The pid of part `part` of the latest record of `suite`.
fn part_pid(world: &World, part: u32) -> i32 {
    let records = world.records("suite");
    let record = records.last().expect("a record of suite");
    let part = record
        .parts
        .iter()
        .find(|found| found.n == part)
        .expect("the part is recorded");
    part.pid.expect("the part's pid is recorded") as i32
}

/// Whether `pid` is a live process (a zombie counts as gone).
fn alive(pid: i32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().next())
            .is_some_and(|state| state != "Z" && state != "X"),
        Err(_) => false,
    }
}

fn wait_gone(pid: i32) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while alive(pid) {
        assert!(Instant::now() < deadline, "process {pid} is still running");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[gpui::test]
async fn a_held_run_gets_no_command_holds_no_slot_and_resumes_with_its_kept_parts(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let world = World::with_checks(cx, true, FakeClock::automatic(), DRAIN_CHECKS);
    no_reruns(cx);
    let (mut runtime, logs) = runtime(&world, cx, limits(4));
    world.write("no-verdict-at", "3\n");
    runtime.add(spec(logs.path(), 1, VERIFY)).unwrap();

    drive(cx, &mut runtime, |runtime| {
        !state(runtime, 1).held.is_empty()
    });

    // The check gave no verdict at part 3 and nothing routes that: the run is held, not failed.
    let held = state(&runtime, 1);
    let failure = &held.held[&verify_key()];
    assert_eq!(failure.reason, FailureReason::CheckNoVerdict);
    assert_eq!(failure.detail, "suite: undeclared exit code 7");
    assert_eq!(held.ended, None);
    assert_eq!(world.lines("runs"), ["1", "2", "3", "4"]);
    // It gets no command: the log does not grow, nothing starts, and it holds no run slot (the
    // only one), so the next run starts.
    let events = runtime.events(&run_id(1)).unwrap().len();
    runtime.add(spec(logs.path(), 2, AGENT)).unwrap();
    settle(cx, &mut runtime);
    assert_eq!(runtime.events(&run_id(1)).unwrap().len(), events);
    assert!(runtime.in_flight(&run_id(1)).is_empty());
    assert_eq!(
        runtime.runner().started,
        [(run_id(2), NodeKey::new("work", 1))]
    );
    runtime.cancel(&run_id(2)).unwrap();

    // A resume reruns only the held key, from the parts that passed.
    world.forget("no-verdict-at");
    world.forget("runs");
    assert_eq!(runtime.resume(&run_id(1)).unwrap(), [verify_key()]);
    drive(cx, &mut runtime, |runtime| {
        state(runtime, 1).ended.is_some()
    });
    let ended = state(&runtime, 1);
    assert_eq!(ended.ended, Some((EndState::Succeeded, None)));
    assert!(ended.held.is_empty());
    assert_eq!(world.lines("runs"), ["3"], "parts 1, 2 and 4 were kept");
    let result = ended
        .last_finish(&verify_key())
        .unwrap()
        .result
        .clone()
        .unwrap();
    assert_eq!(result["verdict"], "pass");
    assert_eq!(result["failing"], serde_json::json!([]));
    let records = world.records("suite");
    assert_eq!(
        result["evidence"],
        serde_json::json!([records.last().unwrap().id])
    );
}

#[gpui::test]
async fn a_check_running_past_ten_minutes_is_not_cut(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let clock = FakeClock::manual();
    let world = World::with_checks(cx, true, clock.clone(), DRAIN_CHECKS);
    let (mut runtime, logs) = runtime(&world, cx, limits(4));
    world.write("block-at", "1\n");
    let blocked = when_blocked(&world, 1);
    runtime.add(spec(logs.path(), 1, VERIFY)).unwrap();
    drive(cx, &mut runtime, |runtime| {
        !runtime.in_flight(&run_id(1)).is_empty()
    });
    let mut blocked = blocked;
    let deadline = Instant::now() + Duration::from_secs(60);
    while futures::FutureExt::now_or_never(&mut blocked).is_none() {
        cx.run_until_parked();
        assert!(Instant::now() < deadline, "part 1 never started");
        std::thread::sleep(Duration::from_millis(20));
    }

    // Eleven minutes pass on the engine's clock, past the program cap of ten.
    clock.advance(Duration::from_secs(11 * 60));
    settle(cx, &mut runtime);

    let running = state(&runtime, 1);
    assert_eq!(running.finished, []);
    assert!(running.running.contains_key(&verify_key()));
    assert_eq!(runtime.in_flight(&run_id(1)), [verify_key()]);
    assert!(!engine_idle(&world, cx));
    let records = world.records("suite");
    assert!(records[0].parts[0].ended.is_none(), "part 1 still runs");
    let pid = part_pid(&world, 1);
    assert!(alive(pid));
    // The key never went to the agent and program runner.
    assert!(runtime.runner().started.is_empty());

    // A cancel stops it, and the stopped try reports nothing.
    runtime.cancel(&run_id(1)).unwrap();
    wait_idle(&world, cx);
    wait_gone(pid);
    settle(cx, &mut runtime);
    assert_eq!(state(&runtime, 1).finished, []);
}

#[gpui::test]
async fn a_check_key_holds_no_session_slot(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::with_checks(cx, true, FakeClock::automatic(), DRAIN_CHECKS);
    // One session in all, two runs at once.
    let (mut runtime, logs) = runtime(
        &world,
        cx,
        Limits {
            max_concurrent_runs: 2,
            ..limits(1)
        },
    );
    world.write("block-at", "1\n");
    runtime.add(spec(logs.path(), 1, VERIFY)).unwrap();
    runtime.add(spec(logs.path(), 2, AGENT)).unwrap();

    drive(cx, &mut runtime, |runtime| {
        !runtime.in_flight(&run_id(1)).is_empty() && !runtime.runner().started.is_empty()
    });

    // The agent took the only session while the check runs.
    assert_eq!(
        runtime.runner().started,
        [(run_id(2), NodeKey::new("work", 1))]
    );
    assert_eq!(runtime.in_flight(&run_id(1)), [verify_key()]);
    assert_eq!(runtime.sessions_in_flight(), 1);

    runtime.cancel(&run_id(1)).unwrap();
    runtime.cancel(&run_id(2)).unwrap();
    wait_idle(&world, cx);
}

#[gpui::test]
async fn the_run_view_line_shows_the_pool_wait_and_the_part_progress(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let clock = FakeClock::manual();
    let world = World::with_checks(cx, true, clock.clone(), DRAIN_CHECKS);
    let pool = FakePool::new("gpu", 1, clock.clone());
    cx.update(|cx| CheckPoolsRegistry::set(Rc::new(pool.clone()), cx));
    let held = pool.hold("another task", 1);
    let (mut runtime, logs) = runtime(&world, cx, limits(4));
    world.write("block-at", "3\n");
    runtime.add(spec(logs.path(), 1, VERIFY)).unwrap();
    drive(cx, &mut runtime, |_| pool.queued() == 1);

    let line = |runtime: &Runtime<Agents>, cx: &mut TestAppContext| {
        let definition = runtime.definition(&run_id(1)).unwrap().clone();
        let run_state = state(runtime, 1);
        let in_flight = runtime.in_flight(&run_id(1));
        cx.update(|cx| {
            let data = RunData {
                run: run_id(1),
                workflow: "verify".to_string(),
                layer: "profile".to_string(),
                todo: "Backfill".to_string(),
                node_status: NodeStatusSources::running(&definition, &run_id(1), &in_flight, cx),
                definition,
                state: run_state,
                worktree: None,
                attempt_dir: None,
                session_limit: 4,
                unsandboxed: false,
                unattended: None,
                sections: Vec::new(),
            };
            Snapshot::build(&data, None).text(Mode::List)
        })
    };

    // Waiting for the pool, in its line.
    let deadline = Instant::now() + Duration::from_secs(30);
    let text = loop {
        settle(cx, &mut runtime);
        let text = line(&runtime, cx);
        if text.contains("waiting") {
            break text;
        }
        assert!(Instant::now() < deadline, "{text}");
    };
    assert!(
        text.contains("\n    suite: waiting: gpu, place 1, "),
        "{text}"
    );
    assert!(text.contains("sessions 0 of 4"), "{text}");

    // The pool frees; parts 1 and 2 pass and part 3 runs.
    let blocked = when_blocked(&world, 3);
    drop(held);
    drive(cx, &mut runtime, |_| {
        world.root().join("tree/blocked-3").exists()
    });
    drop(blocked);
    let deadline = Instant::now() + Duration::from_secs(30);
    let text = loop {
        clock.advance(Duration::from_secs(2));
        settle(cx, &mut runtime);
        let text = line(&runtime, cx);
        if text.contains("running part 3") {
            break text;
        }
        assert!(Instant::now() < deadline, "{text}");
    };
    assert!(
        text.contains("\n    suite: running part 3 of 4, 2 kept\n"),
        "{text}"
    );

    runtime.cancel(&run_id(1)).unwrap();
    wait_idle(&world, cx);
    let text = line(&runtime, cx);
    assert!(!text.contains("suite: "), "{text}");
}

#[cfg(target_os = "linux")]
#[gpui::test]
async fn a_crash_during_a_part_leaves_the_run_interrupted_and_its_process_killed_at_load(
    cx: &mut TestAppContext,
) {
    use bongos_checks_model::verdict::{NoVerdictReason, Verdict};
    use bongos_workflow_model::Event;

    cx.executor().allow_parking();
    let world = World::with_checks(cx, true, FakeClock::automatic(), DRAIN_CHECKS);
    // The first bongos would otherwise run the killed part again by itself.
    no_reruns(cx);
    let (mut crashed, logs) = runtime(&world, cx, limits(4));
    world.write("block-at", "3\n");
    let blocked = when_blocked(&world, 3);
    crashed.add(spec(logs.path(), 1, VERIFY)).unwrap();
    drive(cx, &mut crashed, |_| {
        world.root().join("tree/blocked-3").exists()
    });
    drop(blocked);
    cx.run_until_parked();
    let pid = part_pid(&world, 3);
    assert!(alive(pid));
    // The crash: this runtime is gone without a quit, and its part keeps running.
    drop(crashed);

    // The relaunched bongos has its own engine and loads the run from its log.
    let engine = world.second_engine(cx);
    let (node, _) = cx.update(|cx| ChecksNode::new(&engine, cx));
    let builtins = BuiltinNodes::default();
    builtins.insert("checks", node);
    let mut loaded = Runtime::new(limits(4), Agents::default());
    loaded.set_builtins(builtins);
    loaded.load(spec(logs.path(), 1, VERIFY)).unwrap();
    cx.run_until_parked();

    let interrupted = state(&loaded, 1);
    assert!(interrupted.interrupted.contains_key(&verify_key()));
    assert!(interrupted.running.is_empty());
    assert!(matches!(
        loaded.events(&run_id(1)).and_then(|events| events.last()),
        Some(Event::Interrupted { keys }) if *keys == [verify_key()]
    ));
    // The part's process is stopped at load, and the run gets no command.
    wait_gone(pid);
    settle(cx, &mut loaded);
    assert!(loaded.in_flight(&run_id(1)).is_empty());
    assert!(loaded.runner().started.is_empty());
    // Parts 1 and 2 finished and stay recorded; part 3 ended by the load's SIGTERM, long before
    // its minute of sleep was over.
    wait_idle(&world, cx);
    let records = world.records("suite");
    let parts: Vec<(u32, Verdict)> = records[0]
        .parts
        .iter()
        .take(3)
        .map(|part| (part.n, part.verdict.clone()))
        .collect();
    assert_eq!(
        parts,
        [
            (1, Verdict::Pass),
            (2, Verdict::Pass),
            (
                3,
                Verdict::NoVerdict(NoVerdictReason::Killed { signal: 15 })
            ),
        ]
    );
}

#[gpui::test]
async fn a_drain_during_a_checks_key_returns_its_run_and_key_and_stops_the_part_keeping_the_rest(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let world = World::with_checks(cx, true, FakeClock::manual(), DRAIN_CHECKS);
    set_kill_grace(cx, 3);
    let (mut runtime, logs) = runtime(&world, cx, limits(4));
    world.write("block-at", "3\n");
    runtime.add(spec(logs.path(), 1, VERIFY)).unwrap();
    drive(cx, &mut runtime, |_| {
        world.root().join("tree/blocked-3").exists()
    });
    cx.run_until_parked();
    let pid = part_pid(&world, 3);

    let drain = world.engine.update(cx, |engine, cx| engine.drain(cx));
    let drained = finish(cx, drain);

    assert_eq!(drained, [(run_id(1), verify_key())]);
    wait_idle(&world, cx);
    wait_gone(pid);
    // Parts 1 and 2 finished and stay in the unfinished record; part 3 was stopped; part 4 never
    // started.
    let records = world.records("suite");
    assert_eq!(records.len(), 1);
    let parts: Vec<(u32, bool)> = records[0]
        .parts
        .iter()
        .map(|part| (part.n, part.verdict.is_pass()))
        .collect();
    assert_eq!(parts, [(1, true), (2, true), (3, false)]);
    assert_eq!(world.lines("runs"), ["1", "2", "3"]);
    assert!(live_keys(&world).is_empty());
    // The key is handed over: the run records no finish for it and it is not held.
    settle(cx, &mut runtime);
    let after = state(&runtime, 1);
    assert_eq!(after.finished, []);
    assert!(after.held.is_empty());
    assert_eq!(runtime.in_flight(&run_id(1)), [verify_key()]);
    runtime.quit();
}

#[cfg(target_os = "linux")]
#[gpui::test]
async fn a_crash_during_a_part_has_its_process_killed_when_the_relaunch_follows_the_project(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let world = World::with_checks(cx, true, FakeClock::automatic(), DRAIN_CHECKS);
    no_reruns(cx);
    let (mut crashed, logs) = runtime(&world, cx, limits(4));
    world.write("block-at", "3\n");
    let blocked = when_blocked(&world, 3);
    crashed.add(spec(logs.path(), 1, VERIFY)).unwrap();
    drive(cx, &mut crashed, |_| {
        world.root().join("tree/blocked-3").exists()
    });
    drop(blocked);
    cx.run_until_parked();
    let pid = part_pid(&world, 3);
    assert!(alive(pid));
    // The crash: the runtime is gone without a quit, and its part keeps running.
    drop(crashed);

    // The relaunched bongos loads no run at all; its engine follows the project's store at
    // load, as the decider does for every open project, and that stops the part.
    let engine = world.second_engine(cx);
    engine.update(cx, |engine, cx| engine.follow_project(&world.repo, cx));
    cx.run_until_parked();
    wait_gone(pid);
    wait_idle(&world, cx);
    let records = world.records("suite");
    assert_eq!(
        records[0].parts[2].verdict,
        bongos_checks_model::verdict::Verdict::NoVerdict(
            bongos_checks_model::verdict::NoVerdictReason::Killed { signal: 15 }
        )
    );
}

#[gpui::test]
async fn an_undrain_starts_the_drained_checks_key_again_with_no_other_event(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let world = World::with_checks(cx, true, FakeClock::manual(), DRAIN_CHECKS);
    set_kill_grace(cx, 3);
    let (mut runtime, logs) = runtime(&world, cx, limits(4));
    world.write("block-at", "3\n");
    runtime.add(spec(logs.path(), 1, VERIFY)).unwrap();
    drive(cx, &mut runtime, |_| {
        world.root().join("tree/blocked-3").exists()
    });
    cx.run_until_parked();
    let drain = world.engine.update(cx, |engine, cx| engine.drain(cx));
    assert_eq!(finish(cx, drain), [(run_id(1), verify_key())]);
    wait_idle(&world, cx);
    settle(cx, &mut runtime);
    // The key waits for the drain to be abandoned: nothing of it runs.
    assert!(engine_idle(&world, cx));
    assert_eq!(runtime.in_flight(&run_id(1)), [verify_key()]);
    world.forget("block-at");
    world.forget("runs");

    // The undrain alone wakes the key: it starts again from the kept parts and passes.
    world.engine.update(cx, |engine, cx| engine.undrain(cx));
    drive(cx, &mut runtime, |runtime| {
        state(runtime, 1).ended.is_some()
    });
    assert_eq!(state(&runtime, 1).ended, Some((EndState::Succeeded, None)));
    assert_eq!(world.lines("runs"), ["3", "4"], "parts 1 and 2 were kept");
    assert!(runtime.runner().started.is_empty());
}

// A checks key in flight whose checks do not run (its try waits in the built-in's worker, here
// because the drain came before the worker took the start) is named by the drain all the same:
// `ChecksDrained` parks it, its waiting try stops, and the runs' drain resolves with no check
// ever started.
#[gpui::test]
async fn a_drain_names_a_waiting_checks_key_which_then_does_not_hold_the_runs_drain(
    cx: &mut TestAppContext,
) {
    use bongos_workflow::NodeStatusSource as _;
    use bongos_workflow_model::Event;

    cx.executor().allow_parking();
    let world = World::with_checks(cx, true, FakeClock::manual(), DRAIN_CHECKS);
    let (node, status) = cx.update(|cx| ChecksNode::new(&world.engine, cx));
    let builtins = BuiltinNodes::default();
    builtins.insert("checks", node);
    let mut runtime = Runtime::new(limits(4), Agents::default());
    runtime.set_builtins(builtins);
    let logs = TempDir::new().unwrap();
    runtime.add(spec(logs.path(), 1, VERIFY)).unwrap();
    runtime.tick();
    assert_eq!(runtime.in_flight(&run_id(1)), [verify_key()]);

    // The engine drains before the worker took the key's start: the try waits in the worker.
    let drain = world.engine.update(cx, |engine, cx| engine.drain(cx));
    cx.run_until_parked();
    let line = |cx: &mut TestAppContext| {
        cx.update(|cx| status.status(&run_id(1), &verify_key(), cx))
            .map(|status| status.line)
    };
    assert_eq!(
        line(cx).as_deref(),
        Some("waiting: checks are moving to another process")
    );
    assert!(engine_idle(&world, cx), "no check of the key runs");
    let mut drain = std::pin::pin!(drain);
    let drained = futures::FutureExt::now_or_never(drain.as_mut()).expect("the drain resolved");
    assert_eq!(drained, [(run_id(1), verify_key())]);

    // The runs' drain waits on the key until the run records it drained, then resolves.
    let mut runs_drained = runtime.drain();
    assert_eq!(runs_drained.try_recv(), Ok(None));
    runtime.checks_drained(&run_id(1), &verify_key()).unwrap();
    assert_eq!(runs_drained.try_recv(), Ok(Some(())));
    assert!(runtime.in_flight(&run_id(1)).is_empty());
    assert!(matches!(
        runtime.events(&run_id(1)).and_then(|events| events.last()),
        Some(Event::ChecksDrained { key }) if *key == verify_key()
    ));
    // Its waiting try stopped: nothing waits and nothing starts, nor is anything reported.
    cx.run_until_parked();
    runtime.tick();
    assert_eq!(line(cx), None);
    assert!(engine_idle(&world, cx));
    assert_eq!(state(&runtime, 1).finished, []);
    assert!(world.lines("runs").is_empty(), "no part ever ran");
}

fn flaky_record(
    id: &str,
    verdicts: Vec<(&str, bongos_checks_model::flaky::TestVerdict)>,
) -> bongos_checks_model::evidence::EvidenceRecord {
    use bongos_checks_model::flaky::{FlakyOutcome, TestOutcome};
    let mut record = crate::test_support::record("t1", "tree1", "tests", id);
    record.verdict = bongos_checks_model::verdict::Verdict::Fail;
    record.flaky = Some(FlakyOutcome {
        pin_commit: "c1".into(),
        tests: verdicts
            .into_iter()
            .map(|(key, verdict)| TestOutcome {
                check: "tests".into(),
                key: key.into(),
                signature: "sig".into(),
                verdict,
            })
            .collect(),
        skipped: None,
    });
    record
}

#[test]
fn the_status_line_carries_the_flaky_note_of_a_check() {
    use bongos_checks_model::flaky::TestVerdict;
    use bongos_checks_model::section::Live;
    let live = std::collections::BTreeMap::from([
        (
            "lint".to_string(),
            Live::Running {
                part: 1,
                of: 2,
                kept: 0,
            },
        ),
        (
            "tests".to_string(),
            Live::Running {
                part: 1,
                of: 2,
                kept: 0,
            },
        ),
    ]);
    let cleared = flaky_record(
        "1",
        vec![(
            "t::a",
            TestVerdict::Known {
                reruns: vec!["r1".into()],
            },
        )],
    );
    let line = crate::workflow_node::status_line(&live, &[cleared]);
    assert!(
        line.contains("tests: running part 1 of 2, 0 kept (pass, 1 flaky (rerun and passed))"),
        "{line}"
    );
    assert!(
        line.contains("lint: running part 1 of 2, 0 kept;"),
        "{line}"
    );
    // A regression blocks accepting, so no note shows; with no record the line is as before.
    let blocked = flaky_record(
        "2",
        vec![("t::a", TestVerdict::Regression { rerun: "r2".into() })],
    );
    let line = crate::workflow_node::status_line(&live, &[blocked]);
    assert!(!line.contains("flaky"), "{line}");
    assert_eq!(
        crate::workflow_node::status_line(&Default::default(), &[]),
        "checks starting"
    );
}

/// A fail of `tests` naming `t::a`, whose reruns judged it known; a run of shard `shard` when
/// given, else a whole run.
fn cleared_record(id: &str, shard: Option<&str>) -> bongos_checks_model::evidence::EvidenceRecord {
    use bongos_checks_model::flaky::TestVerdict;
    let mut record = flaky_record(
        id,
        vec![(
            "t::a",
            TestVerdict::Known {
                reruns: vec!["r1".into()],
            },
        )],
    );
    record.failing = vec!["t::a".to_string()];
    record.variant.params = shard.map(|shard| bongos_checks_model::evidence::Params {
        items: vec![shard.to_string()],
        repeat_index: None,
        tree: None,
        at: None,
        flaky_rerun: false,
    });
    record
}

fn failed_result(id: &str) -> crate::engine::CheckResult {
    crate::engine::CheckResult {
        check: "tests".to_string(),
        verdict: bongos_checks_model::verdict::Verdict::Fail,
        record_id: Some(id.to_string()),
    }
}

#[test]
fn a_cleared_parameterized_node_passes_with_the_note_and_the_cleared_tests() {
    let record = cleared_record("1", Some("7"));
    let cleared = crate::workflow_node::cleared_verdict(&record).expect("cleared");
    assert_eq!(cleared.tests, ["tests: t::a (7)"]);
    let result = crate::workflow_node::node_result(&[failed_result("1")], &[record], &[]);
    assert_eq!(result["verdict"], "pass", "{result}");
    assert_eq!(result["failing"], serde_json::json!([]), "{result}");
    assert_eq!(
        result["summary"], "1 of 1 checks passed; tests: pass, 1 flaky (rerun and passed)",
        "{result}"
    );
    assert_eq!(
        result["cleared"],
        serde_json::json!(["tests: t::a (7)"]),
        "{result}"
    );
}

#[test]
fn an_uncleared_record_or_a_whole_run_without_its_decl_routes_as_before() {
    use bongos_checks_model::flaky::TestVerdict;
    // A whole run is no parameterized clearing, and without its decl the node cannot judge it
    // cleared: the route is unchanged.
    let whole = cleared_record("1", None);
    assert_eq!(crate::workflow_node::cleared_verdict(&whole), None);
    let result = crate::workflow_node::node_result(&[failed_result("1")], &[whole], &[]);
    assert_eq!(result["verdict"], "fail", "{result}");
    assert_eq!(result["failing"], serde_json::json!(["tests"]), "{result}");
    assert_eq!(result["summary"], "0 of 1 checks passed", "{result}");
    assert!(result.get("cleared").is_none(), "{result}");
    // A shard whose reruns did not clear it fails.
    let mut regressed = cleared_record("2", Some("7"));
    regressed.flaky.as_mut().unwrap().tests[0].verdict =
        TestVerdict::Regression { rerun: "r2".into() };
    assert_eq!(crate::workflow_node::cleared_verdict(&regressed), None);
    let result = crate::workflow_node::node_result(&[failed_result("2")], &[regressed], &[]);
    assert_eq!(result["verdict"], "fail", "{result}");
    assert!(result.get("cleared").is_none(), "{result}");
}

fn failed_run(
    id: &str,
    verdicts: Vec<(&str, bongos_checks_model::flaky::TestVerdict)>,
) -> (
    Vec<crate::engine::CheckResult>,
    Vec<bongos_checks_model::evidence::EvidenceRecord>,
) {
    let mut record = flaky_record(id, verdicts);
    record.variant.scope = bongos_checks_model::evidence::Scope::Unscoped;
    record.failing = vec!["t::a".into()];
    let results = vec![crate::engine::CheckResult {
        check: "tests".into(),
        verdict: bongos_checks_model::verdict::Verdict::Fail,
        record_id: Some(id.into()),
    }];
    (results, vec![record])
}

#[test]
fn a_node_whose_only_failure_was_cleared_as_a_flaky_passes() {
    use bongos_checks_model::flaky::TestVerdict;
    // The decl the fixed `node_result` will take is `tests`, unscoped, so the record is whole.
    let decl = toml::from_str::<bongos_checks_model::decl::CheckDecl>(
        "name = \"tests\"\ncommand = [\"t\"]\n",
    )
    .unwrap();
    let (results, records) = failed_run(
        "1",
        vec![(
            "t::a",
            TestVerdict::Known {
                reruns: vec!["r1".into()],
            },
        )],
    );
    let out = crate::workflow_node::node_result(&results, &records, std::slice::from_ref(&decl));
    assert_eq!(out["verdict"], "pass", "{out}");
    assert!(out["summary"].as_str().unwrap().contains("flaky"), "{out}");
    // The whole run's cleared test is listed by its key, as a parameterized run's is.
    assert_eq!(out["cleared"], serde_json::json!(["tests: t::a"]), "{out}");
}

#[test]
fn a_node_still_fails_when_the_flaky_clearing_is_blocked() {
    let decl = toml::from_str::<bongos_checks_model::decl::CheckDecl>(
        "name = \"tests\"\ncommand = [\"t\"]\n",
    )
    .unwrap();
    use bongos_checks_model::flaky::TestVerdict;
    // A regression blocks accepting.
    let (results, records) = failed_run(
        "2",
        vec![("t::a", TestVerdict::Regression { rerun: "r2".into() })],
    );
    let out = crate::workflow_node::node_result(&results, &records, std::slice::from_ref(&decl));
    assert_eq!(out["verdict"], "fail", "{out}");
    assert!(out.get("cleared").is_none(), "{out}");
    // A partly cleared record (a second failing test is not cleared) stays a fail.
    let (results, mut records) = failed_run(
        "3",
        vec![(
            "t::a",
            TestVerdict::Known {
                reruns: vec!["r1".into()],
            },
        )],
    );
    records[0].failing = vec!["t::a".into(), "t::b".into()];
    let out = crate::workflow_node::node_result(&results, &records, std::slice::from_ref(&decl));
    assert_eq!(out["verdict"], "fail", "{out}");
    // A first-time flaky past the cap (not accepted) blocks too.
    let (results, records) = failed_run(
        "4",
        vec![(
            "t::a",
            TestVerdict::NotAccepted {
                why: "past the first-time cap".into(),
            },
        )],
    );
    let out = crate::workflow_node::node_result(&results, &records, std::slice::from_ref(&decl));
    assert_eq!(out["verdict"], "fail", "{out}");
}

#[test]
fn a_node_with_a_plain_failure_fails() {
    let decl = toml::from_str::<bongos_checks_model::decl::CheckDecl>(
        "name = \"tests\"\ncommand = [\"t\"]\n",
    )
    .unwrap();
    let (results, mut records) = failed_run("5", vec![]);
    records[0].flaky = None;
    let out = crate::workflow_node::node_result(&results, &records, std::slice::from_ref(&decl));
    assert_eq!(out["verdict"], "fail", "{out}");
}

/// A failed `tests` record `id` (a whole run) naming `failing`.
fn failing_record(id: &str, failing: &[&str]) -> bongos_checks_model::evidence::EvidenceRecord {
    let mut record = crate::test_support::record("t1", "tree1", "tests", id);
    record.verdict = bongos_checks_model::verdict::Verdict::Fail;
    record.failing = failing.iter().map(ToString::to_string).collect();
    record
}

#[test]
fn failing_tests_read_with_the_slice_of_their_fan_branch() {
    use crate::workflow_node::node_result_in;
    let first = failing_record("1", &["t::a", "t::b"]);
    let second = failing_record("2", &["t::c"]);
    let one = node_result_in(
        &[failed_result("1")],
        &[first],
        &[],
        Some("branch 1 of 'shard'"),
    );
    let two = node_result_in(
        &[failed_result("2")],
        &[second],
        &[],
        Some("branch 2 of 'shard'"),
    );
    assert_eq!(
        one["failing_tests"],
        serde_json::json!([
            "tests: t::a (branch 1 of 'shard')",
            "tests: t::b (branch 1 of 'shard')"
        ]),
        "{one}"
    );
    assert_eq!(one["failing_tests_more"], 0, "{one}");
    assert_eq!(
        two["failing_tests"],
        serde_json::json!(["tests: t::c (branch 2 of 'shard')"]),
        "{two}"
    );
    // The slice comes from the label, else the key's fan branch, else the items.
    let mut branch_key = NodeKey::new("check", 1);
    branch_key.branch = vec![("shard".to_string(), 3)];
    let items = ["x".to_string(), "y".to_string()];
    let slice = |label, key: &NodeKey, items| crate::workflow_node::slice_of(label, key, items);
    assert_eq!(
        slice(Some("branch 3 of 'shard'"), &branch_key, Some(&items[..])).as_deref(),
        Some("branch 3 of 'shard'")
    );
    assert_eq!(
        slice(None, &branch_key, Some(&items[..])).as_deref(),
        Some("branch 3 of 'shard'")
    );
    assert_eq!(
        slice(None, &NodeKey::new("check", 1), Some(&items[..])).as_deref(),
        Some("x, y")
    );
    assert_eq!(slice(None, &NodeKey::new("check", 1), None), None);
}

#[test]
fn failing_tests_read_with_the_with_item_slice() {
    let key = NodeKey::new("check", 1);
    let items = ["billing".to_string()];
    let slice = crate::workflow_node::slice_of(None, &key, Some(&items[..]));
    let record = failing_record("1", &["t::a"]);
    let out = crate::workflow_node::node_result_in(
        &[failed_result("1")],
        &[record],
        &[],
        slice.as_deref(),
    );
    assert_eq!(
        out["failing_tests"],
        serde_json::json!(["tests: t::a (billing)"]),
        "{out}"
    );
}

#[test]
fn failing_tests_are_capped_and_the_rest_counted() {
    let names: Vec<String> = (0..600).map(|n| format!("t::n{n}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let record = failing_record("1", &refs);
    let out = crate::workflow_node::node_result(&[failed_result("1")], &[record], &[]);
    let tests = out["failing_tests"].as_array().unwrap();
    assert_eq!(tests.len(), crate::workflow_node::OUTPUT_TESTS_CAP);
    assert_eq!(tests[0], "tests: t::n0");
    assert_eq!(out["failing_tests_more"], 100, "{out}");
}

#[test]
fn a_passing_node_writes_no_failing_tests_fields() {
    let mut record = failing_record("1", &[]);
    record.verdict = bongos_checks_model::verdict::Verdict::Pass;
    let pass = crate::engine::CheckResult {
        check: "tests".into(),
        verdict: bongos_checks_model::verdict::Verdict::Pass,
        record_id: Some("1".into()),
    };
    let out =
        crate::workflow_node::node_result_in(&[pass], &[record], &[], Some("branch 1 of 's'"));
    assert_eq!(out["verdict"], "pass", "{out}");
    assert!(out.get("failing_tests").is_none(), "{out}");
    assert!(out.get("failing_tests_more").is_none(), "{out}");
}

/// The named sets of the project runs: `verify` is `suite` (three parts, blocking at a part named
/// in `block-at`, failing at one in `fail-at`) then `docs`.
const PROJECT_SETS: [(&str, &str); 1] = [(
    "verify",
    "[[check]]\nname = \"suite\"\nrun = \"checks/part-log\"\nparts = 3\n\n\
     [[check]]\nname = \"docs\"\nrun = \"checks/check-log\"\n",
)];

/// A checks node running the check set `set` of a run without a task; only a pass is routed.
fn project_verify(with: &str) -> String {
    format!(
        r#"
schema = 1
name = "project-verify"
start = "verify"

[nodes.verify]
kind = "program"
use = "checks"
with = {{ {with} }}
routes = [{{ when = {{ verdict = "pass" }}, to = "done" }}]

[ends.done]
kind = "success"
"#
    )
}

fn set_project_runs(cx: &mut TestAppContext, on: bool) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.task_checks.get_or_insert_default().project_runs = Some(on);
            });
        });
    });
}

/// A world whose runs work on no task (`task` is what the runs' task lookup answers), with the
/// project's [`PROJECT_SETS`], `task_checks.project_runs` on and every project run on its tree.
fn project_world(cx: &mut TestAppContext, task: Option<&str>) -> World {
    use crate::project_run_tests::{PROJECT, add_sets, facts};
    let world = World::new(cx, true);
    add_sets(&world, &PROJECT_SETS);
    *world.runs.project_run.borrow_mut() =
        Some(facts(Some(world.tree.clone()), Some(world.tree.clone())));
    *world.runs.task.borrow_mut() = Some(task.map(str::to_string));
    world.open_project_task(PROJECT);
    no_reruns(cx);
    set_project_runs(cx, true);
    world
}

/// Every record of run `n`'s subject, oldest first.
fn subject_records(world: &World, n: u32) -> Vec<bongos_checks_model::evidence::EvidenceRecord> {
    use crate::evidence_store::{scan_records, task_prefix};
    let mut records = world
        .writer()
        .read(|read| scan_records(read, &task_prefix(&subject(n))))
        .unwrap();
    records.sort_by(|a, b| a.id.cmp(&b.id));
    records
}

fn subject(n: u32) -> String {
    crate::subject::run_subject(&run_id(n))
}

fn subject_running(world: &World, cx: &mut TestAppContext, n: u32) -> bool {
    world
        .engine
        .read_with(cx, |engine, _| engine.is_running(&subject(n)))
}

/// Waits until the engine has no run of run `n`'s subject.
fn wait_subject_idle(world: &World, cx: &mut TestAppContext, n: u32) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while subject_running(world, cx, n) {
        cx.run_until_parked();
        assert!(Instant::now() < deadline, "the checks never ended");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn verify_result(runtime: &Runtime<Agents>, n: u32) -> serde_json::Value {
    state(runtime, n)
        .last_finish(&verify_key())
        .unwrap()
        .result
        .clone()
        .unwrap()
}

/// The failure run `n` ended with.
fn end_failure(runtime: &Runtime<Agents>, n: u32) -> Failure {
    match state(runtime, n).ended {
        Some((EndState::Failed, Some(failure))) => failure,
        other => panic!("run {n} ended {other:?}"),
    }
}

#[gpui::test]
async fn a_project_run_node_runs_its_set_to_pass_with_a_result_per_check(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = project_world(cx, None);
    let (mut runtime, logs) = runtime(&world, cx, limits(4));
    runtime
        .add(spec(logs.path(), 1, &project_verify("set = \"verify\"")))
        .unwrap();

    drive(cx, &mut runtime, |runtime| {
        state(runtime, 1).ended.is_some()
    });

    assert_eq!(state(&runtime, 1).ended, Some((EndState::Succeeded, None)));
    let result = verify_result(&runtime, 1);
    assert_eq!(result["verdict"], "pass", "{result}");
    assert_eq!(result["failing"], serde_json::json!([]), "{result}");
    assert_eq!(result["summary"], "2 of 2 checks passed", "{result}");
    let records = subject_records(&world, 1);
    let mut ids: Vec<&str> = records.iter().map(|record| record.id.as_str()).collect();
    let mut evidence: Vec<&str> = result["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap())
        .collect();
    ids.sort();
    evidence.sort();
    assert_eq!(evidence, ids, "one record per check of the set");
    let checks: BTreeSet<&str> = records.iter().map(|record| record.check.as_str()).collect();
    assert_eq!(checks, BTreeSet::from(["docs", "suite"]));
    assert!(
        records
            .iter()
            .all(|record| record.project_run.as_deref() == Some(run_id(1).as_str()))
    );
    assert!(
        world.records("suite").is_empty(),
        "no task record is written"
    );
    assert_eq!(world.lines("runs"), ["1", "2", "3"]);
    assert_eq!(world.lines("order"), ["docs"]);
}

#[gpui::test]
async fn a_failing_check_of_a_project_run_gives_fail_and_an_unrouted_fail_fails_the_run(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let world = project_world(cx, None);
    world.write("fail-at", "2\n");
    let (mut runtime, logs) = runtime(&world, cx, limits(4));
    runtime
        .add(spec(logs.path(), 1, &project_verify("set = \"verify\"")))
        .unwrap();

    drive(cx, &mut runtime, |runtime| {
        state(runtime, 1).ended.is_some()
    });

    let result = verify_result(&runtime, 1);
    assert_eq!(result["verdict"], "fail", "{result}");
    assert_eq!(result["failing"], serde_json::json!(["suite"]), "{result}");
    let failure = end_failure(&runtime, 1);
    assert_eq!(
        failure.reason,
        FailureReason::NoRouteForResult,
        "{failure:?}"
    );
}

#[gpui::test]
async fn a_failing_check_gives_its_captured_output_to_later_nodes(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = project_world(cx, None);
    world.write("fail-at", "2\n");
    let (mut runtime, logs) = runtime(&world, cx, limits(4));
    runtime
        .add(spec(logs.path(), 1, &project_verify("set = \"verify\"")))
        .unwrap();

    drive(cx, &mut runtime, |runtime| {
        state(runtime, 1).ended.is_some()
    });

    let result = verify_result(&runtime, 1);
    let output = result
        .get("failing_output")
        .and_then(|output| output.as_str())
        .unwrap_or_else(|| panic!("no failing_output in {result}"));
    assert!(output.contains("part 2 failed loudly"), "{output}");
    assert!(output.contains("suite"), "names the check: {output}");
    assert!(output.contains("(part-2.log)"), "names the log: {output}");
    assert!(!output.contains('/'), "no unreadable path: {output}");
}

/// A failed `tests` record whose parts 1 (passed) and 2 (failed) have logs in `folder`.
fn record_with_logs(folder: &Path) -> bongos_checks_model::evidence::EvidenceRecord {
    use bongos_checks_model::evidence::{Output, PartRecord};
    use bongos_checks_model::verdict::Verdict;
    let part = |n: u32, verdict: Verdict| PartRecord {
        n,
        verdict,
        reason: None,
        exit: None,
        started: "2026-03-01T10:00:00Z".into(),
        ended: None,
        pid: None,
        pid_start_time: None,
        token: None,
        duration_ms: None,
        summary: None,
        failing: Vec::new(),
    };
    std::fs::write(folder.join("part-1.log"), "part one is fine\n").unwrap();
    std::fs::write(
        folder.join("part-2.log"),
        "padding\nthe real error marker\n",
    )
    .unwrap();
    let mut record = failing_record("1", &[]);
    record.parts = vec![part(1, Verdict::Pass), part(2, Verdict::Fail)];
    record.output = Output::Path(folder.to_string_lossy().into_owned());
    record
}

fn failed_tests_result() -> crate::engine::CheckResult {
    failed_result("1")
}

#[test]
fn failing_output_is_the_tail_of_the_failed_parts_logs_only() {
    let folder = TempDir::new().unwrap();
    let record = record_with_logs(folder.path());
    let out = crate::workflow_node::node_result_in(&[failed_tests_result()], &[record], &[], None);
    let text = out
        .get("failing_output")
        .and_then(|text| text.as_str())
        .unwrap_or_else(|| panic!("no failing_output in {out}"));
    assert!(text.contains("the real error marker"), "{text}");
    assert!(!text.contains("part one is fine"), "{text}");
    assert!(text.contains("tests"), "{text}");
    assert!(text.contains("(part-2.log)"), "{text}");
    assert!(!text.contains(folder.path().to_str().unwrap()), "{text}");
}

#[test]
fn failing_output_is_bounded_and_cut_on_a_char_boundary() {
    let folder = TempDir::new().unwrap();
    let record = record_with_logs(folder.path());
    let big = format!("{}é end marker\n", "é".repeat(100_000));
    std::fs::write(folder.path().join("part-2.log"), big).unwrap();
    let out = crate::workflow_node::node_result_in(&[failed_tests_result()], &[record], &[], None);
    let text = out
        .get("failing_output")
        .and_then(|text| text.as_str())
        .unwrap_or_else(|| panic!("no failing_output in {out}"));
    assert!(text.len() < 20_000, "{}", text.len());
    assert!(text.contains("end marker"), "keeps the tail");
}

#[test]
fn a_passing_node_writes_no_failing_output_fields() {
    let folder = TempDir::new().unwrap();
    let mut record = record_with_logs(folder.path());
    record.verdict = bongos_checks_model::verdict::Verdict::Pass;
    let pass = crate::engine::CheckResult {
        check: "tests".into(),
        verdict: bongos_checks_model::verdict::Verdict::Pass,
        record_id: Some("1".into()),
    };
    let out = crate::workflow_node::node_result_in(&[pass], &[record], &[], None);
    assert_eq!(out["verdict"], "pass", "{out}");
    assert!(out.get("failing_output").is_none(), "{out}");
    assert!(out.get("failing_output_file").is_none(), "{out}");
}

#[test]
fn failing_output_is_copied_into_the_tree_outside_git_status() {
    let folder = TempDir::new().unwrap();
    let tree = TempDir::new().unwrap();
    let record = record_with_logs(folder.path());
    let mut out =
        crate::workflow_node::node_result_in(&[failed_tests_result()], &[record], &[], None);
    crate::workflow_node::save_failing_output(&mut out, tree.path(), &verify_key());
    let file = out
        .get("failing_output_file")
        .and_then(|file| file.as_str())
        .unwrap_or_else(|| panic!("no failing_output_file in {out}"));
    assert!(Path::new(file).starts_with(tree.path()), "{file}");
    let copy = std::fs::read_to_string(file).unwrap();
    assert_eq!(copy, out["failing_output"].as_str().unwrap());
    let parent = Path::new(file).parent().unwrap();
    assert_eq!(
        std::fs::read_to_string(parent.join(".gitignore")).unwrap(),
        "*\n"
    );
}

#[test]
fn failing_output_of_parallel_branches_and_passes_gets_distinct_files() {
    let tree = TempDir::new().unwrap();
    let keys = [
        NodeKey::new("verify", 1).in_branch("plan", 0),
        NodeKey::new("verify", 1).in_branch("plan", 1),
        NodeKey::new("verify", 2).in_branch("plan", 0),
        NodeKey::new("verify", 1),
    ];
    let mut files = Vec::new();
    for (i, key) in keys.iter().enumerate() {
        let mut out =
            serde_json::json!({ "verdict": "fail", "failing_output": format!("text {i}") });
        crate::workflow_node::save_failing_output(&mut out, tree.path(), key);
        files.push(out["failing_output_file"].as_str().unwrap().to_string());
    }
    for (i, file) in files.iter().enumerate() {
        assert_eq!(std::fs::read_to_string(file).unwrap(), format!("text {i}"));
    }
    let mut unique = files.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), keys.len(), "{files:?}");
}

#[test]
fn saving_failing_output_of_a_passing_node_writes_nothing() {
    let tree = TempDir::new().unwrap();
    let mut out = serde_json::json!({ "verdict": "pass" });
    crate::workflow_node::save_failing_output(&mut out, tree.path(), &verify_key());
    assert!(out.get("failing_output_file").is_none(), "{out}");
    assert_eq!(std::fs::read_dir(tree.path()).unwrap().count(), 0);
}

#[gpui::test]
async fn a_missing_set_or_none_named_fails_the_project_run_node(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = project_world(cx, None);
    let (mut runtime, logs) = runtime(&world, cx, limits(4));
    runtime
        .add(spec(logs.path(), 1, &project_verify("set = \"nope\"")))
        .unwrap();
    drive(cx, &mut runtime, |runtime| {
        state(runtime, 1).ended.is_some()
    });
    let failure = end_failure(&runtime, 1);
    assert_eq!(failure.reason, FailureReason::ProgramResultInvalid);
    assert_eq!(failure.detail, "check set 'nope' does not exist");

    runtime
        .add(spec(logs.path(), 2, &project_verify("repeat = 1")))
        .unwrap();
    drive(cx, &mut runtime, |runtime| {
        state(runtime, 2).ended.is_some()
    });
    let failure = end_failure(&runtime, 2);
    assert_eq!(
        failure.detail,
        "a run without a task names its check set in `with.set`"
    );
    assert!(subject_records(&world, 1).is_empty());
    assert!(subject_records(&world, 2).is_empty());
    assert!(world.lines("runs").is_empty(), "no check ran");
}

#[gpui::test]
async fn a_stopped_project_run_try_resumes_from_its_unfinished_record(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = project_world(cx, None);
    world.write("block-at", "2\n");
    let (mut runtime, logs) = runtime(&world, cx, limits(4));
    runtime
        .add(spec(logs.path(), 1, &project_verify("set = \"verify\"")))
        .unwrap();
    drive(cx, &mut runtime, |_| {
        world.root().join("tree/blocked-2").exists()
    });

    // The halt stops the node's checks through the subject; the stopped try reports nothing.
    runtime.halt(&run_id(1)).unwrap();
    wait_subject_idle(&world, cx, 1);
    settle(cx, &mut runtime);
    assert_eq!(state(&runtime, 1).finished, []);
    let records = subject_records(&world, 1);
    assert_eq!(records.len(), 1, "{records:?}");
    let parts: Vec<(u32, bool)> = records[0]
        .parts
        .iter()
        .map(|part| (part.n, part.verdict.is_pass()))
        .collect();
    assert_eq!(
        parts,
        [(1, true), (2, false)],
        "part 1 passed, part 2 stopped"
    );

    world.forget("block-at");
    world.forget("runs");
    assert_eq!(runtime.resume(&run_id(1)).unwrap(), [verify_key()]);
    drive(cx, &mut runtime, |runtime| {
        state(runtime, 1).ended.is_some()
    });
    assert_eq!(state(&runtime, 1).ended, Some((EndState::Succeeded, None)));
    assert_eq!(world.lines("runs"), ["2", "3"], "part 1 was kept");
}

#[cfg(target_os = "linux")]
#[gpui::test]
async fn recover_stops_an_orphan_part_of_a_project_run_record(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = project_world(cx, None);
    world.write("block-at", "2\n");
    let (mut crashed, logs) = runtime(&world, cx, limits(4));
    let text = project_verify("set = \"verify\"");
    crashed.add(spec(logs.path(), 1, &text)).unwrap();
    drive(cx, &mut crashed, |_| {
        world.root().join("tree/blocked-2").exists()
    });
    cx.run_until_parked();
    let records = subject_records(&world, 1);
    let pid = records[0]
        .parts
        .iter()
        .find(|part| part.n == 2)
        .and_then(|part| part.pid)
        .expect("part 2's pid is recorded") as i32;
    assert!(alive(pid));
    // The crash: the runtime is gone without a quit, and its part keeps running.
    drop(crashed);

    // The relaunched bongos loads the run; its recover stops the subject record's part.
    let engine = world.second_engine(cx);
    let (node, _) = cx.update(|cx| ChecksNode::new(&engine, cx));
    let builtins = BuiltinNodes::default();
    builtins.insert("checks", node);
    let mut loaded = Runtime::new(limits(4), Agents::default());
    loaded.set_builtins(builtins);
    loaded.load(spec(logs.path(), 1, &text)).unwrap();
    cx.run_until_parked();

    assert!(state(&loaded, 1).interrupted.contains_key(&verify_key()));
    wait_gone(pid);
    wait_subject_idle(&world, cx, 1);
    let records = subject_records(&world, 1);
    assert_eq!(
        records[0].parts[1].verdict,
        bongos_checks_model::verdict::Verdict::NoVerdict(
            bongos_checks_model::verdict::NoVerdictReason::Killed { signal: 15 }
        )
    );
}

#[gpui::test]
async fn an_empty_task_takes_the_project_run_path(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = project_world(cx, Some(""));
    let (mut runtime, logs) = runtime(&world, cx, limits(4));
    runtime
        .add(spec(logs.path(), 1, &project_verify("set = \"verify\"")))
        .unwrap();

    drive(cx, &mut runtime, |runtime| {
        state(runtime, 1).ended.is_some()
    });

    // Run as the run's subject, never as a task with an empty id (which has no checks).
    assert_eq!(state(&runtime, 1).ended, Some((EndState::Succeeded, None)));
    assert_eq!(verify_result(&runtime, 1)["verdict"], "pass");
    assert_eq!(subject_records(&world, 1).len(), 2);
    let empty = world
        .writer()
        .read(|read| crate::evidence_store::scan_task_records(read, ""))
        .unwrap();
    assert!(empty.iter().all(|record| record.task_id != ""), "{empty:?}");
}

#[gpui::test]
async fn a_task_run_naming_a_set_fails_and_one_without_it_is_unchanged(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::with_checks(cx, true, FakeClock::automatic(), DRAIN_CHECKS);
    no_reruns(cx);
    set_project_runs(cx, true);
    let (mut runtime, logs) = runtime(
        &world,
        cx,
        Limits {
            max_concurrent_runs: 2,
            ..limits(4)
        },
    );
    runtime
        .add(spec(logs.path(), 1, &project_verify("set = \"verify\"")))
        .unwrap();
    runtime.add(spec(logs.path(), 2, VERIFY)).unwrap();

    drive(cx, &mut runtime, |runtime| {
        state(runtime, 1).ended.is_some() && state(runtime, 2).ended.is_some()
    });

    let failure = end_failure(&runtime, 1);
    assert_eq!(failure.detail, "`with.set` is for runs without a task");
    assert_eq!(state(&runtime, 2).ended, Some((EndState::Succeeded, None)));
    assert_eq!(verify_result(&runtime, 2)["verdict"], "pass");
    assert_eq!(world.records("suite").len(), 1, "the task's record");
    assert!(subject_records(&world, 1).is_empty());
}

#[gpui::test]
async fn with_project_runs_off_a_run_without_a_task_gives_no_verdict(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = project_world(cx, None);
    set_project_runs(cx, false);
    let (mut runtime, logs) = runtime(&world, cx, limits(4));
    runtime
        .add(spec(logs.path(), 1, &project_verify("set = \"verify\"")))
        .unwrap();

    drive(cx, &mut runtime, |runtime| {
        !state(runtime, 1).held.is_empty()
    });

    let held = state(&runtime, 1);
    let failure = &held.held[&verify_key()];
    assert_eq!(failure.reason, FailureReason::CheckNoVerdict);
    assert!(
        failure.detail.contains("the run's task is not known"),
        "{failure:?}"
    );
    assert!(subject_records(&world, 1).is_empty());
    assert!(world.lines("runs").is_empty(), "no check ran");
}

#[gpui::test]
async fn a_project_run_node_waits_while_its_subject_has_checks_running(cx: &mut TestAppContext) {
    use crate::engine::RunChecksRequest;
    use bongos_checks_model::evidence::StartedBy;

    cx.executor().allow_parking();
    let world = project_world(cx, None);
    world.write("block-at", "1\n");
    let blocked = when_blocked(&world, 1);
    // Another node's checks of the same run hold the subject.
    let other = NodeKey::new("other", 1);
    let prepared = world
        .engine
        .read_with(cx, |engine, cx| {
            crate::project_run::open(engine, &run_id(1), &other, "verify", cx)
        })
        .unwrap();
    let first = world.engine.update(cx, |engine, cx| {
        engine.run_prepared(
            RunChecksRequest {
                task_id: subject(1),
                checks: None,
                clean: false,
                started_by: StartedBy::Run {
                    run_id: run_id(1),
                    node_key: other.to_string(),
                },
                node: Some((run_id(1), other.clone())),
                params: None,
            },
            prepared,
            cx,
        )
    });
    blocked.await.unwrap();

    let (mut runtime, logs) = runtime(&world, cx, limits(4));
    runtime
        .add(spec(logs.path(), 1, &project_verify("set = \"verify\"")))
        .unwrap();
    settle(cx, &mut runtime);
    // The node waits: it neither ran nor finished.
    assert_eq!(runtime.in_flight(&run_id(1)), [verify_key()]);
    assert_eq!(state(&runtime, 1).finished, []);
    assert_eq!(world.lines("runs"), ["1"]);

    // The first run ends; the waiting node then runs the set and passes.
    assert!(
        world
            .engine
            .update(cx, |engine, _| engine.cancel(&subject(1)))
    );
    world.forget("block-at");
    finish(cx, first);
    drive(cx, &mut runtime, |runtime| {
        state(runtime, 1).ended.is_some()
    });
    assert_eq!(state(&runtime, 1).ended, Some((EndState::Succeeded, None)));
    assert_eq!(verify_result(&runtime, 1)["verdict"], "pass");
}

/// A fan-out over `split`'s `items`, whose branch runs the checks node `verify` with `with`.
fn fan_with(with: &str) -> Definition {
    parse(&format!(
        r#"
schema = 1
name = "fan"
start = "split"

[nodes.split]
kind = "agent"
prompt = "split.md"
output = {{ items = {{ type = "list", of = "text" }}, scope = {{ type = "text" }} }}
routes = [{{ fan_out = {{ over = "items", to = "verify" }} }}]

[nodes.verify]
kind = "program"
use = "checks"
with = {{ {with} }}
routes = [{{ to = "done" }}]

[ends.done]
kind = "success"
"#
    ))
    .unwrap()
}

/// The state after `split` finished with items `a` and `b` and scope `billing`.
fn split_state() -> RunState {
    RunState {
        finished: vec![bongos_workflow_model::record::FinishedNode {
            key: NodeKey::new("split", 1),
            try_number: 1,
            result: Some(serde_json::json!({"items": ["a", "b"], "scope": "billing"})),
            failure: None,
            cost_usd: 0.0,
            turns: None,
            elapsed_ms: 0,
            session_id: None,
            tokens: None,
            stop: Default::default(),
            had_start: true,
        }],
        ..RunState::default()
    }
}

/// Reads the `with` of branch `index` of `verify` in `definition` over `split_state`.
fn read_branch(
    definition: &Definition,
    index: u32,
) -> Result<crate::workflow_node::NodeJob, Failure> {
    let state = split_state();
    let key = NodeKey::new("verify", 1).in_branch("split", index);
    crate::workflow_node::NodeJob::read(&bongos_workflow::BuiltinStart {
        run: "run",
        definition,
        state: &state,
        key: &key,
        try_number: 1,
        binding: None,
        facts: Default::default(),
        permit: Default::default(),
        mode: Default::default(),
        unattended_approvals: false,
    })
}

#[test]
fn a_local_checks_node_renders_node_results_and_the_item_in_its_with() {
    let definition = fan_with(r#"item = "{{item}} {{nodes.split.scope}}""#);
    let job = read_branch(&definition, 1).unwrap();
    assert_eq!(job.items, Some(vec!["b billing".to_string()]));
}

#[test]
fn a_local_checks_node_with_max_minutes_reruns_its_slice_only_before_that_limit() {
    use crate::pools::CheckClock as _;
    // The fan of `fan_with`, its checks node setting `max_minutes = 7`.
    let limited = parse(
        r#"
schema = 1
name = "fan"
start = "split"

[nodes.split]
kind = "agent"
prompt = "split.md"
output = { items = { type = "list", of = "text" } }
routes = [{ fan_out = { over = "items", to = "verify" } }]

[nodes.verify]
kind = "program"
use = "checks"
with = { item = "{{item}}" }
max_minutes = 7
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#,
    )
    .unwrap();
    let clock = FakeClock::manual();
    let start = clock.now();
    let job = read_branch(&limited, 0).unwrap();
    assert_eq!(job.max_minutes, Some(7));
    assert_eq!(
        job.rerun_by(start),
        Some(start + Duration::from_secs(7 * 60))
    );
    // Later on the clock, the limit counts from that try's start.
    clock.advance(Duration::from_secs(60));
    assert_eq!(
        job.rerun_by(clock.now()),
        Some(start + Duration::from_secs(8 * 60))
    );

    // A node without `max_minutes` sets no limit on its reruns.
    let unlimited = fan_with(r#"item = "{{item}}""#);
    let job = read_branch(&unlimited, 0).unwrap();
    assert_eq!(job.max_minutes, None);
    assert_eq!(job.rerun_by(start), None);
}

#[test]
fn a_local_checks_node_fails_on_an_unknown_name_in_its_with() {
    let definition = fan_with(r#"item = "{{nodes.nope.x}}""#);
    let failure = read_branch(&definition, 0).unwrap_err();
    assert_eq!(failure.reason, FailureReason::ProgramResultInvalid);
    assert!(
        failure.detail.contains("`with` cannot be expanded"),
        "{failure:?}"
    );
}

#[test]
fn a_local_checks_node_refuses_a_rendered_value_holding_braces() {
    let definition = fan_with(r#"item = "{{item}}""#);
    let mut state = split_state();
    state.finished[0].result = Some(serde_json::json!({"items": ["{{x}}"], "scope": "s"}));
    let key = NodeKey::new("verify", 1).in_branch("split", 0);
    let failure = crate::workflow_node::NodeJob::read(&bongos_workflow::BuiltinStart {
        run: "run",
        definition: &definition,
        state: &state,
        key: &key,
        try_number: 1,
        binding: None,
        facts: Default::default(),
        permit: Default::default(),
        mode: Default::default(),
        unattended_approvals: false,
    })
    .unwrap_err();
    assert!(failure.detail.contains("holds '{{'"), "{failure:?}");
}

#[test]
fn a_local_checks_node_keeps_the_error_for_an_item_a_key_without_a_fan_out_lacks() {
    let definition = fan_with(r#"item = "{{item}}""#);
    let state = split_state();
    let key = NodeKey::new("verify", 1);
    let failure = crate::workflow_node::NodeJob::read(&bongos_workflow::BuiltinStart {
        run: "run",
        definition: &definition,
        state: &state,
        key: &key,
        try_number: 1,
        binding: None,
        facts: Default::default(),
        permit: Default::default(),
        mode: Default::default(),
        unattended_approvals: false,
    })
    .unwrap_err();
    assert!(
        failure
            .detail
            .contains("`with.item` names the fan-out item, but this key has none"),
        "{failure:?}"
    );
}

#[gpui::test]
async fn a_local_render_and_a_detached_read_of_it_give_the_same_items(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::new(cx, true);
    let definition = fan_with(r#"item = "{{item}} {{nodes.split.scope}}""#);
    let local = read_branch(&definition, 0).unwrap();

    // The hosted path renders the node's `with` with the same renderer before the job is read.
    let state = split_state();
    let key = NodeKey::new("verify", 1).in_branch("split", 0);
    let start = bongos_workflow::BuiltinStart {
        run: "run",
        definition: &definition,
        state: &state,
        key: &key,
        try_number: 1,
        binding: None,
        facts: Default::default(),
        permit: Default::default(),
        mode: Default::default(),
        unattended_approvals: false,
    };
    let with = bongos_workflow::builtin_nodes::render_builtin_with(
        &start,
        &definition.node("verify").unwrap().with,
        Some("a"),
    )
    .unwrap();
    let mut job = crate::workflow_node_detached_tests::job(&world, &world.tree, &[]);
    job.with = with;
    job.item = Some("a".to_string());
    let detached = crate::workflow_node::NodeJob::read_detached(&job).unwrap();
    assert_eq!(detached.items, local.items);
    assert_eq!(local.items, Some(vec!["a billing".to_string()]));
}

/// Limits taking `runs` workflow runs at once.
fn runs_at_once(runs: u32) -> Limits {
    Limits {
        max_concurrent_runs: runs,
        ..limits(4)
    }
}

/// Starts a person's run of `suite` and waits until its first part blocks; every later part 1
/// of `suite` blocks too, until `block-at` is forgotten.
fn block_the_task(world: &World, cx: &mut TestAppContext) -> gpui::Task<crate::engine::RunReport> {
    world.write("block-at", "1\n");
    let run = world.run(cx, world.only(&["suite"]));
    crate::engine_tests::settle_until(cx, "part 1 blocks", || {
        world.tree.join("blocked-1").exists()
    });
    run
}

/// Hands the runtime's starts and stops to the checks node and lets its worker take them.
fn take_messages(cx: &mut TestAppContext, runtime: &mut Runtime<Agents>) {
    runtime.tick();
    cx.run_until_parked();
}

/// How many workflow node tries wait in the engine's queue.
fn waiting_tries(world: &World, cx: &mut TestAppContext) -> usize {
    world
        .engine
        .read_with(cx, |engine, _| engine.table.waiting_tries().count())
}

/// The workflow node whose checks run on the task now.
fn running_node(world: &World, cx: &mut TestAppContext) -> Option<(String, NodeKey)> {
    world.engine.read_with(cx, |engine, _| {
        engine.node_of(crate::engine_tests::TASK).cloned()
    })
}

/// Stops the task's blocked run; the next run of the task then starts and blocks at part 1.
fn end_the_blocked_run(world: &World, cx: &mut TestAppContext) {
    world.forget("blocked-1");
    assert!(
        world
            .engine
            .update(cx, |engine, _| engine.cancel(crate::engine_tests::TASK))
    );
}

#[gpui::test]
async fn tries_behind_a_running_task_start_when_it_ends_oldest_first(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::with_checks(cx, true, FakeClock::automatic(), DRAIN_CHECKS);
    no_reruns(cx);
    let (mut runtime, logs) = runtime(&world, cx, runs_at_once(2));
    let person = block_the_task(&world, cx);
    runtime.add(spec(logs.path(), 1, VERIFY)).unwrap();
    take_messages(cx, &mut runtime);
    assert_eq!(waiting_tries(&world, cx), 1);
    runtime.add(spec(logs.path(), 2, VERIFY)).unwrap();
    take_messages(cx, &mut runtime);
    assert_eq!(waiting_tries(&world, cx), 2);
    assert_eq!(world.lines("runs"), ["1"], "only the person's part ran");

    // The person's run ends: the oldest try starts at once, the other waits behind it.
    end_the_blocked_run(&world, cx);
    finish(cx, person);
    drive(cx, &mut runtime, |_| world.tree.join("blocked-1").exists());
    assert_eq!(running_node(&world, cx), Some((run_id(1), verify_key())));
    assert_eq!(waiting_tries(&world, cx), 1);

    // Its run ends in turn: the second try starts.
    end_the_blocked_run(&world, cx);
    drive(cx, &mut runtime, |_| world.tree.join("blocked-1").exists());
    assert_eq!(running_node(&world, cx), Some((run_id(2), verify_key())));
    assert_eq!(waiting_tries(&world, cx), 0);

    world.forget("block-at");
    end_the_blocked_run(&world, cx);
    wait_idle(&world, cx);
    runtime.quit();
}

#[gpui::test]
async fn a_try_submitted_while_drained_starts_on_undrain(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::with_checks(cx, true, FakeClock::automatic(), DRAIN_CHECKS);
    let (mut runtime, logs) = runtime(&world, cx, limits(4));
    let drain = world.engine.update(cx, |engine, cx| engine.drain(cx));
    assert_eq!(finish(cx, drain), []);

    runtime.add(spec(logs.path(), 1, VERIFY)).unwrap();
    take_messages(cx, &mut runtime);
    assert_eq!(waiting_tries(&world, cx), 1);
    // While drained the try waits: nothing of it runs.
    assert!(engine_idle(&world, cx));
    assert!(world.lines("runs").is_empty());

    world.engine.update(cx, |engine, cx| engine.undrain(cx));
    assert_eq!(running_node(&world, cx), Some((run_id(1), verify_key())));
    assert_eq!(waiting_tries(&world, cx), 0);
    drive(cx, &mut runtime, |runtime| {
        state(runtime, 1).ended.is_some()
    });
    assert_eq!(state(&runtime, 1).ended, Some((EndState::Succeeded, None)));
    assert_eq!(world.lines("runs"), ["1", "2", "3", "4"]);
}

#[gpui::test]
async fn a_stopped_waiting_try_never_starts(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = World::with_checks(cx, true, FakeClock::automatic(), DRAIN_CHECKS);
    let (mut runtime, logs) = runtime(&world, cx, limits(4));
    let person = block_the_task(&world, cx);
    runtime.add(spec(logs.path(), 1, VERIFY)).unwrap();
    take_messages(cx, &mut runtime);
    assert_eq!(waiting_tries(&world, cx), 1);

    // The run is cancelled while its try waits: the try leaves the queue.
    runtime.cancel(&run_id(1)).unwrap();
    take_messages(cx, &mut runtime);
    assert_eq!(waiting_tries(&world, cx), 0);

    // The task's run ends and nothing starts after it.
    world.forget("block-at");
    end_the_blocked_run(&world, cx);
    finish(cx, person);
    assert!(engine_idle(&world, cx));
    assert_eq!(running_node(&world, cx), None);
    assert_eq!(world.lines("runs"), ["1"], "only the person's part ran");
    assert_eq!(state(&runtime, 1).finished, []);
}

#[gpui::test]
async fn a_direct_run_and_a_node_try_waiting_on_one_task_start_in_submission_order(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let world = World::with_checks(cx, true, FakeClock::automatic(), DRAIN_CHECKS);
    no_reruns(cx);
    let (mut runtime, logs) = runtime(&world, cx, limits(4));
    let person = block_the_task(&world, cx);
    // A direct run is submitted first, then the node's try: both wait.
    let direct = world
        .engine
        .update(cx, |engine, cx| engine.submit(world.only(&["suite"]), cx));
    runtime.add(spec(logs.path(), 1, VERIFY)).unwrap();
    take_messages(cx, &mut runtime);
    assert_eq!(waiting_tries(&world, cx), 1);
    assert_eq!(world.lines("runs"), ["1"], "only the person's part ran");

    // The person's run ends: the direct run starts first.
    end_the_blocked_run(&world, cx);
    finish(cx, person);
    drive(cx, &mut runtime, |_| world.tree.join("blocked-1").exists());
    assert!(!engine_idle(&world, cx));
    assert_eq!(running_node(&world, cx), None, "the direct run is running");
    assert_eq!(waiting_tries(&world, cx), 1);

    // Then the node's try.
    end_the_blocked_run(&world, cx);
    assert!(finish(cx, direct).cancelled());
    drive(cx, &mut runtime, |_| world.tree.join("blocked-1").exists());
    assert_eq!(running_node(&world, cx), Some((run_id(1), verify_key())));
    assert_eq!(waiting_tries(&world, cx), 0);

    world.forget("block-at");
    end_the_blocked_run(&world, cx);
    wait_idle(&world, cx);
    runtime.quit();
}

/// A job of no project, in `tree`, whose environment edits are `edits`.
fn env_job(
    tree: &Path,
    edits: &[(&str, &str)],
) -> bongos_workflow::builtin_nodes::DetachedBuiltinJob {
    bongos_workflow::builtin_nodes::DetachedBuiltinJob {
        node: "verify".to_string(),
        label: "branch 1 of 'verify'".to_string(),
        item: None,
        with: toml::Table::new(),
        tree: tree.to_path_buf(),
        scratch: tree.join("scratch"),
        run: None,
        task: None,
        repo: None,
        base_branch: None,
        project: None,
        code_repository: tree.to_path_buf(),
        frozen: None,
        deadline: Duration::from_secs(60),
        max_minutes: None,
        env: edits
            .iter()
            .map(|(name, value)| bongos_workflow_model::EnvEdit::Set {
                name: name.to_string(),
                value: value.to_string(),
            })
            .collect(),
    }
}

/// The base environment of a branch job: only `PATH` matters, `HOME` points nowhere.
fn job_base() -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    vec![
        ("PATH".into(), "/usr/bin".into()),
        ("HOME".into(), "/nonexistent-home".into()),
    ]
}

fn value_of(env: &[(String, String)], name: &str) -> Option<String> {
    env.iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.clone())
}

#[test]
fn a_branch_check_env_with_sccache_gets_the_branch_tree_as_its_base_dirs() {
    let job = env_job(Path::new("/branch/tree"), &[("RUSTC_WRAPPER", "sccache")]);
    let env = crate::workflow_node::branch_check_env(&job, job_base());
    assert_eq!(
        value_of(&env, "SCCACHE_BASEDIRS").as_deref(),
        Some("/branch/tree")
    );
}

#[test]
fn a_branch_check_env_keeps_a_base_dirs_the_job_set() {
    let job = env_job(
        Path::new("/branch/tree"),
        &[("RUSTC_WRAPPER", "sccache"), ("SCCACHE_BASEDIRS", "/mine")],
    );
    let env = crate::workflow_node::branch_check_env(&job, job_base());
    assert_eq!(value_of(&env, "SCCACHE_BASEDIRS").as_deref(), Some("/mine"));
}

#[test]
fn a_branch_check_env_without_sccache_has_no_base_dirs() {
    let job = env_job(Path::new("/branch/tree"), &[]);
    let env = crate::workflow_node::branch_check_env(&job, job_base());
    assert_eq!(value_of(&env, "SCCACHE_BASEDIRS"), None);
}

#[test]
fn a_branch_check_env_finds_sccache_in_the_cargo_home_config() {
    let home = TempDir::new().expect("temp dir");
    std::fs::write(
        home.path().join("config.toml"),
        "[build]\nrustc-wrapper = \"sccache\"\n",
    )
    .expect("write config");
    let home_path = home.path().to_string_lossy().into_owned();
    let job = env_job(Path::new("/branch/tree"), &[("CARGO_HOME", &home_path)]);
    let env = crate::workflow_node::branch_check_env(&job, job_base());
    assert_eq!(value_of(&env, "RUSTC_WRAPPER"), None);
    assert_eq!(
        value_of(&env, "SCCACHE_BASEDIRS").as_deref(),
        Some("/branch/tree")
    );
}
