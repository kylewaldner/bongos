use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Result, anyhow};
use bongos_pools_model::{
    Blocked, GuardReadings, Level, PoolKind, PoolTable, Request, Satisfied, Timestamp,
    check_own_hold, try_now,
};
use bongos_project_repo::{
    Fresh, LedgerAppend, RecordWrite, RetryWaiter, SharedState, StateError, Swapped, Versioned,
};
use bongos_project_repo_model::authority::{EngineId, Provenance, RecordKey, RetryPolicy};
use futures::channel::oneshot;
use gpui::{BackgroundExecutor, Task, TestAppContext};

use crate::declare::PoolConfig;
use crate::remote_pools::{PoolRecord, RemotePoolStore, RemotePoolsView, ledger_key, pool_key};
use crate::store::StoreContext;
use crate::store_test_support::{NOW, holder, holds, host, request, waiters};

const POOL: &str = "gpu";
const EXPIRY: u64 = 600;

/// A remote shared state kept in memory: each record has a version, and a swap applies all of
/// its writes only when every record still has the version the write names.
#[derive(Default)]
struct FakeRemote {
    records: Arc<Records>,
    /// Every read and swap fails as if the remote could not be reached.
    unreachable: Mutex<bool>,
    /// The next swap lands, but its answer is lost on the way back.
    lose_next_answer: Mutex<bool>,
    /// The next swap waits for the gate to open before it is checked and applied.
    gate: Mutex<Option<(BackgroundExecutor, oneshot::Receiver<()>)>>,
    swaps: Mutex<u32>,
    reads: Mutex<u32>,
}

/// The records of the remote, with the versions they were written at.
#[derive(Default)]
struct Records {
    records: Mutex<HashMap<RecordKey, Versioned>>,
    next_version: Mutex<u64>,
    lost_swaps: Mutex<u32>,
}

impl Records {
    /// Applies all `writes`, or none of them when a record's version is not the expected one.
    fn apply(&self, writes: &[RecordWrite]) -> Result<Swapped, StateError> {
        let mut records = self.records.lock().unwrap();
        let matches = writes.iter().all(|write| {
            records.get(&write.key).map(|record| record.version.clone()) == write.expected
        });
        if !matches {
            *self.lost_swaps.lock().unwrap() += 1;
            return Err(StateError::Contention { attempts: 1 });
        }
        let mut versions = Vec::new();
        for write in writes {
            match &write.body {
                Some(body) => {
                    let mut next = self.next_version.lock().unwrap();
                    *next += 1;
                    let version = format!("v{next}");
                    records.insert(
                        write.key.clone(),
                        Versioned {
                            version: version.clone(),
                            body: body.clone(),
                        },
                    );
                    versions.push((write.key.clone(), Some(version)));
                }
                None => {
                    records.remove(&write.key);
                    versions.push((write.key.clone(), None));
                }
            }
        }
        Ok(Swapped { versions })
    }
}

impl FakeRemote {
    fn apply(&self, writes: &[RecordWrite]) -> Result<Swapped, StateError> {
        self.records.apply(writes)
    }

    fn lost_swaps(&self) -> u32 {
        *self.records.lost_swaps.lock().unwrap()
    }

    /// Writes `key` as another engine would, whatever its version.
    fn put(&self, key: RecordKey, body: &str) {
        let expected = self
            .records
            .records
            .lock()
            .unwrap()
            .get(&key)
            .map(|record| record.version.clone());
        self.apply(&[RecordWrite {
            key,
            expected,
            body: Some(body.to_string()),
        }])
        .unwrap();
    }

    /// The holds of the pool's record, by engine and request id.
    fn holds(&self, pool: &str) -> Vec<(String, u64)> {
        let records = self.records.records.lock().unwrap();
        let Some(record) = records.get(&pool_key(pool).unwrap()) else {
            return Vec::new();
        };
        let record: PoolRecord = toml::from_str(&record.body).unwrap();
        record
            .holds
            .iter()
            .map(|hold| (hold.engine.to_string(), hold.hold.request.0))
            .collect()
    }

    fn swaps(&self) -> u32 {
        *self.swaps.lock().unwrap()
    }

    fn reads(&self) -> u32 {
        *self.reads.lock().unwrap()
    }

    fn unreachable() -> StateError {
        StateError::RemoteUnreachable("the remote did not answer".to_string())
    }
}

impl SharedState for FakeRemote {
    fn read_fresh(&self, keys: &[RecordKey]) -> Task<Result<Fresh>> {
        *self.reads.lock().unwrap() += 1;
        if *self.unreachable.lock().unwrap() {
            return Task::ready(Err(FakeRemote::unreachable().into()));
        }
        let records = self.records.records.lock().unwrap();
        Task::ready(Ok(Fresh {
            records: keys
                .iter()
                .filter_map(|key| records.get(key).map(|record| (key.clone(), record.clone())))
                .collect(),
        }))
    }

    fn swap(&self, writes: Vec<RecordWrite>) -> Task<Result<Swapped, StateError>> {
        *self.swaps.lock().unwrap() += 1;
        if *self.unreachable.lock().unwrap() {
            return Task::ready(Err(FakeRemote::unreachable()));
        }
        if let Some((executor, gate)) = self.gate.lock().unwrap().take() {
            // Checked and applied only once the gate opens, as a slow push would be.
            let records = self.records.clone();
            return executor.spawn(async move {
                gate.await.ok();
                records.apply(&writes)
            });
        }
        let swapped = self.apply(&writes);
        let mut lose = self.lose_next_answer.lock().unwrap();
        if *lose && swapped.is_ok() {
            *lose = false;
            return Task::ready(Err(FakeRemote::unreachable()));
        }
        Task::ready(swapped)
    }

    fn append(&self, _append: LedgerAppend) -> Task<Result<(), StateError>> {
        Task::ready(Ok(()))
    }
}

/// Never sleeps.
struct InstantWaiter;

impl RetryWaiter for InstantWaiter {
    fn jitter(&self) -> f64 {
        0.0
    }

    fn wait(&self, _delay: Duration) -> Task<()> {
        Task::ready(())
    }
}

/// A clock the test moves, in seconds.
#[derive(Clone)]
struct Clock(Arc<AtomicU64>);

impl Clock {
    fn new() -> Clock {
        Clock(Arc::new(AtomicU64::new(NOW.0 / 1000)))
    }

    fn seconds(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }

    fn advance(&self, seconds: u64) {
        self.0.fetch_add(seconds, Ordering::SeqCst);
    }
}

fn engine(name: &str) -> EngineId {
    EngineId::new(name).unwrap()
}

fn slots(name: &str, size: u32) -> PoolConfig {
    PoolConfig {
        name: name.to_string(),
        kind: PoolKind::Slots,
        size,
        guard: None,
        settle_seconds: 0,
        hold_while_waiting: false,
        releasable: false,
        max_hold: None,
    }
}

/// The store of `name`'s dispatcher (process `pid`, always alive) with `POOL` declared at `size`.
async fn store(
    remote: &Arc<FakeRemote>,
    name: &str,
    pid: u32,
    size: u32,
    clock: &Clock,
) -> RemotePoolStore {
    let clock = clock.clone();
    let context = StoreContext::new(
        host(pid),
        |_pid, _start| true,
        move || Timestamp(clock.seconds() * 1000),
    );
    let store = RemotePoolStore::new(
        engine(name),
        remote.clone(),
        context,
        RetryPolicy::default(),
        Arc::new(InstantWaiter),
        EXPIRY,
    );
    store.declare(&[slots(POOL, size)]).await.unwrap();
    store
}

/// Request `id` of `pid` for one slot of `POOL`.
fn one_slot(id: u64, pid: u32) -> Request {
    request(
        id,
        holder("project-1", &format!("job-{id}"), host(pid)),
        false,
        &[(POOL, 1)],
    )
}

fn enqueue(request: &Request) -> impl FnMut(&mut PoolTable) -> Result<()> + use<> {
    let request = request.clone();
    move |table| {
        table
            .enqueue(&request, NOW)
            .map(|_| ())
            .map_err(|error| anyhow!("{error:?}"))
    }
}

/// The requests granted by one transaction.
async fn granted(store: &RemotePoolStore, f: impl FnMut(&mut PoolTable) -> Result<()>) -> Vec<u64> {
    let done = store.try_transact_full(f).await.unwrap();
    done.grants.iter().map(|grant| grant.request.0).collect()
}

/// The holds of `POOL` in `view`: engine, request and whether shown stale.
fn shown(view: &RemotePoolsView) -> Vec<(String, u64, bool)> {
    view.pools
        .iter()
        .find(|pool| pool.name == POOL)
        .unwrap()
        .holds
        .iter()
        .map(|hold| (hold.engine.to_string(), hold.hold.request.0, hold.stale))
        .collect()
}

#[gpui::test]
async fn a_pool_without_a_record_starts_at_its_declared_size_with_no_holds(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let laptop = store(&remote, "laptop", 1, 2, &clock).await;

    assert_eq!(remote.swaps(), 0, "declaring writes nothing to the remote");
    let view = laptop.view().await;
    let pool = &view.pools[0];
    assert_eq!((pool.name.as_str(), pool.size), (POOL, 2));
    assert!(pool.holds.is_empty());
    assert_eq!(pool.free(), Some(2));
    assert_eq!(
        view.provenance,
        Provenance::Remote {
            at: clock.seconds()
        }
    );

    // Both declared slots are there to grant.
    assert_eq!(granted(&laptop, enqueue(&one_slot(1, 1))).await, vec![1]);
    assert_eq!(granted(&laptop, enqueue(&one_slot(2, 1))).await, vec![2]);
    assert_eq!(
        granted(&laptop, enqueue(&one_slot(3, 1))).await,
        Vec::<u64>::new()
    );
    assert_eq!(
        remote.holds(POOL),
        vec![("laptop".to_string(), 1), ("laptop".to_string(), 2)]
    );
    assert_eq!(waiters(&laptop.read(), POOL), vec![3]);
}

#[gpui::test]
async fn an_unreachable_remote_grants_nothing_and_keeps_held_slots(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let laptop = store(&remote, "laptop", 1, 2, &clock).await;
    assert_eq!(granted(&laptop, enqueue(&one_slot(1, 1))).await, vec![1]);
    let fetched = clock.seconds();
    let generation = laptop.generation();

    *remote.unreachable.lock().unwrap() = true;
    clock.advance(30);
    let error = laptop
        .try_transact_full(enqueue(&one_slot(2, 1)))
        .await
        .unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<StateError>(),
            Some(StateError::RemoteUnreachable(_))
        ),
        "{error:#}"
    );
    // Nothing granted, nothing queued, the held slot still held.
    let table = laptop.read();
    assert_eq!(holds(&table, POOL), vec![1]);
    assert!(waiters(&table, POOL).is_empty());
    assert_eq!(laptop.generation(), generation);

    // The view serves the cached holds and says where they came from.
    let view = laptop.view().await;
    assert_eq!(shown(&view), vec![("laptop".to_string(), 1, false)]);
    assert_eq!(view.provenance, Provenance::Cache { at: Some(fetched) });

    *remote.unreachable.lock().unwrap() = false;
    assert_eq!(remote.holds(POOL), vec![("laptop".to_string(), 1)]);
    assert_eq!(granted(&laptop, enqueue(&one_slot(2, 1))).await, vec![2]);
}

#[gpui::test]
async fn a_grant_the_cache_lost_is_read_again_and_never_granted_twice(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let laptop = store(&remote, "laptop", 1, 1, &clock).await;
    assert_eq!(granted(&laptop, enqueue(&one_slot(1, 1))).await, vec![1]);
    assert!(granted(&laptop, enqueue(&one_slot(2, 1))).await.is_empty());
    let ticket = laptop.read().pools[POOL].holds[0].ticket;

    // Releasing 1 grants 2; the swap lands on the remote but its answer never comes back.
    *remote.lose_next_answer.lock().unwrap() = true;
    let lost = laptop
        .try_transact_full(|table| {
            table.release(POOL, ticket);
            Ok(())
        })
        .await;
    assert!(lost.is_err());
    assert_eq!(remote.holds(POOL), vec![("laptop".to_string(), 2)]);
    assert_eq!(holds(&laptop.read(), POOL), vec![1], "the cache missed it");
    assert_eq!(waiters(&laptop.read(), POOL), vec![2]);

    // The next transaction reads the grant back instead of granting 2 again.
    let swaps = remote.swaps();
    assert_eq!(granted(&laptop, |_| Ok(())).await, vec![2]);
    assert_eq!(remote.swaps(), swaps, "nothing to write");
    assert_eq!(remote.holds(POOL), vec![("laptop".to_string(), 2)]);
    let table = laptop.read();
    assert_eq!(holds(&table, POOL), vec![2]);
    assert!(waiters(&table, POOL).is_empty());
    assert!(granted(&laptop, |_| Ok(())).await.is_empty());

    // A restarted dispatcher with the cache from before the lost answer reads it back too.
    let restarted = RemotePoolStore::new(
        engine("laptop"),
        remote.clone(),
        laptop.context().clone(),
        RetryPolicy::default(),
        Arc::new(InstantWaiter),
        EXPIRY,
    );
    let mut before = table.clone();
    let state = before.pools.get_mut(POOL).unwrap();
    let hold = state.holds.remove(0);
    state.waiters.push(bongos_pools_model::Waiter {
        ticket: hold.ticket,
        request: hold.request,
        holder: hold.holder,
        mixed: false,
        need: hold.need,
        since: NOW,
    });
    let restarted = restarted.with_cache(before);
    assert_eq!(granted(&restarted, |_| Ok(())).await, vec![2]);
    assert_eq!(remote.holds(POOL), vec![("laptop".to_string(), 2)]);
}

#[gpui::test]
async fn holds_of_a_quiet_engine_are_shown_stale_and_released_only_by_a_person(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = store(&remote, "desk", 2, 1, &clock).await;
    let laptop = store(&remote, "laptop", 1, 1, &clock).await;
    assert_eq!(granted(&desk, enqueue(&one_slot(1, 2))).await, vec![1]);
    let ticket = desk.read().pools[POOL].holds[0].ticket;
    remote.put(ledger_key(&engine("desk")), "row 1");

    let view = laptop.view().await;
    assert_eq!(shown(&view), vec![("desk".to_string(), 1, false)]);
    assert_eq!(view.pools[0].free(), Some(0));

    clock.advance(EXPIRY - 1);
    assert_eq!(
        shown(&laptop.view().await),
        vec![("desk".to_string(), 1, false)]
    );
    clock.advance(1);
    assert_eq!(
        shown(&laptop.view().await),
        vec![("desk".to_string(), 1, true)]
    );

    // Stale is only shown: the hold still counts and nothing releases it.
    assert!(granted(&laptop, enqueue(&one_slot(2, 1))).await.is_empty());
    clock.advance(10 * EXPIRY);
    assert!(granted(&laptop, |_| Ok(())).await.is_empty());
    assert_eq!(remote.holds(POOL), vec![("desk".to_string(), 1)]);

    // A new ledger row from desk makes its holds fresh again.
    remote.put(ledger_key(&engine("desk")), "row 2");
    assert_eq!(
        shown(&laptop.view().await),
        vec![("desk".to_string(), 1, false)]
    );
    clock.advance(EXPIRY);
    assert_eq!(
        shown(&laptop.view().await),
        vec![("desk".to_string(), 1, true)]
    );

    // A person releases it; the slot goes to the waiter.
    assert!(
        laptop
            .release_by_person(POOL, &engine("desk"), ticket)
            .await
            .unwrap()
    );
    assert!(remote.holds(POOL).is_empty());
    assert_eq!(granted(&laptop, |_| Ok(())).await, vec![2]);
    assert_eq!(remote.holds(POOL), vec![("laptop".to_string(), 2)]);
    // Releasing it again finds nothing.
    assert!(
        !laptop
            .release_by_person(POOL, &engine("desk"), ticket)
            .await
            .unwrap()
    );
}

#[gpui::test]
async fn two_dispatchers_race_for_the_last_slot_and_the_loser_sees_it_full(
    cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = store(&remote, "desk", 2, 1, &clock).await;
    let laptop = Arc::new(store(&remote, "laptop", 1, 1, &clock).await);
    let (reads, swaps) = (remote.reads(), remote.swaps());

    // The laptop reads the free slot and swaps, but its swap is slow to reach the remote.
    let (open, gate) = oneshot::channel();
    *remote.gate.lock().unwrap() = Some((cx.background_executor.clone(), gate));
    let racing = cx.foreground_executor().spawn({
        let laptop = laptop.clone();
        async move {
            laptop
                .try_transact_full(enqueue(&one_slot(2, 1)))
                .await
                .unwrap()
        }
    });
    cx.run_until_parked();

    // The desk takes the same slot first.
    assert_eq!(granted(&desk, enqueue(&one_slot(1, 2))).await, vec![1]);

    open.send(()).unwrap();
    cx.run_until_parked();
    let done = racing.await;
    assert!(done.grants.is_empty(), "{:?}", done.grants);
    assert_eq!(remote.lost_swaps(), 1);
    // The laptop read twice and decided again from its second read, which had nothing to write;
    // the desk read and swapped once.
    assert_eq!(remote.reads() - reads, 3);
    assert_eq!(remote.swaps() - swaps, 2);
    assert_eq!(remote.holds(POOL), vec![("desk".to_string(), 1)]);
    let table = laptop.read();
    assert!(holds(&table, POOL).is_empty());
    assert_eq!(waiters(&table, POOL), vec![2], "it waits for the slot");
}

#[gpui::test]
async fn another_engines_hold_never_covers_a_local_request_with_the_same_holder_path(
    _cx: &mut TestAppContext,
) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = store(&remote, "desk", 2, 1, &clock).await;
    let laptop = store(&remote, "laptop", 1, 1, &clock).await;
    // Both engines run "run-1" of project-1; the desk's job holds the only slot.
    let desk_job = request(
        1,
        holder("project-1", "run-1", host(2)),
        false,
        &[(POOL, 1)],
    );
    assert_eq!(granted(&desk, enqueue(&desk_job)).await, vec![1]);

    // A step of the laptop's own "run-1" is not inside the desk's job.
    let mut step_holder = holder("project-1", "run-1", host(1));
    step_holder.path.level = Level::Step {
        key: "build".to_string(),
    };
    let step = request(2, step_holder, false, &[(POOL, 1)]);
    let judged = laptop
        .transact(|table| {
            (
                check_own_hold(table, &step),
                try_now(table, &step, &GuardReadings::default()),
            )
        })
        .await
        .unwrap();
    assert_eq!(judged.0, Ok(Satisfied::default()));
    assert_eq!(
        judged.1,
        Err(Blocked::Busy {
            pool: POOL.to_string()
        })
    );

    // A request with the very same holder path waits for the desk's slot.
    let same = request(
        3,
        holder("project-1", "run-1", host(1)),
        false,
        &[(POOL, 1)],
    );
    assert!(granted(&laptop, enqueue(&same)).await.is_empty());
    assert!(granted(&laptop, enqueue(&step)).await.is_empty());
    assert_eq!(remote.holds(POOL), vec![("desk".to_string(), 1)]);
    let table = laptop.read();
    assert!(holds(&table, POOL).is_empty());
    assert_eq!(waiters(&table, POOL), vec![3, 2]);
}

#[gpui::test]
async fn transactions_on_one_store_run_one_at_a_time(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let laptop = Arc::new(store(&remote, "laptop", 1, 1, &clock).await);
    let reads = remote.reads();

    // The first transaction takes the slot, and its swap is slow to reach the remote.
    let (open, gate) = oneshot::channel();
    *remote.gate.lock().unwrap() = Some((cx.background_executor.clone(), gate));
    let first = cx.foreground_executor().spawn({
        let laptop = laptop.clone();
        async move { granted(&laptop, enqueue(&one_slot(1, 1))).await }
    });
    cx.run_until_parked();
    let second = cx.foreground_executor().spawn({
        let laptop = laptop.clone();
        async move { granted(&laptop, enqueue(&one_slot(2, 1))).await }
    });
    cx.run_until_parked();
    assert_eq!(remote.reads() - reads, 1, "the second waits for the first");

    open.send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(first.await, vec![1]);
    assert!(second.await.is_empty());
    assert_eq!(remote.lost_swaps(), 0);
    assert_eq!(remote.holds(POOL), vec![("laptop".to_string(), 1)]);
    let table = laptop.read();
    assert_eq!(holds(&table, POOL), vec![1]);
    assert_eq!(
        waiters(&table, POOL),
        vec![2],
        "the second's waiter is kept"
    );
}

#[gpui::test]
async fn a_declare_that_fails_keeps_no_new_pool(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let laptop = store(&remote, "laptop", 1, 1, &clock).await;

    *remote.unreachable.lock().unwrap() = true;
    assert!(laptop.declare(&[slots("disk", 1)]).await.is_err());
    let table = laptop.read();
    assert_eq!(table.pools.keys().collect::<Vec<_>>(), vec![POOL]);

    *remote.unreachable.lock().unwrap() = false;
    laptop.declare(&[slots("disk", 1)]).await.unwrap();
    assert_eq!(
        laptop.read().pools.keys().collect::<Vec<_>>(),
        vec!["disk", POOL]
    );
}

#[gpui::test]
async fn an_engine_that_held_nothing_for_a_while_starts_fresh(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let clock = Clock::new();
    let desk = store(&remote, "desk", 2, 1, &clock).await;
    let laptop = store(&remote, "laptop", 1, 1, &clock).await;
    remote.put(ledger_key(&engine("desk")), "row 1");
    assert_eq!(granted(&desk, enqueue(&one_slot(1, 2))).await, vec![1]);
    let ticket = desk.read().pools[POOL].holds[0].ticket;
    laptop.view().await;
    clock.advance(EXPIRY);
    assert_eq!(
        shown(&laptop.view().await),
        vec![("desk".to_string(), 1, true)]
    );

    // The desk releases; the laptop sees it hold nothing and forgets when it first saw it.
    desk.transact(|table| table.release(POOL, ticket))
        .await
        .unwrap();
    assert!(shown(&laptop.view().await).is_empty());
    clock.advance(EXPIRY);

    // A new hold of the desk, at the same ledger version, counts from when it is seen again.
    assert_eq!(granted(&desk, enqueue(&one_slot(3, 2))).await, vec![3]);
    assert_eq!(
        shown(&laptop.view().await),
        vec![("desk".to_string(), 3, false)]
    );
}
