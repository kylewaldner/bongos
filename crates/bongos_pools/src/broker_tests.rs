//! The broker against real stores in temporary directories, with the liveness of every process,
//! the clock and the guard readings decided by the test. Time moves only when the test advances
//! both the executor's clock and the stores' clock. The fixtures are in [`crate::test_support`].

pub(crate) use crate::test_support::*;

use std::fs::OpenOptions;
use std::os::fd::AsRawFd as _;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bongos_pools_model::{
    Blocked, GuardCheck, GuardValue, Level, Need, NeedMode, OwnerEdge, OwnerKey, PoolKind,
    PoolTable,
};
use bongos_workflow::process::ProcessRecord;
use gpui::TestAppContext;

use crate::store_test_support::host;
use crate::{
    LOCK_FILE, Lease, PoolConfig, PoolsEvent, Refused, ReleaseWhy, Request, ScriptOutput, Waiting,
};

pub(crate) fn holds(table: &PoolTable, pool: &str) -> Vec<String> {
    table.pools[pool]
        .holds
        .iter()
        .map(|hold| hold.holder.path.owner.0.clone())
        .collect()
}

pub(crate) fn waiters(table: &PoolTable, pool: &str) -> Vec<String> {
    table.pools[pool]
        .waiters
        .iter()
        .map(|waiter| waiter.holder.path.owner.0.clone())
        .collect()
}

/// The project's table and the machine's, as the stores hold them now.
pub(crate) fn read(project: &Project) -> (PoolTable, PoolTable) {
    use crate::PoolStore as _;
    (
        project.project_store.read().unwrap(),
        project.machine.read().unwrap(),
    )
}

#[gpui::test]
fn a_request_with_no_needs_is_granted_without_a_store(cx: &mut TestAppContext) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![pool("db", PoolKind::Mutex, 1)],
        vec![],
    );
    let outcome = watch(cx, a.broker.acquire(ask("job", &[])));
    cx.run_until_parked();
    let lease = lease(&outcome);
    assert!(lease.hold_ids().is_empty());
}

#[gpui::test]
fn dropping_a_waiting_removes_its_rows_and_the_next_waiter_is_granted(cx: &mut TestAppContext) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![pool("db", PoolKind::Mutex, 1)],
        vec![],
    );
    let first = watch(cx, a.broker.acquire(ask("first", &[need("db")])));
    cx.run_until_parked();
    let first = lease(&first);
    let second = a.broker.acquire(ask("second", &[need("db")]));
    let third = watch(cx, a.broker.acquire(ask("third", &[need("db")])));
    cx.run_until_parked();
    assert_eq!(waiters(&read(&a).0, "db"), vec!["second", "third"]);
    assert_eq!(second.status().position, 1);

    drop(second);
    cx.run_until_parked();
    assert_eq!(waiters(&read(&a).0, "db"), vec!["third"]);

    drop(first);
    cx.run_until_parked();
    let third = lease(&third);
    assert_eq!(holds(&read(&a).0, "db"), vec!["third"]);
    drop(third);
    cx.run_until_parked();
    assert!(holds(&read(&a).0, "db").is_empty());
}

#[gpui::test]
fn a_wait_dropped_after_its_grant_releases_the_grant(cx: &mut TestAppContext) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![pool("db", PoolKind::Mutex, 1)],
        vec![],
    );
    // Granted while nobody awaits it: the lease sits in the channel.
    let waiting = a.broker.acquire(ask("job", &[need("db")]));
    cx.run_until_parked();
    assert_eq!(holds(&read(&a).0, "db"), vec!["job"]);
    drop(waiting);
    cx.run_until_parked();
    assert!(holds(&read(&a).0, "db").is_empty());

    // Dropped while its enqueue was still in flight: nothing stays.
    let waiting = a.broker.acquire(ask("late", &[need("db")]));
    drop(waiting);
    cx.run_until_parked();
    let table = read(&a).0;
    assert!(holds(&table, "db").is_empty());
    assert!(waiters(&table, "db").is_empty());
}

#[gpui::test]
fn a_lease_bound_and_dropped_at_once_leaves_nothing(cx: &mut TestAppContext) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![pool("db", PoolKind::Mutex, 1)],
        vec![],
    );
    let outcome = watch(cx, a.broker.acquire(ask("job", &[need("db")])));
    cx.run_until_parked();
    let lease = lease(&outcome);
    // The bind and the release are both in flight; the release comes last.
    lease.bind_process(ProcessRecord {
        pid: 300,
        start_time: 1_300,
    });
    drop(lease);
    cx.run_until_parked();
    assert!(holds(&read(&a).0, "db").is_empty());
}

#[gpui::test]
fn a_pruned_hold_is_released_once_and_its_late_drop_does_nothing(cx: &mut TestAppContext) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![pool("db", PoolKind::Mutex, 1)],
        vec![],
    );
    let outcome = watch(cx, a.broker.acquire(ask("job", &[need("db")])));
    cx.run_until_parked();
    let held = lease(&outcome);
    held.bind_process(ProcessRecord {
        pid: 700,
        start_time: 1_700,
    });
    cx.run_until_parked();
    world.live.kill(700);
    world.advance(cx, POLL);
    assert!(
        holds(&read(&a).0, "db").is_empty(),
        "pruned within one poll"
    );
    assert!(a.events.borrow().iter().any(|event| matches!(
        event,
        PoolsEvent::Released {
            why: ReleaseWhy::Dead,
            ..
        }
    )));
    // A process record for the pruned hold binds nothing; the late drop releases nothing.
    held.bind_process(ProcessRecord {
        pid: 701,
        start_time: 1_701,
    });
    let next = watch(cx, a.broker.acquire(ask("next", &[need("db")])));
    cx.run_until_parked();
    let next = lease(&next);
    drop(held);
    cx.run_until_parked();
    assert_eq!(holds(&read(&a).0, "db"), vec!["next"]);
    drop(next);
}

#[gpui::test]
fn try_now_never_jumps_a_queued_or_unwritten_waiter(cx: &mut TestAppContext) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![pool("cpu", PoolKind::Slots, 2)],
        vec![],
    );
    let first = watch(cx, a.broker.acquire(ask("first", &[need("cpu")])));
    cx.run_until_parked();
    let _first = lease(&first);
    let two = Need {
        count: Some(2),
        ..need("cpu")
    };
    let _big = a.broker.acquire(ask("big", &[two]));
    // Asked but not written yet: a free slot is still not taken.
    assert!(a.broker.try_now(ask("part", &[need("cpu")])).is_none());
    cx.run_until_parked();
    assert_eq!(waiters(&read(&a).0, "cpu"), vec!["big"]);
    // Queued: one slot is free, but the waiter is first.
    assert!(a.broker.try_now(ask("part", &[need("cpu")])).is_none());
    assert_eq!(holds(&read(&a).0, "cpu"), vec!["first"]);
}

#[gpui::test]
fn try_now_answers_not_now_while_another_process_holds_the_machine_lock(cx: &mut TestAppContext) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![],
        vec![pool("gpu", PoolKind::Slots, 1)],
    );
    let lock = lock_machine(&world);
    assert!(a.broker.try_now(ask("part", &[need("gpu")])).is_none());
    drop(lock);
    let lease = a
        .broker
        .try_now(ask("part", &[need("gpu")]))
        .expect("free now");
    assert_eq!(lease.hold_ids().len(), 1);
}

#[gpui::test]
fn two_brokers_share_a_machine_pool_and_each_converts_only_its_own(cx: &mut TestAppContext) {
    let world = World::new();
    let gpu = || vec![pool("gpu", PoolKind::Slots, 1)];
    let a = world.project(cx, "a", host(1), vec![], gpu());
    let b = world.project(cx, "b", host(2), vec![], gpu());
    let first = watch(cx, a.broker.acquire(ask("a-job", &[need("gpu")])));
    cx.run_until_parked();
    let first = lease(&first);
    let second = watch(cx, b.broker.acquire(ask("b-job", &[need("gpu")])));
    cx.run_until_parked();
    assert!(second.borrow().is_none());

    drop(first);
    cx.run_until_parked();
    let machine = read(&a).1;
    assert!(holds(&machine, "gpu").is_empty());
    assert_eq!(
        waiters(&machine, "gpu"),
        vec!["b-job"],
        "the first broker never converts the second's waiter"
    );
    world.advance(cx, POLL);
    let second = lease(&second);
    assert_eq!(holds(&read(&b).1, "gpu"), vec!["b-job"]);
    drop(second);
}

#[gpui::test]
fn acquire_answers_at_once_while_another_process_holds_the_machine_lock(cx: &mut TestAppContext) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![],
        vec![pool("gpu", PoolKind::Slots, 1)],
    );
    let lock = lock_machine(&world);
    // The call returns a wait at once; queuing waits for the lock in the background.
    let waiting = a.broker.acquire(ask("job", &[need("gpu")]));
    let status = waiting.status_source();
    let outcome = watch(cx, waiting);
    cx.run_until_parked();
    assert!(
        outcome.borrow().is_none(),
        "nothing resolves while the lock is busy"
    );
    assert_eq!(status.status().position, 0, "not written yet");
    assert!(waiters(&read(&a).1, "gpu").is_empty());
    drop(lock);
    world.advance(cx, POLL);
    let lease = lease(&outcome);
    assert_eq!(lease.hold_ids().len(), 1);
    assert_eq!(holds(&read(&a).1, "gpu"), vec!["job"]);
}

#[gpui::test]
fn a_machine_pool_another_project_set_with_another_kind_is_refused(cx: &mut TestAppContext) {
    let world = World::new();
    let _a = world.project(
        cx,
        "a",
        host(1),
        vec![],
        vec![pool("gpu", PoolKind::Slots, 2)],
    );
    let (b, outcome) = world.project_declared(
        cx,
        "b",
        host(2),
        vec![],
        vec![pool("gpu", PoolKind::Mutex, 1)],
    );
    assert_eq!(outcome.refused.len(), 1);
    let refused = watch(cx, b.broker.acquire(ask("job", &[need("gpu")])));
    cx.run_until_parked();
    match refused.borrow_mut().take() {
        Some(Err(Refused::KindClash { pool, set_by, text })) => {
            assert_eq!(pool, "gpu");
            assert_eq!(set_by.map(|project| project.id), Some("a".to_string()));
            assert_eq!(text, outcome.refused[0].to_string());
        }
        other => panic!("expected a kind clash, got {other:?}"),
    }
    assert!(b.broker.try_now(ask("part", &[need("gpu")])).is_none());
    assert!(waiters(&read(&b).1, "gpu").is_empty());
}

#[gpui::test]
fn two_brokers_of_one_process_never_convert_each_others_waiters(cx: &mut TestAppContext) {
    let world = World::new();
    let gpu = || vec![pool("gpu", PoolKind::Slots, 1)];
    // Both brokers run in the same process: one host.
    let a = world.project(cx, "a", host(1), vec![], gpu());
    let b = world.project(cx, "b", host(1), vec![], gpu());

    // A transaction of the first broker (the release of its hold) leaves the second's waiter for
    // the second broker, which converts it at its next poll.
    let first = watch(cx, a.broker.acquire(ask("a-job", &[need("gpu")])));
    cx.run_until_parked();
    let first = lease(&first);
    let second = watch(cx, b.broker.acquire(ask("b-job", &[need("gpu")])));
    cx.run_until_parked();
    drop(first);
    cx.run_until_parked();
    let machine = read(&a).1;
    assert!(holds(&machine, "gpu").is_empty());
    assert_eq!(waiters(&machine, "gpu"), vec!["b-job"]);
    world.advance(cx, POLL);
    let second = lease(&second);
    assert_eq!(holds(&read(&b).1, "gpu"), vec!["b-job"]);
    drop(second);
    cx.run_until_parked();

    // The first broker's drain (whose transaction removes its unbound hold) leaves the second's
    // waiter for the second broker too.
    let held = watch(cx, a.broker.acquire(ask("a-held", &[need("gpu")])));
    cx.run_until_parked();
    let _held = lease(&held);
    let next = watch(cx, b.broker.acquire(ask("b-next", &[need("gpu")])));
    cx.run_until_parked();
    let drained = a.broker.drain();
    cx.run_until_parked();
    cx.foreground_executor().block_on(drained);
    let machine = read(&a).1;
    assert!(holds(&machine, "gpu").is_empty(), "{machine:?}");
    assert_eq!(waiters(&machine, "gpu"), vec!["b-next"]);
    world.advance(cx, POLL);
    let next = lease(&next);
    assert_eq!(holds(&read(&b).1, "gpu"), vec!["b-next"]);
    drop(next);
    cx.run_until_parked();
    assert!(holds(&read(&b).1, "gpu").is_empty());
}

#[gpui::test]
fn a_machine_guard_uses_the_set_by_figure_and_one_stored_reading(cx: &mut TestAppContext) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![],
        vec![guarded(
            "ram",
            PoolKind::Guard,
            GuardCheck::FreeMemoryGb(12.0),
        )],
    );
    let b = world.project(
        cx,
        "b",
        host(2),
        vec![],
        vec![guarded(
            "ram",
            PoolKind::Guard,
            GuardCheck::FreeMemoryGb(4.0),
        )],
    );
    *a.readers.memory.lock().unwrap() = Some(10 * GIB);
    *b.readers.memory.lock().unwrap() = Some(10 * GIB);
    let a_wait = a.broker.acquire(ask("a-job", &[need("ram")]));
    cx.run_until_parked();
    let b_wait = b.broker.acquire(ask("b-job", &[need("ram")]));
    cx.run_until_parked();
    assert_eq!(a.readers.memory_reads.load(Ordering::SeqCst), 1);
    assert_eq!(
        b.readers.memory_reads.load(Ordering::SeqCst),
        0,
        "the stored reading is fresh: the second broker reads nothing"
    );
    for waiting in [&a_wait, &b_wait] {
        match waiting.status().blocked {
            Some(Blocked::Guard {
                reading: GuardValue::FreeMemoryGb(value),
                threshold: GuardCheck::FreeMemoryGb(figure),
                ..
            }) => {
                assert!((value - 10.0).abs() < 1e-9);
                assert_eq!(figure, 12.0, "the figure of the project that set the pool");
            }
            other => panic!("expected the guard, got {other:?}"),
        }
    }
}

#[gpui::test]
fn release_and_cancel_of_a_mixed_request_remove_both_halves(cx: &mut TestAppContext) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![pool("db", PoolKind::Mutex, 1)],
        vec![pool("gpu", PoolKind::Slots, 1)],
    );
    let both = [need("gpu"), need("db")];
    let mixed = watch(cx, a.broker.acquire(ask("mixed", &both)));
    cx.run_until_parked();
    let mixed = lease(&mixed);
    let (project, machine) = read(&a);
    assert_eq!(holds(&project, "db"), vec!["mixed"]);
    assert_eq!(holds(&machine, "gpu"), vec!["mixed"]);
    drop(mixed);
    cx.run_until_parked();
    let (project, machine) = read(&a);
    assert!(holds(&project, "db").is_empty());
    assert!(holds(&machine, "gpu").is_empty());

    // Cancelled while waiting: both halves go, and the machine pool is not blocked by a lone half.
    let db = watch(cx, a.broker.acquire(ask("db-only", &[need("db")])));
    cx.run_until_parked();
    let db = lease(&db);
    let waiting = a.broker.acquire(ask("mixed", &both));
    cx.run_until_parked();
    let (project, machine) = read(&a);
    assert_eq!(waiters(&project, "db"), vec!["mixed"]);
    assert_eq!(waiters(&machine, "gpu"), vec!["mixed"]);
    assert!(machine.pools["gpu"].waiters[0].mixed);
    assert!(project.pools["db"].waiters[0].mixed);
    drop(waiting);
    cx.run_until_parked();
    let (project, machine) = read(&a);
    assert!(waiters(&project, "db").is_empty());
    assert!(waiters(&machine, "gpu").is_empty());
    let gpu = watch(cx, a.broker.acquire(ask("gpu-only", &[need("gpu")])));
    cx.run_until_parked();
    let _gpu = lease(&gpu);
    drop(db);
}

#[gpui::test]
fn a_mixed_grant_whose_machine_write_failed_is_completed_by_a_retry(cx: &mut TestAppContext) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![pool("db", PoolKind::Mutex, 1)],
        vec![pool("gpu", PoolKind::Slots, 1)],
    );
    let db = watch(cx, a.broker.acquire(ask("db-only", &[need("db")])));
    cx.run_until_parked();
    let db = lease(&db);
    let mixed = watch(
        cx,
        a.broker.acquire(ask("mixed", &[need("gpu"), need("db")])),
    );
    cx.run_until_parked();
    assert!(mixed.borrow().is_none());

    // The release commits in the project store, converting the project half; machine.toml is not
    // written. The retry converts the machine half before anything is released.
    a.machine.fail_next_write.store(true, Ordering::SeqCst);
    drop(db);
    cx.run_until_parked();
    let mixed = lease(&mixed);
    assert_eq!(mixed.hold_ids().len(), 2);
    let (project, machine) = read(&a);
    assert_eq!(holds(&project, "db"), vec!["mixed"]);
    assert_eq!(holds(&machine, "gpu"), vec!["mixed"]);
    drop(mixed);
    cx.run_until_parked();
    let (project, machine) = read(&a);
    assert!(holds(&project, "db").is_empty());
    assert!(holds(&machine, "gpu").is_empty());
}

#[gpui::test]
fn a_mixed_request_whose_first_machine_write_failed_is_queued_again(cx: &mut TestAppContext) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![pool("db", PoolKind::Mutex, 1)],
        vec![pool("gpu", PoolKind::Slots, 1)],
    );
    // The enqueue commits in the project store (granting the project half there) and fails to
    // write machine.toml; the retry writes it with no change. The request is queued again, not
    // refused.
    a.machine.fail_next_write.store(true, Ordering::SeqCst);
    let mixed = watch(
        cx,
        a.broker.acquire(ask("mixed", &[need("gpu"), need("db")])),
    );
    cx.run_until_parked();
    let mixed = lease(&mixed);
    assert_eq!(mixed.hold_ids().len(), 2);
    let (project, machine) = read(&a);
    assert_eq!(holds(&project, "db"), vec!["mixed"]);
    assert_eq!(holds(&machine, "gpu"), vec!["mixed"]);
    assert!(waiters(&project, "db").is_empty());
    assert!(waiters(&machine, "gpu").is_empty());
    drop(mixed);
    cx.run_until_parked();
    let (project, machine) = read(&a);
    assert!(holds(&project, "db").is_empty());
    assert!(holds(&machine, "gpu").is_empty());
}

fn step(owner: &str, key: &str, needs: &[Need]) -> Request {
    Request {
        needs: needs.to_vec(),
        holder: holder(
            owner,
            Level::Step {
                key: key.to_string(),
            },
        ),
    }
}

#[gpui::test]
fn a_cross_project_deadlock_through_a_mixed_request_is_refused(cx: &mut TestAppContext) {
    let world = World::new();
    let machine = || {
        vec![
            pool("gpu", PoolKind::Mutex, 1),
            pool("ssd", PoolKind::Mutex, 1),
        ]
    };
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![pool("db", PoolKind::Mutex, 1)],
        machine(),
    );
    let b = world.project(cx, "b", host(2), vec![], machine());

    // b's job y holds ssd; a's job q holds db, and a step of q waits for ssd.
    let y = watch(cx, b.broker.acquire(ask("y", &[need("ssd")])));
    cx.run_until_parked();
    let _y = lease(&y);
    let q = watch(cx, a.broker.acquire(ask("q", &[need("db")])));
    cx.run_until_parked();
    let _q = lease(&q);
    let _q_step = a.broker.acquire(step("q", "copy", &[need("ssd")]));
    cx.run_until_parked();
    // a's mixed request m waits first in gpu, and for db, which q holds.
    let m = a.broker.acquire(ask("m", &[need("gpu"), need("db")]));
    cx.run_until_parked();
    let machine_table = read(&a).1;
    assert_eq!(waiters(&machine_table, "gpu"), vec!["m"]);
    assert!(
        machine_table.edges.iter().any(|edge| {
            edge.from.holder.path.owner.0 == "m" && edge.to.holder.path.owner.0 == "q"
        }),
        "m's project side is written: {:?}",
        machine_table.edges
    );

    // A step of y asking for gpu would wait behind m, which waits (through a's db) for q's step,
    // which waits for y's ssd: b sees the cycle only through the written edges.
    let closing = watch(cx, b.broker.acquire(step("y", "train", &[need("gpu")])));
    cx.run_until_parked();
    match closing.borrow_mut().take() {
        Some(Err(Refused::Deadlock { cycle })) => {
            let owners: Vec<&str> = cycle
                .iter()
                .map(|link| link.path.owner.0.as_str())
                .collect();
            assert!(owners.contains(&"m") && owners.contains(&"q"), "{cycle:?}");
        }
        other => panic!("expected a deadlock, got {other:?}"),
    }
    assert_eq!(waiters(&read(&b).1, "gpu"), vec!["m"]);

    // Once m waits no more its edges go, and the same request just waits.
    drop(m);
    cx.run_until_parked();
    assert!(read(&a).1.edges.is_empty());
    let waits = b.broker.acquire(step("y", "train", &[need("gpu")]));
    let waits = watch(cx, waits);
    cx.run_until_parked();
    let _gpu = lease(&waits);
}

#[gpui::test]
fn a_mixed_waiter_first_too_long_moves_back_behind_a_waiter_it_blocks(cx: &mut TestAppContext) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![pool("db", PoolKind::Mutex, 1)],
        vec![pool("gpu", PoolKind::Mutex, 1)],
    );
    let b = world.project(
        cx,
        "b",
        host(2),
        vec![],
        vec![pool("gpu", PoolKind::Mutex, 1)],
    );
    let db = watch(cx, a.broker.acquire(ask("db-only", &[need("db")])));
    cx.run_until_parked();
    let db = lease(&db);
    let mixed = watch(
        cx,
        a.broker.acquire(ask("mixed", &[need("gpu"), need("db")])),
    );
    cx.run_until_parked();
    let ticket = |table: &PoolTable| table.pools["gpu"].waiters[0].ticket;
    let first_ticket = ticket(&read(&a).1);

    // Nobody waits behind it: it keeps its place however long it is first.
    world.advance(cx, MIXED_HEAD * 2);
    assert_eq!(waiters(&read(&a).1, "gpu"), vec!["mixed"]);
    assert_eq!(ticket(&read(&a).1), first_ticket);

    // Another project's request is blocked behind it: at the next poll it moves back, and the
    // other project's broker converts its waiter.
    let other = watch(cx, b.broker.acquire(ask("b-job", &[need("gpu")])));
    cx.run_until_parked();
    assert!(other.borrow().is_none());
    world.advance(cx, POLL * 2);
    let other = lease(&other);
    let machine = read(&a).1;
    assert_eq!(holds(&machine, "gpu"), vec!["b-job"]);
    assert_eq!(waiters(&machine, "gpu"), vec!["mixed"]);
    assert!(
        ticket(&machine) > first_ticket,
        "queued again with a new ticket"
    );
    assert!(mixed.borrow().is_none(), "the mixed request still waits");

    // Both its halves are granted once both pools are free.
    drop((other, db));
    cx.run_until_parked();
    world.advance(cx, POLL);
    let mixed = lease(&mixed);
    assert_eq!(mixed.hold_ids().len(), 2);
}

#[gpui::test]
fn a_mixed_waiter_whose_project_half_is_free_is_granted_not_moved_back(cx: &mut TestAppContext) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![pool("db", PoolKind::Mutex, 1)],
        vec![pool("gpu", PoolKind::Mutex, 1)],
    );
    let b = world.project(
        cx,
        "b",
        host(2),
        vec![],
        vec![pool("gpu", PoolKind::Mutex, 1)],
    );
    // db is held through another broker of the project, which has no machine store: its release
    // is a transaction of the project store alone, granting nothing to the mixed request.
    let project_only = Rc::new(world.bare_broker(cx, &a));
    let declared = project_only.declare(vec![pool("db", PoolKind::Mutex, 1)], vec![]);
    cx.run_until_parked();
    cx.foreground_executor().block_on(declared).unwrap();
    let db = watch(cx, project_only.acquire(ask("db-only", &[need("db")])));
    cx.run_until_parked();
    let db = lease(&db);
    let mixed = watch(
        cx,
        a.broker.acquire(ask("mixed", &[need("gpu"), need("db")])),
    );
    cx.run_until_parked();

    // It is first in gpu past the interval, another host's request queues behind it, and db is
    // released before the next poll: its project half no longer blocks it.
    world.advance(cx, MIXED_HEAD * 2);
    let other = watch(cx, b.broker.acquire(ask("b-job", &[need("gpu")])));
    cx.run_until_parked();
    drop(db);
    cx.run_until_parked();
    assert!(holds(&read(&a).0, "db").is_empty());
    assert!(mixed.borrow().is_none(), "nothing granted it yet");
    world.advance(cx, POLL);

    let mixed = lease(&mixed);
    assert_eq!(mixed.hold_ids().len(), 2, "granted whole");
    let machine = read(&a).1;
    assert_eq!(holds(&machine, "gpu"), vec!["mixed"]);
    assert_eq!(waiters(&machine, "gpu"), vec!["b-job"]);
    assert!(other.borrow().is_none(), "the later waiter still waits");
}

#[gpui::test]
fn a_failing_guard_keeps_a_request_waiting_and_a_passing_one_admits_it(cx: &mut TestAppContext) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![guarded(
            "ram",
            PoolKind::Guard,
            GuardCheck::FreeMemoryGb(12.0),
        )],
        vec![],
    );
    *a.readers.memory.lock().unwrap() = Some(9 * GIB);
    let waiting = a.broker.acquire(ask("job", &[need("ram")]));
    let status = waiting.status_source();
    let outcome = watch(cx, waiting);
    cx.run_until_parked();
    let text = status.status().blocked_text().unwrap();
    assert_eq!(text, "guard on ram failed (9.0 GB, needs 12 GB)");
    world.advance(cx, Duration::from_secs(4));
    assert!(
        outcome.borrow().is_none(),
        "no new reading before the interval"
    );

    *a.readers.memory.lock().unwrap() = Some(20 * GIB);
    world.advance(cx, Duration::from_secs(1));
    let lease = lease(&outcome);
    assert!(lease.hold_ids().is_empty(), "a guard pool records no hold");
}

#[gpui::test]
fn a_script_guard_that_cannot_run_fails_with_its_reason(cx: &mut TestAppContext) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![guarded(
            "net",
            PoolKind::Guard,
            GuardCheck::Script("pools/net.sh".to_string()),
        )],
        vec![],
    );
    *a.readers.script.lock().unwrap() = Some(Err(
        "guard script pools/net.sh timed out after 30 s".to_string()
    ));
    let waiting = a.broker.acquire(ask("job", &[need("net")]));
    cx.run_until_parked();
    let status = waiting.status();
    assert!(matches!(
        status.blocked,
        Some(Blocked::Guard {
            reading: GuardValue::ScriptExit(-1),
            ..
        })
    ));
    assert_eq!(
        status.guard_note.as_deref(),
        Some("guard script pools/net.sh timed out after 30 s")
    );
}

#[gpui::test]
fn requests_are_refused_for_an_undeclared_pool_and_an_own_incompatible_hold(
    cx: &mut TestAppContext,
) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![pool("jobs", PoolKind::Rw, 1)],
        vec![],
    );
    let undeclared = watch(cx, a.broker.acquire(ask("job", &[need("nope")])));
    cx.run_until_parked();
    assert_eq!(
        undeclared
            .borrow_mut()
            .take()
            .unwrap()
            .unwrap_err()
            .to_string(),
        "pool `nope` is not declared in pools/pools.toml"
    );

    let job = watch(cx, a.broker.acquire(ask("run-1", &[need("jobs")])));
    cx.run_until_parked();
    let _job = lease(&job);
    let exclusive = Need {
        mode: Some(NeedMode::Exclusive),
        ..need("jobs")
    };
    let step = Request {
        needs: vec![exclusive],
        holder: holder(
            "run-1",
            Level::Step {
                key: "merge".to_string(),
            },
        ),
    };
    let refused = watch(cx, a.broker.acquire(step));
    cx.run_until_parked();
    assert_eq!(
        refused
            .borrow_mut()
            .take()
            .unwrap()
            .unwrap_err()
            .to_string(),
        "holder run-1 holds `jobs` shared; it cannot also wait for it exclusive"
    );
    // A shared request inside the run is covered by the run's own hold.
    let shared = Request {
        needs: vec![need("jobs")],
        holder: holder(
            "run-1",
            Level::Step {
                key: "build".to_string(),
            },
        ),
    };
    let generation = {
        use crate::PoolStore as _;
        a.project_store.read().unwrap();
        a.project_store.generation()
    };
    let covered = watch(cx, a.broker.acquire(shared));
    cx.run_until_parked();
    let covered = lease(&covered);
    assert_eq!(covered.satisfied(), ["jobs".to_string()]);
    assert!(covered.hold_ids().is_empty());
    {
        use crate::PoolStore as _;
        a.project_store.read().unwrap();
        assert_eq!(
            a.project_store.generation(),
            generation,
            "granted without touching a store"
        );
    }
    drop(covered);
    cx.run_until_parked();
    assert_eq!(holds(&read(&a).0, "jobs"), vec!["run-1"]);
}

#[gpui::test]
fn a_drain_keeps_a_live_bound_hold_and_a_take_back_asks_again(cx: &mut TestAppContext) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![pool("cpu", PoolKind::Slots, 2)],
        vec![],
    );
    let bound = watch(cx, a.broker.acquire(ask("bound", &[need("cpu")])));
    let unbound = watch(cx, a.broker.acquire(ask("unbound", &[need("cpu")])));
    cx.run_until_parked();
    let bound = lease(&bound);
    let unbound = lease(&unbound);
    bound.bind_process(ProcessRecord {
        pid: 600,
        start_time: 1_600,
    });
    let waiting = watch(cx, a.broker.acquire(ask("waiting", &[need("cpu")])));
    cx.run_until_parked();
    assert_eq!(waiters(&read(&a).0, "cpu"), vec!["waiting"]);

    let drained = a.broker.drain();
    cx.run_until_parked();
    cx.foreground_executor().block_on(drained);
    let table = read(&a).0;
    assert_eq!(
        holds(&table, "cpu"),
        vec!["bound"],
        "a live bound hold stays"
    );
    assert!(waiters(&table, "cpu").is_empty());
    let mut given_up: Vec<(String, bool)> = a
        .broker
        .given_up()
        .into_iter()
        .map(|given| (given.holder.path.owner.0, given.held))
        .collect();
    given_up.sort();
    assert_eq!(
        given_up,
        vec![
            ("unbound".to_string(), true),
            ("waiting".to_string(), false)
        ]
    );
    let refused = watch(cx, a.broker.acquire(ask("new", &[need("cpu")])));
    cx.run_until_parked();
    assert_eq!(
        refused.borrow_mut().take().unwrap().unwrap_err(),
        Refused::Draining
    );
    assert!(waiting.borrow().is_none());

    // The host died during the handover: the writer stays and asks again under new tickets.
    a.broker.undrain();
    a.broker.started();
    cx.run_until_parked();
    assert!(a.broker.given_up().is_empty());
    let table = read(&a).0;
    let mut held = holds(&table, "cpu");
    held.sort();
    assert_eq!(held, vec!["bound", "unbound"]);
    assert_eq!(unbound.hold_ids().len(), 1, "the lease holds again");
    assert_eq!(waiters(&table, "cpu"), vec!["waiting"]);
    drop(bound);
    cx.run_until_parked();
    let waiting = lease(&waiting);
    drop((waiting, unbound));
    cx.run_until_parked();
    assert!(holds(&read(&a).0, "cpu").is_empty());
}

/// Takes the machine lock as another process would, until the file is dropped.
fn lock_machine(world: &World) -> std::fs::File {
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(world.machine_dir.path().join(LOCK_FILE))
        .unwrap();
    // SAFETY: flock only takes a lock on this open file.
    assert_eq!(
        unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    lock
}

#[gpui::test]
fn a_drain_keeps_the_hold_of_a_live_lease_whose_bind_waits_for_a_retry(cx: &mut TestAppContext) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![],
        vec![pool("gpu", PoolKind::Slots, 1)],
    );
    let outcome = watch(cx, a.broker.acquire(ask("job", &[need("gpu")])));
    cx.run_until_parked();
    let job = lease(&outcome);
    // The bind cannot take the machine lock: it waits in the retry list for the next poll.
    let lock = lock_machine(&world);
    job.bind_process(ProcessRecord {
        pid: 600,
        start_time: 1_600,
    });
    cx.run_until_parked();
    drop(lock);
    assert!(read(&a).1.pools["gpu"].holds[0].holder.process.is_none());

    let drained = a.broker.drain();
    cx.run_until_parked();
    cx.foreground_executor().block_on(drained);
    let machine = read(&a).1;
    assert_eq!(
        holds(&machine, "gpu"),
        vec!["job"],
        "the live lease keeps its hold"
    );
    assert_eq!(
        machine.pools["gpu"].holds[0]
            .holder
            .process
            .map(|process| process.pid),
        Some(600),
        "bound to its process by the drain"
    );
    assert!(a.broker.given_up().is_empty());
    assert_eq!(job.hold_ids().len(), 1);
    drop(job);
    cx.run_until_parked();
    assert!(holds(&read(&a).1, "gpu").is_empty());
}

#[gpui::test]
fn a_dropped_broker_fails_its_waits_and_removes_their_rows(cx: &mut TestAppContext) {
    let world = World::new();
    let mut a = world.project(
        cx,
        "a",
        host(1),
        vec![pool("db", PoolKind::Mutex, 1)],
        vec![],
    );
    let first = watch(cx, a.broker.acquire(ask("first", &[need("db")])));
    cx.run_until_parked();
    let first = lease(&first);
    let second = watch(cx, a.broker.acquire(ask("second", &[need("db")])));
    cx.run_until_parked();
    assert_eq!(waiters(&read(&a).0, "db"), vec!["second"]);

    let stand_in = Rc::new(world.bare_broker(cx, &a));
    let broker = std::mem::replace(&mut a.broker, stand_in);
    drop(broker);
    cx.run_until_parked();
    assert_eq!(
        second.borrow_mut().take().unwrap().unwrap_err(),
        Refused::Closed
    );
    let table = read(&a).0;
    assert!(waiters(&table, "db").is_empty());
    assert_eq!(
        holds(&table, "db"),
        vec!["first"],
        "a live lease keeps its hold"
    );
    drop(first);
    cx.run_until_parked();
    assert!(
        holds(&read(&a).0, "db").is_empty(),
        "and releases it when dropped"
    );
}

// A pool an earlier declaration named and a new verified commit's does not: its live hold keeps
// its row until released, a new request naming it is refused "no longer declared", and a commit
// that declares it again accepts requests again.
#[gpui::test]
fn a_pool_no_longer_declared_keeps_its_hold_and_refuses_new_requests(cx: &mut TestAppContext) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![
            pool("db", PoolKind::Mutex, 1),
            pool("q", PoolKind::Mutex, 1),
        ],
        vec![],
    );
    let held = watch(cx, a.broker.acquire(ask("x", &[need("db")])));
    cx.run_until_parked();
    let held = lease(&held);

    let declared = a
        .broker
        .declare(vec![pool("q", PoolKind::Mutex, 1)], vec![]);
    cx.run_until_parked();
    cx.foreground_executor().block_on(declared).unwrap();
    assert_eq!(
        holds(&read(&a).0, "db"),
        ["x"],
        "the live hold keeps its row"
    );
    let refused = watch(cx, a.broker.acquire(ask("y", &[need("db")])));
    cx.run_until_parked();
    let refused = refused.borrow_mut().take().unwrap().unwrap_err();
    assert_eq!(
        refused,
        Refused::NoLongerDeclared {
            pool: "db".to_string()
        }
    );
    assert_eq!(refused.to_string(), "pool `db` is no longer declared");
    let unknown = watch(cx, a.broker.acquire(ask("y", &[need("zz")])));
    cx.run_until_parked();
    assert_eq!(
        unknown.borrow_mut().take().unwrap().unwrap_err(),
        Refused::Undeclared {
            pool: "zz".to_string()
        },
        "a pool never declared is still undeclared"
    );
    drop(held);
    cx.run_until_parked();
    assert!(holds(&read(&a).0, "db").is_empty());

    let declared = a.broker.declare(
        vec![
            pool("db", PoolKind::Mutex, 1),
            pool("q", PoolKind::Mutex, 1),
        ],
        vec![],
    );
    cx.run_until_parked();
    cx.foreground_executor().block_on(declared).unwrap();
    let again = watch(cx, a.broker.acquire(ask("y", &[need("db")])));
    cx.run_until_parked();
    lease(&again);
}

// A pool's declared `max_hold` flags its holds even when the setting has no limit.
#[gpui::test]
fn a_pools_declared_max_hold_flags_a_long_hold_with_no_setting(cx: &mut TestAppContext) {
    let world = World::new();
    let limited = PoolConfig {
        max_hold: Some(Duration::from_secs(30)),
        ..pool("db", PoolKind::Mutex, 1)
    };
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![limited, pool("q", PoolKind::Mutex, 1)],
        vec![],
    );
    let db = watch(cx, a.broker.acquire(ask("x", &[need("db")])));
    let q = watch(cx, a.broker.acquire(ask("y", &[need("q")])));
    cx.run_until_parked();
    let (_db, _q) = (lease(&db), lease(&q));
    // A waiter keeps the broker polling, which is when long holds are looked for.
    let _waiting = a.broker.acquire(ask("z", &[need("db")]));
    cx.run_until_parked();
    let flagged = || -> Vec<String> {
        a.events
            .borrow()
            .iter()
            .filter_map(|event| match event {
                PoolsEvent::HoldTooLong { pool, .. } => Some(pool.clone()),
                _ => None,
            })
            .collect()
    };
    world.advance(cx, Duration::from_secs(20));
    assert!(flagged().is_empty(), "not held long enough yet");
    world.advance(cx, Duration::from_secs(40));
    let flagged = flagged();
    assert_eq!(flagged, ["db"], "only the pool with a limit flags, once");
}

// Guard scripts run from the definitions the broker was last given: those of the commit it
// opened at, then each new verified commit's.
#[gpui::test]
fn guard_scripts_run_from_the_latest_commits_definitions(cx: &mut TestAppContext) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![guarded(
            "gpu",
            PoolKind::Mutex,
            GuardCheck::Script("check.sh".to_string()),
        )],
        vec![],
    );
    *a.readers.script.lock().unwrap() = Some(Ok(ScriptOutput {
        exit: 1,
        first_line: String::new(),
    }));
    let first = watch(cx, a.broker.acquire(ask("x", &[need("gpu")])));
    cx.run_until_parked();
    assert!(first.borrow().is_none(), "the guard fails");
    assert_eq!(a.readers.script_dirs.lock().unwrap().last(), Some(&None));

    let pinned = a.root.path().join("pin-2/definitions");
    a.broker.set_definitions(Some(pinned.clone()), None);
    assert_eq!(a.broker.definitions(), Some(pinned.clone()));
    world.advance(cx, Duration::from_secs(6));
    assert_eq!(
        a.readers.script_dirs.lock().unwrap().last(),
        Some(&Some(pinned)),
        "the next reading runs in the new commit's copy"
    );
}

fn owner_edge(project: &str) -> OwnerEdge {
    OwnerEdge {
        project: project.to_string(),
        from: OwnerKey("A".to_string()),
        to: OwnerKey("B".to_string()),
        through: "prerequisite A -> B".to_string(),
    }
}

/// A holds x, C holds z and B waits for z: C asking for x closes a cycle only if A waits on B.
fn owner_edge_world(cx: &mut TestAppContext) -> (World, Project, Vec<Lease>, Waiting) {
    let world = World::new();
    let a = world.project(
        cx,
        "a",
        host(1),
        vec![pool("x", PoolKind::Mutex, 1), pool("z", PoolKind::Mutex, 1)],
        vec![],
    );
    let held_x = watch(cx, a.broker.acquire(ask("A", &[need("x")])));
    let held_z = watch(cx, a.broker.acquire(ask("C", &[need("z")])));
    cx.run_until_parked();
    let leases = vec![lease(&held_x), lease(&held_z)];
    let waiting = a.broker.acquire(ask("B", &[need("z")]));
    cx.run_until_parked();
    (world, a, leases, waiting)
}

#[gpui::test]
fn a_request_closing_a_cycle_through_an_owner_edge_is_refused_naming_the_link(
    cx: &mut TestAppContext,
) {
    let (_world, a, _leases, _b) = owner_edge_world(cx);
    let reads = Arc::new(AtomicU64::new(0));
    let counted = reads.clone();
    a.broker.set_extra_edges(Arc::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
        vec![owner_edge("a")]
    }));
    let closing = watch(cx, a.broker.acquire(ask("C", &[need("x")])));
    cx.run_until_parked();
    match closing.borrow_mut().take() {
        Some(Err(refused @ Refused::Deadlock { .. })) => {
            let Refused::Deadlock { cycle } = &refused else {
                unreachable!()
            };
            assert!(
                cycle
                    .iter()
                    .any(|link| link.through.as_deref() == Some("prerequisite A -> B")),
                "{cycle:?}"
            );
            assert!(
                refused.to_string().contains("prerequisite A -> B"),
                "{refused}"
            );
        }
        other => panic!("expected a deadlock, got {other:?}"),
    }
    assert_eq!(reads.load(Ordering::SeqCst), 1, "read once per transaction");
    assert_eq!(
        waiters(&read(&a).0, "x"),
        Vec::<String>::new(),
        "nothing written"
    );
}

#[gpui::test]
fn an_ended_or_panicking_edge_supplier_refuses_nothing(cx: &mut TestAppContext) {
    let (_world, a, _leases, _b) = owner_edge_world(cx);
    a.broker.set_extra_edges(Arc::new(Vec::new));
    let waits = watch(cx, a.broker.acquire(ask("C", &[need("x")])));
    cx.run_until_parked();
    assert!(waits.borrow().is_none(), "an ended edge: it only waits");
    drop(waits);
    cx.run_until_parked();

    a.broker
        .set_extra_edges(Arc::new(|| panic!("a supplier that fails")));
    let waits = watch(cx, a.broker.acquire(ask("C", &[need("x")])));
    cx.run_until_parked();
    assert!(
        waits.borrow().is_none(),
        "a panicking supplier counts as none"
    );
}
