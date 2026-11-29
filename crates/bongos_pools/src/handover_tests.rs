//! Pool waiters and holds across a handover of the writer: a window drains and hands over to a
//! host, or takes the writer back when the host dies. Feature 20's runtime with its scripted
//! runner over real brokers and stores in temporary directories; the liveness of every process
//! and the clock are the test's; nothing sleeps.

use std::rc::Rc;
use std::sync::Arc;

use bongos_pools_model::{HostRef, Level, PoolKind, PoolTable};
use bongos_workflow::runtime::{RunSpec, Runtime};
use bongos_workflow_model::{Event, Limits, parse};
use gpui::TestAppContext;
use tempfile::TempDir;

use crate::broker_tests::{POLL, Project, ask, lease, need, pool, timing, watch};
use crate::nodes_tests::{Bench, KEEPING, LiveRunner, SINGLE, keeping, run_id, step};
use crate::store_test_support::host;
use crate::{
    BrokerParts, PoolBroker, PoolsEvent, PoolsForChecks, PoolsNodes, ProjectStore,
};

/// A broker of the bench's project in process `host`, over the same project store (another
/// process's broker after the writer moved to it), with the bench's pools declared.
fn broker_in(cx: &mut TestAppContext, bench: &Bench, at: HostRef) -> Rc<PoolBroker> {
    let project: &Project = &bench.project;
    let (store, _) = ProjectStore::open(
        project.project_store.writer().clone(),
        bench.world.context(at),
    )
    .unwrap();
    let broker = Rc::new(PoolBroker::new(BrokerParts {
        project: project.broker.project().clone(),
        project_store: Arc::new(store),
        machine: None,
        readers: project.readers.clone(),
        definitions: None,
        disk_root: project.root.path().to_path_buf(),
        timing: timing(),
        foreground: cx.foreground_executor().clone(),
        background: cx.executor(),
        keep: None,
    }));
    let declared = broker.declare(pools(), vec![]);
    cx.run_until_parked();
    cx.foreground_executor().block_on(declared).unwrap();
    broker
}

fn pools() -> Vec<crate::PoolConfig> {
    vec![
        pool("m", PoolKind::Mutex, 1),
        keeping("h"),
        pool("q", PoolKind::Mutex, 1),
    ]
}

/// The engine host's side: its own broker, nodes and runtime, loading the window's runs.
struct HostSide {
    nodes: Rc<PoolsNodes>,
    runtime: Runtime<LiveRunner>,
    _brokers: Rc<PoolsForChecks>,
    temp: TempDir,
}

impl HostSide {
    fn new(cx: &mut TestAppContext, broker: Rc<PoolBroker>) -> HostSide {
        let brokers = PoolsForChecks::new();
        brokers.insert(broker);
        let (nodes, admission) = PoolsNodes::new(
            brokers.clone(),
            Box::new(|_| Some("p".to_string())),
            cx.foreground_executor().clone(),
        );
        let mut runtime = Runtime::new(Limits::default(), LiveRunner::default());
        runtime.set_admission(Box::new(admission));
        HostSide {
            nodes,
            runtime,
            _brokers: brokers,
            temp: TempDir::new().unwrap(),
        }
    }

    fn add(&mut self, n: u32, text: &str) {
        self.runtime
            .add(RunSpec {
                id: run_id(n),
                definition: parse(text).unwrap(),
                attempt_dir: self.temp.path().join(format!("runs/{n}/attempts/1")),
                loop_bound: 5,
            })
            .unwrap();
    }

    fn settle(&mut self, cx: &mut TestAppContext) {
        for _ in 0..4 {
            self.runtime.tick();
            cx.run_until_parked();
        }
    }

    fn started(&self, n: u32, node: &str) -> usize {
        self.runtime
            .events(&run_id(n))
            .unwrap()
            .iter()
            .filter(|event| matches!(event, Event::NodeStarted { key, .. } if key.node == node))
            .count()
    }
}

/// Every waiter row and hold of process `at` in `table`, as `(pool, owner, level)`.
fn rows_of(table: &PoolTable, at: HostRef) -> Vec<(String, String, Level)> {
    let mut rows = Vec::new();
    for (name, pool) in &table.pools {
        for holder in pool
            .holds
            .iter()
            .map(|hold| &hold.holder)
            .chain(pool.waiters.iter().map(|waiter| &waiter.holder))
        {
            if holder.host == at {
                rows.push((
                    name.clone(),
                    holder.path.owner.0.clone(),
                    holder.path.level.clone(),
                ));
            }
        }
    }
    rows
}

/// How many holders `pool` had at most at once, by the broker's grant and release events.
fn most_holders(events: &[PoolsEvent], pool: &str) -> usize {
    let (mut now, mut most) = (0usize, 0usize);
    for event in events {
        match event {
            PoolsEvent::Granted { pool: name, .. } if name == pool => {
                now += 1;
                most = most.max(now);
            }
            PoolsEvent::Released { pool: name, .. } if name == pool => {
                now = now.saturating_sub(1);
            }
            _ => {}
        }
    }
    most
}

// A node waiting for its pool in a window when the window hands over to a host leaves no waiter
// row of the window's process, nor does the run's own hold (`hold_while_waiting`) stay; the
// host's broker, loading the run, asks for the node under a new ticket and it is granted there.
#[gpui::test]
fn a_node_pool_waiting_at_the_handover_is_asked_again_and_granted_in_the_host(
    cx: &mut TestAppContext,
) {
    let mut bench = Bench::new(cx, pools());
    // A third process holds `m`, so the window's node waits for it.
    let stranger = broker_in(cx, &bench, host(3));
    let holder = watch(cx, stranger.acquire(ask("x", &[need("m")])));
    cx.run_until_parked();
    let holder = lease(&holder);
    bench.add(1, SINGLE);
    bench.add(2, KEEPING);
    bench.settle(cx);
    bench.runner().release_node(&run_id(2), "first");
    bench.settle(cx);
    assert_eq!(bench.waiters("m"), [run_id(1)]);
    assert_eq!(bench.holders("h"), [(run_id(2), Level::Run)]);
    let window_ticket = bench.table().pools["m"].waiters[0].ticket;

    // The window drains and the host takes the writer.
    let drained = bench.project.broker.drain();
    cx.run_until_parked();
    cx.foreground_executor().block_on(drained);
    assert_eq!(
        rows_of(&bench.table(), host(1)),
        [],
        "no waiter row and no run-level hold of the window's process"
    );
    assert_eq!(bench.holders("m"), [("x".to_string(), Level::Job)]);

    let host_broker = broker_in(cx, &bench, host(2));
    let mut side = HostSide::new(cx, host_broker);
    side.add(1, SINGLE);
    side.settle(cx);
    let table = bench.table();
    let waiter = &table.pools["m"].waiters[0];
    assert_eq!(waiter.holder.host, host(2));
    assert_eq!(waiter.holder.path.owner.0, run_id(1));
    assert!(waiter.ticket > window_ticket, "a new ticket");
    assert_eq!(side.started(1, "work"), 0);

    drop(holder);
    bench.world.advance(cx, POLL);
    side.settle(cx);
    assert_eq!(side.started(1, "work"), 1, "granted in the host");
    assert_eq!(bench.holders("m"), [(run_id(1), step("work"))]);
    assert_eq!(bench.table().pools["m"].holds[0].holder.host, host(2));
    assert_eq!(side.nodes.node_pools(&run_id(1), &bench_key()), ["m"]);
    assert_eq!(bench.started(1, "work"), 0, "never started in the window");
}

fn bench_key() -> bongos_workflow_model::NodeKey {
    crate::nodes_tests::key("work")
}

// A failed handover (the host dies before it writes): a node running in the window keeps its
// hold of the mutex through the drain and the take-back; a node waiting for it is given up by
// the drain, asked again under a new ticket by the take-back, and granted once the running one
// finishes. The pool never has two holders.
#[gpui::test]
fn a_failed_handover_keeps_the_running_hold_and_asks_the_waiting_node_again(
    cx: &mut TestAppContext,
) {
    let mut bench = Bench::new(cx, vec![pool("m", PoolKind::Mutex, 1)]);
    bench.add(1, SINGLE);
    bench.settle(cx);
    bench.add(2, SINGLE);
    bench.settle(cx);
    assert_eq!(bench.started(1, "work"), 1);
    assert_eq!(bench.holders("m"), [(run_id(1), step("work"))]);
    assert_eq!(bench.waiters("m"), [run_id(2)]);
    let first_ticket = bench.table().pools["m"].waiters[0].ticket;

    let drained = bench.project.broker.drain();
    cx.run_until_parked();
    cx.foreground_executor().block_on(drained);
    let table = bench.table();
    assert_eq!(table.pools["m"].holds.len(), 1);
    assert_eq!(table.pools["m"].holds[0].holder.path.owner.0, run_id(1));
    assert!(
        table.pools["m"].holds[0].holder.process.is_some(),
        "kept, bound to its live process"
    );
    assert!(table.pools["m"].waiters.is_empty(), "the waiter row went");
    let given_up = bench.project.broker.given_up();
    assert_eq!(given_up.len(), 1);
    assert_eq!(given_up[0].holder.path.owner.0, run_id(2));
    assert!(!given_up[0].held);

    // The host died: the window takes the writer back (undrain, then start).
    bench.project.broker.undrain();
    bench.project.broker.started();
    bench.settle(cx);
    assert!(bench.project.broker.given_up().is_empty());
    assert_eq!(bench.holders("m"), [(run_id(1), step("work"))]);
    assert_eq!(bench.waiters("m"), [run_id(2)]);
    assert!(
        bench.table().pools["m"].waiters[0].ticket > first_ticket,
        "asked again under a new ticket"
    );
    assert_eq!(bench.started(2, "work"), 0);

    bench.runner().release(&run_id(1));
    bench.settle(cx);
    assert_eq!(bench.started(2, "work"), 1, "granted after the running one");
    assert_eq!(bench.holders("m"), [(run_id(2), step("work"))]);
    assert!(bench.waiters("m").is_empty());
    assert_eq!(
        most_holders(&bench.project.events.borrow(), "m"),
        1,
        "never two holders"
    );
}

// A window with no timer, no waiter and no hold hands over with nothing to remove.
#[gpui::test]
fn an_empty_window_hands_over_with_nothing_to_remove(cx: &mut TestAppContext) {
    let bench = Bench::new(cx, pools());
    let before = bench.table();
    let drained = bench.project.broker.drain();
    cx.run_until_parked();
    cx.foreground_executor().block_on(drained);
    assert!(bench.project.broker.given_up().is_empty());
    let after = bench.table();
    assert_eq!(after.pools, before.pools, "no row removed");
    bench.project.broker.undrain();
    bench.project.broker.started();
    cx.run_until_parked();
    assert_eq!(bench.table().pools, before.pools, "nothing asked again");
}
