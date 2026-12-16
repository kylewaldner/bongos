//! The broker with its project pools on a remote authority (a shared state kept in memory):
//! project pools are held there and never in the project's state store, machine pools stay in
//! the machine store, and a request naming both is granted in both together.

use std::rc::Rc;
use std::sync::Arc;

use bongos_pools_model::{HostRef, PoolKind, PoolTable};
use bongos_project_repo_model::authority::RetryPolicy;
use gpui::TestAppContext;

use crate::broker_tests::{
    FakeReaders, POLL, World, ask, holds, lease, location, need, pool, timing, watch,
};
use crate::remote_test_support::{FakeRemote, InstantWaiter, engine};
use crate::store_test_support::{host, writer};
use crate::{
    BrokerParts, DEFAULT_LOCK_EXPIRY_SECONDS, LockWait, MachineStore, MachineStores, PoolBroker,
    PoolConfig, PoolStore as _, ProjectPools, ProjectRef, ProjectStore, RemotePoolStore,
};

/// One engine's broker of project `p` over `remote`.
struct Engine {
    broker: Rc<PoolBroker>,
    /// The project's own state store, which a remote authority leaves alone.
    local: Arc<ProjectStore>,
    machine: Arc<MachineStore>,
    _root: tempfile::TempDir,
}

impl Engine {
    fn local_table(&self) -> PoolTable {
        self.local.read().unwrap()
    }

    fn machine_table(&self) -> PoolTable {
        self.machine.read().unwrap()
    }
}

fn open(
    world: &World,
    cx: &mut TestAppContext,
    remote: &Arc<FakeRemote>,
    name: &str,
    at: HostRef,
    project: Vec<PoolConfig>,
    machine: Vec<PoolConfig>,
) -> Engine {
    let root = tempfile::tempdir().unwrap();
    let location = location(root.path(), "p");
    let context = world.context(at);
    let (local, _) = ProjectStore::open(writer(&location), context.clone()).unwrap();
    let local = Arc::new(local);
    let stores = MachineStores::open(
        world.machine_dir.path().to_path_buf(),
        context.clone(),
        LockWait::once(),
        "p",
    )
    .unwrap();
    let machine_store = stores.patient.clone();
    let store = RemotePoolStore::new(
        engine(name),
        remote.clone(),
        context,
        RetryPolicy::default(),
        Arc::new(InstantWaiter),
        DEFAULT_LOCK_EXPIRY_SECONDS,
    );
    let broker = Rc::new(PoolBroker::with_project_pools(
        BrokerParts {
            project: ProjectRef {
                id: "p".to_string(),
                name: "Project p".to_string(),
            },
            project_store: local.clone(),
            machine: Some(stores),
            readers: Arc::new(FakeReaders::default()),
            definitions: None,
            disk_root: root.path().to_path_buf(),
            timing: timing(),
            foreground: cx.foreground_executor().clone(),
            background: cx.executor(),
            keep: None,
        },
        ProjectPools::Remote(Arc::new(store)),
    ));
    let declared = broker.declare(project, machine);
    cx.run_until_parked();
    let outcome = cx
        .foreground_executor()
        .block_on(declared)
        .expect("declaring the pools");
    assert!(outcome.refused.is_empty(), "{outcome:?}");
    Engine {
        broker,
        local,
        machine: machine_store,
        _root: root,
    }
}

/// The owners of the holds the remote keeps for `pool`, by engine.
fn remote_engines(remote: &FakeRemote, pool: &str) -> Vec<String> {
    remote
        .holds(pool)
        .into_iter()
        .map(|(engine, _)| engine)
        .collect()
}

#[gpui::test]
fn a_project_pool_is_held_on_the_remote_and_not_in_the_project_store(cx: &mut TestAppContext) {
    let world = World::new();
    let remote = Arc::new(FakeRemote::default());
    let laptop = open(
        &world,
        cx,
        &remote,
        "laptop",
        host(1),
        vec![pool("gpu", PoolKind::Mutex, 1)],
        vec![],
    );

    let outcome = watch(cx, laptop.broker.acquire(ask("job", &[need("gpu")])));
    cx.run_until_parked();
    let held = lease(&outcome);
    assert_eq!(remote_engines(&remote, "gpu"), vec!["laptop"]);
    assert!(
        laptop.local_table().pools.is_empty(),
        "the project's state store is never written: {:?}",
        laptop.local_table()
    );

    drop(held);
    cx.run_until_parked();
    assert!(remote.holds("gpu").is_empty());
    assert!(laptop.local_table().pools.is_empty());
}

#[gpui::test]
fn two_engines_count_against_one_remote_size(cx: &mut TestAppContext) {
    let world = World::new();
    let remote = Arc::new(FakeRemote::default());
    let gpu = || vec![pool("gpu", PoolKind::Mutex, 1)];
    let laptop = open(&world, cx, &remote, "laptop", host(1), gpu(), vec![]);
    let desk = open(&world, cx, &remote, "desk", host(2), gpu(), vec![]);

    let first = watch(cx, laptop.broker.acquire(ask("first", &[need("gpu")])));
    cx.run_until_parked();
    let first = lease(&first);
    let second = watch(cx, desk.broker.acquire(ask("second", &[need("gpu")])));
    cx.run_until_parked();
    assert!(
        second.borrow().is_none(),
        "the other engine holds the only slot"
    );
    assert_eq!(remote_engines(&remote, "gpu"), vec!["laptop"]);

    drop(first);
    cx.run_until_parked();
    // The other engine sees the slot free at its next poll.
    world.advance(cx, POLL);
    let second = lease(&second);
    assert_eq!(remote_engines(&remote, "gpu"), vec!["desk"]);
    drop(second);
}

#[gpui::test]
fn a_machine_pool_stays_in_the_machine_store(cx: &mut TestAppContext) {
    let world = World::new();
    let remote = Arc::new(FakeRemote::default());
    let laptop = open(
        &world,
        cx,
        &remote,
        "laptop",
        host(1),
        vec![pool("gpu", PoolKind::Mutex, 1)],
        vec![pool("cpu", PoolKind::Slots, 2)],
    );
    let swaps = remote.swaps();

    let outcome = watch(cx, laptop.broker.acquire(ask("job", &[need("cpu")])));
    cx.run_until_parked();
    let held = lease(&outcome);
    assert_eq!(holds(&laptop.machine_table(), "cpu"), vec!["job"]);
    assert!(remote.holds("cpu").is_empty());
    assert_eq!(
        remote.swaps(),
        swaps,
        "nothing is swapped for a machine pool"
    );
    drop(held);
}

#[gpui::test]
fn a_request_of_both_scopes_is_granted_in_both_together(cx: &mut TestAppContext) {
    let world = World::new();
    let remote = Arc::new(FakeRemote::default());
    let laptop = open(
        &world,
        cx,
        &remote,
        "laptop",
        host(1),
        vec![pool("gpu", PoolKind::Mutex, 1)],
        vec![pool("cpu", PoolKind::Slots, 2)],
    );

    let outcome = watch(
        cx,
        laptop
            .broker
            .acquire(ask("job", &[need("cpu"), need("gpu")])),
    );
    cx.run_until_parked();
    let held = lease(&outcome);
    assert_eq!(remote_engines(&remote, "gpu"), vec!["laptop"]);
    assert_eq!(holds(&laptop.machine_table(), "cpu"), vec!["job"]);
    assert!(laptop.local_table().pools.is_empty());

    drop(held);
    cx.run_until_parked();
    assert!(remote.holds("gpu").is_empty());
    assert!(holds(&laptop.machine_table(), "cpu").is_empty());
}

#[gpui::test]
fn a_request_of_both_scopes_waits_in_both_while_its_project_pool_is_taken(cx: &mut TestAppContext) {
    let world = World::new();
    let remote = Arc::new(FakeRemote::default());
    let gpu = || vec![pool("gpu", PoolKind::Mutex, 1)];
    let laptop = open(
        &world,
        cx,
        &remote,
        "laptop",
        host(1),
        gpu(),
        vec![pool("cpu", PoolKind::Slots, 2)],
    );
    let desk = open(&world, cx, &remote, "desk", host(2), gpu(), vec![]);

    let taken = watch(cx, desk.broker.acquire(ask("taken", &[need("gpu")])));
    cx.run_until_parked();
    let taken = lease(&taken);
    let both = watch(
        cx,
        laptop
            .broker
            .acquire(ask("both", &[need("cpu"), need("gpu")])),
    );
    cx.run_until_parked();
    assert!(both.borrow().is_none());
    // Neither half is converted while the other cannot be.
    assert!(holds(&laptop.machine_table(), "cpu").is_empty());
    assert_eq!(remote_engines(&remote, "gpu"), vec!["desk"]);

    drop(taken);
    cx.run_until_parked();
    world.advance(cx, POLL);
    let both = lease(&both);
    assert_eq!(remote_engines(&remote, "gpu"), vec!["laptop"]);
    assert_eq!(holds(&laptop.machine_table(), "cpu"), vec!["both"]);
    drop(both);
}

#[gpui::test]
fn try_now_leaves_a_remote_project_pool_to_the_queue(cx: &mut TestAppContext) {
    let world = World::new();
    let remote = Arc::new(FakeRemote::default());
    let laptop = open(
        &world,
        cx,
        &remote,
        "laptop",
        host(1),
        vec![pool("gpu", PoolKind::Mutex, 1)],
        vec![pool("cpu", PoolKind::Slots, 2)],
    );
    assert!(laptop.broker.try_now(ask("now", &[need("gpu")])).is_none());
    assert!(remote.holds("gpu").is_empty());
    // A machine pool alone is still granted at once.
    let held = laptop.broker.try_now(ask("now", &[need("cpu")]));
    assert!(held.is_some());
    assert_eq!(holds(&laptop.machine_table(), "cpu"), vec!["now"]);
}

#[gpui::test]
fn an_unreachable_remote_is_tried_again_at_the_next_poll(cx: &mut TestAppContext) {
    let world = World::new();
    let remote = Arc::new(FakeRemote::default());
    let laptop = open(
        &world,
        cx,
        &remote,
        "laptop",
        host(1),
        vec![pool("gpu", PoolKind::Mutex, 1)],
        vec![],
    );
    remote.set_unreachable(true);
    let outcome = watch(cx, laptop.broker.acquire(ask("job", &[need("gpu")])));
    cx.run_until_parked();
    assert!(outcome.borrow().is_none(), "nothing is granted or refused");

    remote.set_unreachable(false);
    world.advance(cx, POLL);
    let held = lease(&outcome);
    assert_eq!(remote_engines(&remote, "gpu"), vec!["laptop"]);
    drop(held);
}
