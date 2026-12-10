//! Pool waiters and holds across a handover of the writer: a window drains and hands over to a
//! host, or takes the writer back when the host dies. Feature 20's runtime with its scripted
//! runner over real brokers and stores in temporary directories; the liveness of every process
//! and the clock are the test's; nothing sleeps.

use std::cell::Cell;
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
use crate::{BrokerParts, PoolBroker, PoolStore as _, PoolsForChecks, PoolsNodes, ProjectStore};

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

/// The most holders `pool` had in the project store, read after every event of `broker` from
/// now on.
fn watch_holders(broker: &PoolBroker, store: Arc<ProjectStore>, pool: &str) -> Rc<Cell<usize>> {
    let most = Rc::new(Cell::new(0));
    let seen = most.clone();
    let pool = pool.to_string();
    broker.subscribe(move |_| {
        let holders = store.read().unwrap().pools[&pool].holds.len();
        seen.set(seen.get().max(holders));
    });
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
    let most = watch_holders(
        &bench.project.broker,
        bench.project.project_store.clone(),
        "m",
    );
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
    assert_eq!(most.get(), 1, "never two holders");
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

// A start after a finished handover opens a fresh broker in place of the drained one, which is
// closed even while a clone of it lives: a key the drain gave up while it waited is asked of the
// fresh broker, and so is the run's own hold the drain gave up, at `Level::Run`.
#[gpui::test]
fn a_fresh_broker_after_a_finished_handover_asks_what_the_drain_gave_up(cx: &mut TestAppContext) {
    let mut bench = Bench::new(cx, pools());
    let stranger = broker_in(cx, &bench, host(3));
    let holder = watch(cx, stranger.acquire(ask("x", &[need("m")])));
    cx.run_until_parked();
    let holder = lease(&holder);
    bench.add(1, SINGLE);
    bench.add(2, KEEPING);
    bench.settle(cx);
    bench.runner().release_node(&run_id(2), "first");
    bench.settle(cx);
    assert_eq!(bench.holders("h"), [(run_id(2), Level::Run)]);

    let drained = bench.project.broker.drain();
    cx.run_until_parked();
    cx.foreground_executor().block_on(drained);
    assert_eq!(rows_of(&bench.table(), host(1)), []);

    // The host wrote and let the writer go; this process writes again, with a fresh broker.
    let old = bench.brokers.remove("p").unwrap();
    assert!(!crate::keeps_broker_on_start(&old));
    old.close();
    assert!(old.given_up().is_empty());
    drop(old);
    cx.run_until_parked();
    let fresh = broker_in(cx, &bench, host(1));
    bench.brokers.insert(fresh);
    bench.settle(cx);
    assert_eq!(bench.waiters("m"), [run_id(1)], "asked of the fresh broker");
    assert_eq!(
        bench.holders("h"),
        [(run_id(2), Level::Run)],
        "the run holds its pool again"
    );
    assert_eq!(bench.nodes.run_pools(&run_id(2)), ["h"]);
    assert_eq!(bench.started(1, "work"), 0);

    drop(holder);
    bench.world.advance(cx, POLL);
    bench.settle(cx);
    assert_eq!(bench.started(1, "work"), 1);
    assert_eq!(bench.holders("m"), [(run_id(1), step("work"))]);

    bench.runtime.cancel(&run_id(2)).unwrap();
    bench.settle(cx);
    assert!(bench.holders("h").is_empty(), "released at the run's end");
}

// A drain cancelled at once (the take-back right after the drain was asked) with keys of several
// runs, some waiting and one running, in a seeded order of finishing: the pool never has two
// holders and every run's node runs exactly once.
#[gpui::test]
fn handover_take_back_in_any_order_never_doubles_a_holder(cx: &mut TestAppContext) {
    for seed in 0..8u64 {
        let mut bench = Bench::new(cx, vec![pool("m", PoolKind::Mutex, 1)]);
        let most = watch_holders(
            &bench.project.broker,
            bench.project.project_store.clone(),
            "m",
        );
        let runs = 4u32;
        for n in 1..=runs {
            bench.add(n, SINGLE);
        }
        bench.settle(cx);
        let mut rng = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let mut next = move || {
            rng = rng
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            rng >> 33
        };
        // Every round: maybe a drain and take-back, then the holder finishes.
        for _ in 0..runs {
            if next() % 2 == 0 {
                let drained = bench.project.broker.drain();
                cx.run_until_parked();
                cx.foreground_executor().block_on(drained);
                bench.project.broker.undrain();
                bench.project.broker.started();
                bench.settle(cx);
            }
            let holder = bench.holders("m");
            assert!(holder.len() <= 1, "seed {seed}: {holder:?}");
            if let Some((owner, _)) = holder.first() {
                let owner = owner.clone();
                bench.runner().release(&owner);
            }
            bench.settle(cx);
        }
        for n in 1..=runs {
            assert_eq!(bench.started(n, "work"), 1, "seed {seed}: run {n}");
        }
        assert!(most.get() <= 1, "seed {seed}: never two holders");
        assert!(bench.holders("m").is_empty(), "seed {seed}");
    }
}

// A run cancelled while the drain holds its waiting key given up is not asked again by the
// take-back: its wait went once, with the run.
#[gpui::test]
fn handover_a_run_cancelled_while_given_up_is_not_asked_again(cx: &mut TestAppContext) {
    let mut bench = Bench::new(cx, vec![pool("m", PoolKind::Mutex, 1)]);
    bench.add(1, SINGLE);
    bench.settle(cx);
    bench.add(2, SINGLE);
    bench.settle(cx);
    let drained = bench.project.broker.drain();
    cx.run_until_parked();
    cx.foreground_executor().block_on(drained);
    assert_eq!(bench.project.broker.given_up().len(), 1);

    bench.runtime.cancel(&run_id(2)).unwrap();
    bench.settle(cx);
    assert!(
        bench.project.broker.given_up().is_empty(),
        "the cancelled run's wait left the list"
    );
    bench.project.broker.undrain();
    bench.project.broker.started();
    bench.settle(cx);
    assert!(bench.waiters("m").is_empty(), "nothing asked again");
    bench.runner().release(&run_id(1));
    bench.settle(cx);
    assert!(bench.holders("m").is_empty());
    assert_eq!(bench.started(2, "work"), 0);
}
