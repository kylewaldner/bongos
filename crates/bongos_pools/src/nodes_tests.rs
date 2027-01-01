//! Workflow nodes that wait for their pools: feature 20's runtime with its scripted runner, over
//! real brokers and stores in temporary directories. The liveness of every process and the clock
//! are the test's; nothing sleeps.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;
use std::time::Duration;

use bongos_pools_model::{Level, PoolKind, PoolTable};
use bongos_workflow::process::ProcessRecord;
use bongos_workflow::runtime::fake::FakeRunner;
use bongos_workflow::runtime::{Finish, NodeStart, RunSpec, Runner, Runtime};
use bongos_workflow::{NEEDS_NOT_AVAILABLE, NodeNeeds};
use bongos_workflow_model::scheduler::Branch;
use bongos_workflow_model::{
    Definition, Event, Failure, FailureReason, Limits, NodeKey, Severity, parse,
};
use gpui::TestAppContext;
use tempfile::TempDir;

use crate::broker_tests::{Project, World, ask, lease, need, pool, watch};
use crate::store_test_support::host;
use crate::{PoolConfig, PoolStore as _, PoolsForChecks, PoolsNodes, validate_node_needs};

/// The scripted runner, its processes alive as the world's probe sees them (a start time of
/// 1000 + pid).
#[derive(Default)]
pub(crate) struct LiveRunner(pub(crate) FakeRunner);

fn alive(record: ProcessRecord) -> ProcessRecord {
    ProcessRecord {
        pid: record.pid,
        start_time: 1_000 + u64::from(record.pid),
    }
}

impl Runner for LiveRunner {
    fn start(
        &mut self,
        run: &str,
        definition: &Definition,
        key: &NodeKey,
        try_number: u32,
    ) -> Result<ProcessRecord, Failure> {
        self.0.start(run, definition, key, try_number).map(alive)
    }

    fn start_node(&mut self, node: NodeStart<'_>) -> Result<ProcessRecord, Failure> {
        self.0.start_node(node).map(alive)
    }

    fn poll(&mut self) -> Vec<Finish> {
        self.0.poll()
    }

    fn stop(&mut self, tries: &[bongos_workflow::supervisor::TryRef]) {
        self.0.stop(tries)
    }

    fn merge_branch(&mut self, run: &str, join: &str, branch: &Branch) -> Result<String, Failure> {
        self.0.merge_branch(run, join, branch)
    }
}

pub(crate) const SINGLE: &str = r#"
schema = 1
name = "single"
start = "work"

[nodes.work]
kind = "agent"
prompt = "p"
needs = ["m"]
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

/// `a` waits at a gate while `b` runs holding `m`.
const GATED_PAIR: &str = r#"
schema = 1
name = "pair"
start = "split"

[nodes.split]
kind = "agent"
prompt = "p"
output = { summary = { type = "text" } }
routes = [{ to = ["a", "b"] }]

[nodes.a]
kind = "agent"
prompt = "p"
gate = { when = "before", question = "Go?" }
output = { summary = { type = "text" } }
routes = [{ to = "gather" }]

[nodes.b]
kind = "agent"
prompt = "p"
needs = ["m"]
output = { summary = { type = "text" } }
routes = [{ to = "gather" }]

[nodes.gather]
kind = "agent"
prompt = "p"
join = { wait = "all" }
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

/// Both branches need the mutex `m`.
const SIBLINGS: &str = r#"
schema = 1
name = "siblings"
start = "split"

[nodes.split]
kind = "agent"
prompt = "p"
output = { summary = { type = "text" } }
routes = [{ to = ["a", "b"] }]

[nodes.a]
kind = "agent"
prompt = "p"
needs = ["m"]
output = { summary = { type = "text" } }
routes = [{ to = "gather" }]

[nodes.b]
kind = "agent"
prompt = "p"
needs = ["m"]
output = { summary = { type = "text" } }
routes = [{ to = "gather" }]

[nodes.gather]
kind = "agent"
prompt = "p"
join = { wait = "all" }
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

/// `first` takes `h` (held while waiting), `second` waits at a gate and asks for `h` again,
/// `third` asks for `q`.
pub(crate) const KEEPING: &str = r#"
schema = 1
name = "keeping"
start = "first"

[nodes.first]
kind = "agent"
prompt = "p"
needs = ["h"]
output = { summary = { type = "text" } }
routes = [{ to = "second" }]

[nodes.second]
kind = "agent"
prompt = "p"
needs = ["h"]
gate = { when = "before", question = "Go on?" }
output = { summary = { type = "text" } }
routes = [{ to = "third" }]

[nodes.third]
kind = "agent"
prompt = "p"
needs = ["q"]
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

pub(crate) fn run_id(n: u32) -> String {
    format!("01890a5d-ac96-774b-bcce-b302{n:08x}")
}

pub(crate) fn key(node: &str) -> NodeKey {
    NodeKey::new(node, 1)
}

fn item(node: &str, index: u32) -> NodeKey {
    NodeKey::new(node, 1).in_branch("split", index)
}

pub(crate) fn keeping(name: &str) -> PoolConfig {
    PoolConfig {
        hold_while_waiting: true,
        ..pool(name, PoolKind::Mutex, 1)
    }
}

/// One project's broker, the nodes' side over it and a runtime asking it.
pub(crate) struct Bench {
    pub(crate) world: World,
    pub(crate) project: Project,
    pub(crate) brokers: Rc<PoolsForChecks>,
    pub(crate) nodes: Rc<PoolsNodes>,
    pub(crate) runtime: Runtime<LiveRunner>,
    /// How often the nodes' side woke the engine.
    pub(crate) wakes: Rc<Cell<usize>>,
    temp: TempDir,
}

impl Bench {
    pub(crate) fn new(cx: &mut TestAppContext, pools: Vec<PoolConfig>) -> Bench {
        Bench::build(cx, pools, vec![], true, Box::new(|_| Some("p".to_string())))
    }

    /// A bench whose broker serves the nodes from the start (`open`) or only once the test
    /// inserts it, finding a run's project with `project_of`.
    fn build(
        cx: &mut TestAppContext,
        pools: Vec<PoolConfig>,
        machine: Vec<PoolConfig>,
        open: bool,
        project_of: crate::nodes::ProjectOf,
    ) -> Bench {
        let world = World::new();
        let project = world.project(cx, "p", host(1), pools, machine);
        let brokers = PoolsForChecks::new();
        if open {
            brokers.insert(project.broker.clone());
        }
        let (nodes, admission) = PoolsNodes::new(
            brokers.clone(),
            project_of,
            cx.foreground_executor().clone(),
        );
        let wakes = Rc::new(Cell::new(0));
        let counter = wakes.clone();
        nodes.set_wake(move || counter.set(counter.get() + 1));
        let mut runtime = Runtime::new(Limits::default(), LiveRunner::default());
        runtime.set_admission(Box::new(admission));
        Bench {
            world,
            project,
            brokers,
            nodes,
            runtime,
            wakes,
            temp: TempDir::new().unwrap(),
        }
    }

    pub(crate) fn add(&mut self, n: u32, text: &str) {
        self.runtime
            .add(RunSpec {
                id: run_id(n),
                definition: parse(text).unwrap(),
                attempt_dir: self.temp.path().join(format!("runs/{n}/attempts/1")),
                loop_bound: 5,
            })
            .unwrap();
    }

    /// Ticks the runtime and runs the brokers until both have nothing left to do.
    pub(crate) fn settle(&mut self, cx: &mut TestAppContext) {
        for _ in 0..4 {
            self.runtime.tick();
            cx.run_until_parked();
        }
    }

    pub(crate) fn runner(&mut self) -> &mut FakeRunner {
        &mut self.runtime.runner_mut().0
    }

    pub(crate) fn table(&self) -> PoolTable {
        self.project.project_store.read().unwrap()
    }

    /// The owners holding `pool`, with their levels.
    pub(crate) fn holders(&self, pool: &str) -> Vec<(String, Level)> {
        self.table().pools[pool]
            .holds
            .iter()
            .map(|hold| {
                (
                    hold.holder.path.owner.0.clone(),
                    hold.holder.path.level.clone(),
                )
            })
            .collect()
    }

    /// The owners waiting for `pool`, in line.
    pub(crate) fn waiters(&self, pool: &str) -> Vec<String> {
        self.table().pools[pool]
            .waiters
            .iter()
            .map(|waiter| waiter.holder.path.owner.0.clone())
            .collect()
    }

    pub(crate) fn started(&self, n: u32, node: &str) -> usize {
        self.runtime
            .events(&run_id(n))
            .unwrap()
            .iter()
            .filter(|event| matches!(event, Event::NodeStarted { key, .. } if key.node == node))
            .count()
    }

    fn failure(&self, n: u32) -> Option<Failure> {
        self.runtime
            .events(&run_id(n))
            .unwrap()
            .iter()
            .find_map(|event| match event {
                Event::NodeFinished {
                    failure: Some(failure),
                    ..
                } => Some(failure.clone()),
                _ => None,
            })
    }
}

pub(crate) fn step(node: &str) -> Level {
    Level::Step {
        key: key(node).to_string(),
    }
}

#[gpui::test]
fn a_node_waiting_on_a_held_mutex_starts_only_when_the_holder_ends(cx: &mut TestAppContext) {
    let mut bench = Bench::new(cx, vec![pool("m", PoolKind::Mutex, 1)]);
    let holder = watch(cx, bench.project.broker.acquire(ask("x", &[need("m")])));
    cx.run_until_parked();
    let holder = lease(&holder);
    bench.add(1, SINGLE);
    bench.settle(cx);
    assert_eq!(bench.started(1, "work"), 0, "no NodeStarted while it waits");
    assert!(
        bench.runner().started.is_empty(),
        "its time cap has not started"
    );
    assert_eq!(bench.runtime.sessions_in_flight(), 0);
    assert_eq!(bench.waiters("m"), [run_id(1)]);
    let status = bench.nodes.waiting_node(&run_id(1), &key("work")).unwrap();
    assert_eq!((status.pool.as_str(), status.position), ("m", 1));
    let waiting = bench.runtime.pool_waiting(&run_id(1));
    assert_eq!(waiting[0].1.text, "waiting for pool m");

    // Ten minutes pass; the node's try, and its timer, begin only at the grant.
    bench.world.advance(cx, Duration::from_secs(600));
    let status = bench.nodes.waiting_node(&run_id(1), &key("work")).unwrap();
    assert_eq!(
        crate::wait_line(&status, bench.project.broker.now().0),
        "waiting: m, place 1, held by holder x, 10m"
    );
    bench.settle(cx);
    assert!(bench.runner().started.is_empty());

    drop(holder);
    bench.settle(cx);
    assert_eq!(bench.started(1, "work"), 1);
    assert_eq!(bench.runner().started.len(), 1);
    assert_eq!(bench.holders("m"), [(run_id(1), step("work"))]);
    let bound = bench.table().pools["m"].holds[0].holder.process;
    assert!(bound.is_some(), "the hold lives with the node's process");
    assert!(bench.nodes.waiting_node(&run_id(1), &key("work")).is_none());

    bench.runner().release_all();
    bench.settle(cx);
    assert!(bench.holders("m").is_empty(), "released at the finish");
    assert!(bench.runtime.state(&run_id(1)).unwrap().is_over());
}

#[gpui::test]
fn halting_or_interrupting_releases_the_node_pool_and_resuming_asks_again(cx: &mut TestAppContext) {
    for interrupt in [false, true] {
        let mut bench = Bench::new(cx, vec![pool("m", PoolKind::Mutex, 1)]);
        bench.add(1, SINGLE);
        bench.settle(cx);
        assert_eq!(bench.holders("m"), [(run_id(1), step("work"))]);
        if interrupt {
            assert!(bench.runtime.interrupt_all());
        } else {
            bench.runtime.halt(&run_id(1)).unwrap();
        }
        cx.run_until_parked();
        assert!(bench.holders("m").is_empty(), "interrupt: {interrupt}");

        // Someone else takes it meanwhile: the resume waits for it.
        let other = watch(cx, bench.project.broker.acquire(ask("x", &[need("m")])));
        cx.run_until_parked();
        let other = lease(&other);
        bench.runtime.resume(&run_id(1)).unwrap();
        bench.settle(cx);
        assert_eq!(bench.started(1, "work"), 1, "interrupt: {interrupt}");
        assert_eq!(bench.waiters("m"), [run_id(1)]);
        drop(other);
        bench.settle(cx);
        assert_eq!(bench.started(1, "work"), 2, "interrupt: {interrupt}");
        assert_eq!(bench.holders("m"), [(run_id(1), step("work"))]);
    }
}

#[gpui::test]
fn stopping_a_run_drops_its_waiting_keys_so_the_next_waiter_is_granted(cx: &mut TestAppContext) {
    for stop in ["halt", "cancel", "interrupt"] {
        let mut bench = Bench::new(cx, vec![pool("m", PoolKind::Mutex, 1)]);
        let holder = watch(cx, bench.project.broker.acquire(ask("x", &[need("m")])));
        cx.run_until_parked();
        let holder = lease(&holder);
        bench.add(1, SINGLE);
        bench.settle(cx);
        let next = watch(cx, bench.project.broker.acquire(ask("z", &[need("m")])));
        cx.run_until_parked();
        assert_eq!(bench.waiters("m"), [run_id(1), "z".to_string()], "{stop}");
        match stop {
            "halt" => bench.runtime.halt(&run_id(1)).unwrap(),
            "cancel" => bench.runtime.cancel(&run_id(1)).unwrap(),
            _ => {
                bench.runtime.interrupt_all();
            }
        }
        cx.run_until_parked();
        assert_eq!(bench.waiters("m"), ["z"], "{stop}");
        drop(holder);
        cx.run_until_parked();
        let _next = lease(&next);
        assert_eq!(
            bench.holders("m"),
            [("z".to_string(), Level::Job)],
            "{stop}"
        );
        assert_eq!(bench.started(1, "work"), 0, "{stop}");
    }
}

#[gpui::test]
fn a_gate_in_one_branch_leaves_another_branchs_running_node_holding_its_pool(
    cx: &mut TestAppContext,
) {
    let mut bench = Bench::new(cx, vec![pool("m", PoolKind::Mutex, 1)]);
    bench.add(1, GATED_PAIR);
    bench.settle(cx);
    bench.runner().release_all();
    bench.settle(cx);
    let state = bench.runtime.state(&run_id(1)).unwrap();
    assert!(state.open_gates.contains_key(&item("a", 0)), "{state:?}");
    assert_eq!(bench.runtime.in_flight(&run_id(1)), [item("b", 1)]);
    let b = Level::Step {
        key: item("b", 1).to_string(),
    };
    assert_eq!(bench.holders("m"), [(run_id(1), b.clone())]);
    bench.world.advance(cx, Duration::from_secs(5));
    bench.settle(cx);
    assert_eq!(
        bench.holders("m"),
        [(run_id(1), b)],
        "the gate released nothing"
    );
}

#[gpui::test]
fn fan_out_siblings_queue_like_strangers(cx: &mut TestAppContext) {
    let mut bench = Bench::new(cx, vec![pool("m", PoolKind::Mutex, 1)]);
    bench.add(1, SIBLINGS);
    bench.settle(cx);
    bench.runner().release_all();
    bench.settle(cx);
    assert_eq!(bench.runtime.in_flight(&run_id(1)).len(), 1);
    assert_eq!(bench.waiters("m"), [run_id(1)]);
    assert_eq!(bench.runtime.pool_waiting(&run_id(1)).len(), 1);
    bench.runner().release_all();
    bench.settle(cx);
    assert_eq!(bench.started(1, "a") + bench.started(1, "b"), 2);
    bench.runner().release_all();
    bench.settle(cx);
    bench.runner().release_all();
    bench.settle(cx);
    assert!(bench.runtime.state(&run_id(1)).unwrap().is_over());
    assert!(bench.holders("m").is_empty());
}

#[gpui::test]
fn a_hold_while_waiting_pool_is_kept_across_a_gate_and_released_at_the_end(
    cx: &mut TestAppContext,
) {
    let mut bench = Bench::new(cx, vec![keeping("h"), pool("q", PoolKind::Mutex, 1)]);
    bench.add(1, KEEPING);
    bench.settle(cx);
    assert_eq!(bench.holders("h"), [(run_id(1), step("first"))]);
    assert!(
        bench.table().pools["h"].holds[0].holder.process.is_none(),
        "kept apart from the node's process"
    );
    bench.runner().release_all();
    bench.settle(cx);
    // `first` finished: its hold of `h` is the run's now, and the run waits at the gate.
    assert_eq!(bench.holders("h"), [(run_id(1), Level::Run)]);
    assert_eq!(bench.nodes.run_pools(&run_id(1)), ["h"]);
    assert!(
        bench
            .runtime
            .state(&run_id(1))
            .unwrap()
            .open_gates
            .contains_key(&key("second"))
    );
    let stranger = watch(cx, bench.project.broker.acquire(ask("z", &[need("h")])));
    cx.run_until_parked();
    assert_eq!(bench.waiters("h"), ["z"]);

    bench
        .runtime
        .close_gate(&run_id(1), key("second"), "kyle", None, None)
        .unwrap();
    bench.settle(cx);
    // `second` is satisfied by the run's hold, ahead of the stranger.
    assert_eq!(bench.started(1, "second"), 1);
    assert_eq!(bench.holders("h"), [(run_id(1), Level::Run)]);
    bench.runner().release_all();
    bench.settle(cx);
    assert_eq!(bench.started(1, "third"), 1);
    assert_eq!(bench.holders("h"), [(run_id(1), Level::Run)]);
    assert!(stranger.borrow().is_none());

    bench.runner().release_all();
    bench.settle(cx);
    assert!(bench.runtime.state(&run_id(1)).unwrap().is_over());
    assert!(bench.nodes.run_pools(&run_id(1)).is_empty());
    let _granted = lease(&stranger);
    assert_eq!(bench.holders("h"), [("z".to_string(), Level::Job)]);
    assert!(bench.holders("q").is_empty());
}

#[gpui::test]
fn a_deadlocking_request_fails_the_node_with_pool_refused(cx: &mut TestAppContext) {
    let mut bench = Bench::new(cx, vec![keeping("h"), pool("q", PoolKind::Mutex, 1)]);
    let without_gate = KEEPING.replace("gate = { when = \"before\", question = \"Go on?\" }\n", "");
    bench.add(1, &without_gate);
    bench.settle(cx);
    // Job y holds q, and a step of y waits for h, which `first` holds.
    let y = watch(cx, bench.project.broker.acquire(ask("y", &[need("q")])));
    cx.run_until_parked();
    let _y = lease(&y);
    let y_step = bench.project.broker.acquire(crate::Request {
        needs: vec![need("h")],
        holder: crate::broker_tests::holder(
            "y",
            Level::Step {
                key: "copy".to_string(),
            },
        ),
    });
    cx.run_until_parked();
    // `first` ends: the run keeps h; `second` is covered by it; `third` asks for q, which y
    // holds while y waits for the run's h.
    for _ in 0..2 {
        bench.runner().release_all();
        bench.settle(cx);
    }
    let failure = bench.failure(1).expect("third failed");
    assert_eq!(failure.reason, FailureReason::PoolRefused);
    assert_eq!(failure.node, Some(key("third")));
    assert!(failure.detail.starts_with("would deadlock"), "{failure:?}");
    assert_eq!(
        bench.started(1, "third"),
        1,
        "recorded like a start failure"
    );
    assert!(bench.runtime.state(&run_id(1)).unwrap().ended.is_some());
    // The run ended: its kept hold went, and y's step is granted.
    cx.run_until_parked();
    assert_eq!(
        bench.holders("h"),
        [(
            "y".to_string(),
            Level::Step {
                key: "copy".to_string()
            }
        )]
    );
    drop(y_step);
}

#[gpui::test]
fn a_start_that_fails_after_the_grant_releases_the_pool(cx: &mut TestAppContext) {
    let mut bench = Bench::new(cx, vec![pool("m", PoolKind::Mutex, 1)]);
    // An unbound run cannot be asked about running unsandboxed: the runner refuses the start.
    bench.runner().no_sandbox.insert("work".to_string());
    bench.add(1, SINGLE);
    bench.settle(cx);
    let failure = bench.failure(1).unwrap();
    assert_eq!(failure.reason, FailureReason::SandboxRefused);
    assert!(bench.holders("m").is_empty());
    assert!(bench.waiters("m").is_empty());
}

#[gpui::test]
fn an_undeclared_pool_fails_the_node(cx: &mut TestAppContext) {
    let mut bench = Bench::new(cx, vec![pool("m", PoolKind::Mutex, 1)]);
    bench.add(1, &SINGLE.replace("needs = [\"m\"]", "needs = [\"gone\"]"));
    bench.settle(cx);
    let failure = bench.failure(1).unwrap();
    assert_eq!(failure.reason, FailureReason::PoolRefused);
    assert_eq!(
        failure.detail,
        "pool `gone` is not declared in pools/pools.toml"
    );
    assert!(bench.runner().started.is_empty());
}

#[gpui::test]
fn several_runs_ask_their_own_projects_brokers(cx: &mut TestAppContext) {
    let world = World::new();
    let p = world.project(
        cx,
        "p",
        host(1),
        vec![pool("m", PoolKind::Mutex, 1)],
        vec![],
    );
    let r = world.project(
        cx,
        "r",
        host(1),
        vec![pool("m", PoolKind::Mutex, 1)],
        vec![],
    );
    let brokers = PoolsForChecks::new();
    brokers.insert(p.broker.clone());
    brokers.insert(r.broker.clone());
    let (_nodes, admission) = PoolsNodes::new(
        brokers,
        Box::new(|run| Some(if run == run_id(2) { "r" } else { "p" }.to_string())),
        cx.foreground_executor().clone(),
    );
    let mut runtime = Runtime::new(Limits::default(), LiveRunner::default());
    runtime.set_admission(Box::new(admission));
    let temp = TempDir::new().unwrap();
    for n in 1..=3 {
        runtime
            .add(RunSpec {
                id: run_id(n),
                definition: parse(SINGLE).unwrap(),
                attempt_dir: temp.path().join(format!("runs/{n}/attempts/1")),
                loop_bound: 5,
            })
            .unwrap();
    }
    for _ in 0..4 {
        runtime.tick();
        cx.run_until_parked();
    }
    let in_flight: BTreeSet<String> = (1..=3)
        .filter(|n| !runtime.in_flight(&run_id(*n)).is_empty())
        .map(run_id)
        .collect();
    // Runs 1 and 3 share p's mutex; run 2 has r's to itself.
    assert!(in_flight.contains(&run_id(2)));
    assert_eq!(in_flight.len(), 2, "{in_flight:?}");
    let owners = |project: &Project| -> Vec<String> {
        project.project_store.read().unwrap().pools["m"]
            .holds
            .iter()
            .map(|hold| hold.holder.path.owner.0.clone())
            .collect()
    };
    assert_eq!(owners(&r), [run_id(2)]);
    assert_eq!(owners(&p).len(), 1);
    runtime.runner_mut().0.release_all();
    for _ in 0..4 {
        runtime.tick();
        cx.run_until_parked();
    }
    assert_eq!(
        (1..=3)
            .filter(|n| runtime.state(&run_id(*n)).unwrap().is_over())
            .count(),
        2
    );
    assert_eq!(
        runtime.in_flight(&run_id(1)).len() + runtime.in_flight(&run_id(3)).len(),
        1
    );
}

#[gpui::test]
fn a_node_asked_before_its_broker_opens_waits_and_is_asked_once_it_opens(cx: &mut TestAppContext) {
    // The run's project is not known yet and no broker is open: the app is starting.
    let mut bench = Bench::build(
        cx,
        vec![pool("m", PoolKind::Mutex, 1)],
        vec![],
        false,
        Box::new(|_| None),
    );
    bench.add(1, SINGLE);
    for _ in 0..3 {
        bench.settle(cx);
    }
    assert_eq!(bench.failure(1), None, "not refused");
    assert!(bench.runner().started.is_empty());
    assert_eq!(bench.runtime.pool_waiting(&run_id(1)).len(), 1);
    assert_eq!(bench.wakes.get(), 0, "nothing to wake the engine for yet");

    bench.brokers.insert(bench.project.broker.clone());
    cx.run_until_parked();
    assert_eq!(bench.holders("m"), [(run_id(1), step("work"))]);
    assert_eq!(bench.wakes.get(), 1, "the grant wakes the engine");
    bench.settle(cx);
    assert_eq!(bench.started(1, "work"), 1);
    assert_eq!(bench.runner().started.len(), 1);
}

#[gpui::test]
fn a_node_asked_while_its_broker_drains_waits_without_spinning_until_it_starts(
    cx: &mut TestAppContext,
) {
    let mut bench = Bench::new(cx, vec![pool("m", PoolKind::Mutex, 1)]);
    let drained = bench.project.broker.drain();
    cx.run_until_parked();
    cx.foreground_executor().block_on(drained);
    bench.add(1, SINGLE);
    for _ in 0..3 {
        bench.settle(cx);
    }
    assert_eq!(bench.failure(1), None, "not refused");
    assert!(bench.runner().started.is_empty());
    assert_eq!(bench.runtime.pool_waiting(&run_id(1)).len(), 1);
    assert_eq!(
        bench.wakes.get(),
        0,
        "a draining broker never wakes the engine"
    );
    assert!(bench.waiters("m").is_empty());

    // The writer stays here after all.
    bench.project.broker.undrain();
    bench.project.broker.started();
    cx.run_until_parked();
    assert_eq!(bench.holders("m"), [(run_id(1), step("work"))]);
    assert_eq!(bench.wakes.get(), 1);
    bench.settle(cx);
    assert_eq!(bench.started(1, "work"), 1);
}

#[gpui::test]
fn a_drain_takes_back_a_granted_key_not_started_yet_and_asks_again_after(cx: &mut TestAppContext) {
    let mut bench = Bench::new(cx, vec![pool("m", PoolKind::Mutex, 1)]);
    let holder = watch(cx, bench.project.broker.acquire(ask("x", &[need("m")])));
    cx.run_until_parked();
    let holder = lease(&holder);
    bench.add(1, SINGLE);
    bench.settle(cx);
    assert_eq!(bench.waiters("m"), [run_id(1)]);
    // Granted, and the engine has not started the key yet when the writer starts moving.
    drop(holder);
    cx.run_until_parked();
    assert_eq!(bench.holders("m"), [(run_id(1), step("work"))]);
    assert_eq!(bench.started(1, "work"), 0);

    let drained = bench.project.broker.drain();
    cx.run_until_parked();
    cx.foreground_executor().block_on(drained);
    assert!(bench.holders("m").is_empty(), "the drain removed the hold");
    assert!(bench.nodes.node_pools(&run_id(1), &key("work")).is_empty());

    // The writer stays; a stranger asks before the broker asks again what the drain gave up.
    bench.project.broker.undrain();
    let stranger = watch(cx, bench.project.broker.acquire(ask("z", &[need("m")])));
    bench.project.broker.started();
    cx.run_until_parked();
    assert!(bench.project.broker.given_up().is_empty());
    assert_eq!(bench.holders("m"), [("z".to_string(), Level::Job)]);
    assert_eq!(bench.waiters("m"), [run_id(1)]);
    bench.settle(cx);
    assert_eq!(
        bench.started(1, "work"),
        0,
        "the key waits again: no start without its hold"
    );
    assert_eq!(bench.runtime.pool_waiting(&run_id(1)).len(), 1);

    drop(lease(&stranger));
    bench.settle(cx);
    assert_eq!(bench.started(1, "work"), 1);
    assert_eq!(bench.holders("m"), [(run_id(1), step("work"))]);
}

#[gpui::test]
fn a_grant_that_lands_after_a_drain_began_does_not_let_the_key_go(cx: &mut TestAppContext) {
    let mut bench = Bench::new(cx, vec![pool("m", PoolKind::Mutex, 1)]);
    let holder = watch(cx, bench.project.broker.acquire(ask("x", &[need("m")])));
    cx.run_until_parked();
    let holder = lease(&holder);
    bench.add(1, SINGLE);
    bench.settle(cx);
    assert_eq!(bench.waiters("m"), [run_id(1)]);
    // The release that grants the key is in flight when the writer starts moving: the grant is
    // delivered after the drain began (and after the drain's resync ran), then the drain empties
    // it.
    drop(holder);
    let drained = bench.project.broker.drain();
    cx.run_until_parked();
    cx.foreground_executor().block_on(drained);
    assert!(bench.holders("m").is_empty(), "the drain removed the hold");
    assert!(bench.nodes.node_pools(&run_id(1), &key("work")).is_empty());
    bench.settle(cx);
    assert_eq!(
        bench.started(1, "work"),
        0,
        "no start while the broker drains"
    );

    // The writer stays; a stranger asks before the broker asks again.
    bench.project.broker.undrain();
    let stranger = watch(cx, bench.project.broker.acquire(ask("z", &[need("m")])));
    bench.project.broker.started();
    cx.run_until_parked();
    assert_eq!(bench.holders("m"), [("z".to_string(), Level::Job)]);
    bench.settle(cx);
    assert_eq!(
        bench.started(1, "work"),
        0,
        "the key waits again: no start without its hold"
    );
    assert_eq!(bench.runtime.pool_waiting(&run_id(1)).len(), 1);
    assert_eq!(bench.waiters("m"), [run_id(1)]);

    drop(lease(&stranger));
    bench.settle(cx);
    assert_eq!(bench.started(1, "work"), 1);
    assert_eq!(bench.holders("m"), [(run_id(1), step("work"))]);
}

#[gpui::test]
fn a_grant_emptied_by_a_drain_undrained_at_once_is_taken_back(cx: &mut TestAppContext) {
    let mut bench = Bench::new(cx, vec![pool("m", PoolKind::Mutex, 1)]);
    let holder = watch(cx, bench.project.broker.acquire(ask("x", &[need("m")])));
    cx.run_until_parked();
    let holder = lease(&holder);
    bench.add(1, SINGLE);
    bench.settle(cx);
    assert_eq!(bench.waiters("m"), [run_id(1)]);
    // The grant is in flight while the writer drains and stays at once: it lands while the
    // broker no longer drains, then the drain empties it.
    drop(holder);
    let drained = bench.project.broker.drain();
    bench.project.broker.undrain();
    let stranger = watch(cx, bench.project.broker.acquire(ask("z", &[need("m")])));
    cx.run_until_parked();
    cx.foreground_executor().block_on(drained);
    bench.settle(cx);
    // The drain's end took the emptied grant back and asked again, ahead of the stranger.
    assert_eq!(bench.holders("m"), [(run_id(1), step("work"))]);
    assert_eq!(bench.started(1, "work"), 1);
    // The drain gave up the stranger's request too, and nothing of the key's.
    let given_up: Vec<String> = bench
        .project
        .broker
        .given_up()
        .into_iter()
        .map(|given| given.holder.path.owner.0)
        .collect();
    assert_eq!(given_up, ["z"]);

    bench.project.broker.started();
    bench.settle(cx);
    assert_eq!(bench.waiters("m"), ["z"]);
    assert!(stranger.borrow().is_none(), "the stranger still waits");
    assert_eq!(bench.started(1, "work"), 1);
    assert_eq!(bench.holders("m"), [(run_id(1), step("work"))]);
}

#[gpui::test]
fn an_engine_tick_while_a_drain_writes_the_stores_does_not_start_an_emptied_grant(
    cx: &mut TestAppContext,
) {
    let mut bench = Bench::new(cx, vec![pool("m", PoolKind::Mutex, 1)]);
    let holder = watch(cx, bench.project.broker.acquire(ask("x", &[need("m")])));
    cx.run_until_parked();
    let holder = lease(&holder);
    bench.add(1, SINGLE);
    bench.settle(cx);
    assert_eq!(bench.waiters("m"), [run_id(1)]);

    // The grant is in flight while the writer drains and stays at once, so it lands granted;
    // the engine ticks once the drain has given up the key's holds and before its store write
    // lands: the hold row is still in the store then.
    let runtime = Rc::new(RefCell::new(Some(std::mem::replace(
        &mut bench.runtime,
        Runtime::new(Limits::default(), LiveRunner::default()),
    ))));
    let ticked = Rc::new(Cell::new(false));
    let still_held = Rc::new(Cell::new(false));
    let broker = Rc::downgrade(&bench.project.broker);
    let store = bench.project.project_store.clone();
    bench.project.broker.on_writer({
        let runtime = runtime.clone();
        let ticked = ticked.clone();
        let still_held = still_held.clone();
        move || {
            let gave_up = broker
                .upgrade()
                .is_some_and(|broker| broker.given_up().iter().any(|given| given.held));
            if gave_up && !ticked.replace(true) {
                still_held.set(!store.read().unwrap().pools["m"].holds.is_empty());
                if let Some(runtime) = runtime.borrow_mut().as_mut() {
                    runtime.tick();
                }
            }
        }
    });
    drop(holder);
    let drained = bench.project.broker.drain();
    bench.project.broker.undrain();
    cx.run_until_parked();
    cx.foreground_executor().block_on(drained);
    assert!(ticked.get(), "the engine ticked inside the drain");
    assert!(still_held.get(), "before the drain wrote the stores");
    bench.runtime = runtime.borrow_mut().take().unwrap();
    assert_eq!(
        bench.started(1, "work"),
        0,
        "the key waited: no start without its hold"
    );

    // Asked again after the drain, it gets the pool back and starts.
    bench.settle(cx);
    assert_eq!(bench.started(1, "work"), 1);
    assert_eq!(bench.holders("m"), [(run_id(1), step("work"))]);
}

#[gpui::test]
fn a_drain_right_after_a_start_keeps_the_hold_of_the_started_process(cx: &mut TestAppContext) {
    let mut bench = Bench::new(cx, vec![pool("m", PoolKind::Mutex, 1)]);
    let holder = watch(cx, bench.project.broker.acquire(ask("x", &[need("m")])));
    cx.run_until_parked();
    let holder = lease(&holder);
    bench.add(1, SINGLE);
    bench.settle(cx);
    drop(holder);
    cx.run_until_parked();
    // The key starts and the writer starts moving before the nodes' side hears of the start.
    bench.runtime.tick();
    assert_eq!(bench.started(1, "work"), 1);
    let drained = bench.project.broker.drain();
    cx.run_until_parked();
    cx.foreground_executor().block_on(drained);
    let table = bench.table();
    let holds = &table.pools["m"].holds;
    assert_eq!(
        holds.len(),
        1,
        "the drain kept the hold of the live process"
    );
    assert_eq!(holds[0].holder.path.owner.0, run_id(1));
    assert!(holds[0].holder.process.is_some(), "bound to the process");
    assert!(
        bench.project.broker.given_up().is_empty(),
        "nothing of the key's given up"
    );
}

#[gpui::test]
fn a_runs_own_holds_are_asked_again_after_a_drain(cx: &mut TestAppContext) {
    let mut bench = Bench::new(cx, vec![keeping("h"), pool("q", PoolKind::Mutex, 1)]);
    bench.add(1, KEEPING);
    bench.settle(cx);
    bench.runner().release_all();
    bench.settle(cx);
    assert_eq!(bench.holders("h"), [(run_id(1), Level::Run)]);

    let drained = bench.project.broker.drain();
    cx.run_until_parked();
    cx.foreground_executor().block_on(drained);
    assert!(
        bench.holders("h").is_empty(),
        "the drain removed the run's hold"
    );

    bench.project.broker.undrain();
    bench.project.broker.started();
    cx.run_until_parked();
    assert_eq!(bench.holders("h"), [(run_id(1), Level::Run)], "held again");
    assert_eq!(bench.nodes.run_pools(&run_id(1)), ["h"]);
    let stranger = watch(cx, bench.project.broker.acquire(ask("z", &[need("h")])));
    cx.run_until_parked();
    assert_eq!(bench.waiters("h"), ["z"]);

    bench
        .runtime
        .close_gate(&run_id(1), key("second"), "kyle", None, None)
        .unwrap();
    bench.settle(cx);
    assert_eq!(bench.started(1, "second"), 1, "covered by the run's hold");
    assert_eq!(bench.holders("h"), [(run_id(1), Level::Run)]);
    assert!(stranger.borrow().is_none());
}

#[gpui::test]
fn a_node_whose_store_failed_waits_and_is_asked_again_at_its_next_start(cx: &mut TestAppContext) {
    let mut bench = Bench::build(
        cx,
        vec![],
        vec![pool("g", PoolKind::Slots, 1)],
        true,
        Box::new(|_| Some("p".to_string())),
    );
    let machine_file = bench.world.machine_dir.path().join(crate::MACHINE_FILE);
    std::fs::write(&machine_file, "not a machine file [[").unwrap();
    bench.add(1, &SINGLE.replace("needs = [\"m\"]", "needs = [\"g\"]"));
    for _ in 0..3 {
        bench.settle(cx);
    }
    assert_eq!(
        bench.failure(1),
        None,
        "a store failure is not the definition's"
    );
    assert!(bench.runner().started.is_empty());
    assert_eq!(bench.runtime.pool_waiting(&run_id(1)).len(), 1);
    assert_eq!(
        bench.wakes.get(),
        0,
        "a failing store is not asked in a loop"
    );
    assert_eq!(
        bench.nodes.store_warnings(),
        1,
        "asked again at every tick, warned once"
    );
    assert!(
        bench.nodes.waiting_node(&run_id(1), &key("work")).is_none(),
        "no request is in line while its store fails"
    );

    std::fs::remove_file(&machine_file).unwrap();
    bench.settle(cx);
    assert_eq!(bench.started(1, "work"), 1);
    assert_eq!(bench.wakes.get(), 1);
}

#[test]
fn the_needs_validator_refuses_needs_while_pools_are_off() {
    let text = SINGLE.replace("needs = [\"m\"]", "needs = [{ pool = \"m\", size = 2 }]");
    let definition = parse(&text).unwrap();
    let node = &definition.nodes[0];
    crate::ENABLED.store(false, std::sync::atomic::Ordering::SeqCst);
    let off = validate_node_needs(node);
    assert_eq!(off.len(), 1);
    assert_eq!(off[0].message, NEEDS_NOT_AVAILABLE);
    assert_eq!(
        off,
        NodeNeeds::not_available(node)
            .into_iter()
            .collect::<Vec<_>>()
    );

    crate::ENABLED.store(true, std::sync::atomic::Ordering::SeqCst);
    let on = validate_node_needs(node);
    assert_eq!(on.len(), 1);
    assert_eq!(on[0].severity, Severity::Error);
    assert_eq!(on[0].message, "unknown key \"size\" in a needs entry");
    let fine = parse(SINGLE).unwrap();
    assert!(validate_node_needs(&fine.nodes[0]).is_empty());
    crate::ENABLED.store(false, std::sync::atomic::Ordering::SeqCst);
}

// A `hold_while_waiting` hold given up by a drain, whose node finishes before the broker starts
// again, is asked again by the run itself (`Level::Run`) once the broker accepts requests, and
// goes when the run ends.
#[gpui::test]
fn a_kept_hold_given_up_by_a_drain_is_asked_again_for_the_run(cx: &mut TestAppContext) {
    let mut bench = Bench::new(cx, vec![keeping("h"), pool("q", PoolKind::Mutex, 1)]);
    bench.add(1, KEEPING);
    bench.settle(cx);
    assert_eq!(bench.holders("h"), [(run_id(1), step("first"))]);

    let drained = bench.project.broker.drain();
    cx.run_until_parked();
    cx.foreground_executor().block_on(drained);
    assert!(
        bench.holders("h").is_empty(),
        "the drain removed the kept hold"
    );
    bench.runner().release_all();
    bench.settle(cx);
    assert!(
        bench.holders("h").is_empty(),
        "nothing is asked while the broker drains"
    );
    assert!(bench.nodes.run_pools(&run_id(1)).is_empty());

    bench.project.broker.undrain();
    bench.project.broker.started();
    cx.run_until_parked();
    assert_eq!(bench.holders("h"), [(run_id(1), Level::Run)]);
    assert_eq!(bench.nodes.run_pools(&run_id(1)), ["h"]);

    bench.runtime.cancel(&run_id(1)).unwrap();
    bench.settle(cx);
    assert!(bench.holders("h").is_empty(), "released at the run's end");
    assert!(bench.nodes.run_pools(&run_id(1)).is_empty());
}

/// `first` takes `h` (releasable) and `k`, both held while waiting; `second` waits at a gate.
const RELEASING: &str = r#"
schema = 1
name = "releasing"
start = "first"

[nodes.first]
kind = "agent"
prompt = "p"
needs = ["h", "k"]
output = { summary = { type = "text" } }
routes = [{ to = "second" }]

[nodes.second]
kind = "agent"
prompt = "p"
gate = { when = "before", question = "Go on?" }
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

// A waiting run lets its releasable holds go first and the others later; asked for again, they
// queue behind the request that took them meanwhile and come back as the run's own holds.
#[gpui::test]
fn a_run_releases_its_holds_and_asks_for_them_again_through_their_queue(cx: &mut TestAppContext) {
    let releasable = PoolConfig {
        releasable: true,
        ..keeping("h")
    };
    let mut bench = Bench::new(cx, vec![releasable, keeping("k")]);
    bench.add(1, RELEASING);
    bench.settle(cx);
    bench.runner().release_all();
    bench.settle(cx);
    assert_eq!(bench.nodes.run_pools(&run_id(1)), ["h", "k"]);
    let broker = bench.project.broker.clone();
    assert!(broker.is_releasable("h") && !broker.is_releasable("k"));

    let released = bench
        .nodes
        .release_run(&run_id(1), &|pool| broker.is_releasable(pool));
    assert_eq!(released, [need("h")]);
    cx.run_until_parked();
    assert!(bench.holders("h").is_empty());
    assert_eq!(bench.holders("k"), [(run_id(1), Level::Run)]);
    assert_eq!(bench.nodes.run_pools(&run_id(1)), ["k"]);

    // Someone takes `h` meanwhile; past the hold limit the run lets `k` go too.
    let stranger = watch(cx, broker.acquire(ask("z", &[need("h")])));
    cx.run_until_parked();
    let stranger = lease(&stranger);
    let rest = bench.nodes.release_run(&run_id(1), &|_| true);
    assert_eq!(rest, [need("k")]);
    cx.run_until_parked();
    assert!(bench.holders("k").is_empty());
    assert!(bench.nodes.release_run(&run_id(1), &|_| true).is_empty());

    // Asked for again: in line behind the stranger, granted once it lets go.
    let asking = bench
        .nodes
        .reacquire_run(&broker, &run_id(1), vec![need("h"), need("k")]);
    let answer: Rc<RefCell<Option<Result<(), crate::Refused>>>> = Rc::default();
    let into = answer.clone();
    cx.foreground_executor()
        .spawn(async move { *into.borrow_mut() = Some(asking.await) })
        .detach();
    cx.run_until_parked();
    assert_eq!(bench.waiters("h"), [run_id(1)]);
    assert!(answer.borrow().is_none());
    drop(stranger);
    cx.run_until_parked();
    assert_eq!(*answer.borrow(), Some(Ok(())));
    assert_eq!(bench.holders("h"), [(run_id(1), Level::Run)]);
    assert_eq!(bench.holders("k"), [(run_id(1), Level::Run)]);
    assert_eq!(bench.nodes.run_pools(&run_id(1)), ["h", "k"]);

    // The run's end lets them go as before.
    bench.runtime.cancel(&run_id(1)).unwrap();
    bench.settle(cx);
    assert!(bench.holders("h").is_empty() && bench.holders("k").is_empty());
}
