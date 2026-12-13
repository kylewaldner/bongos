//! The pools of project scope on a remote authority.
//!
//! When the project's authority writes shared state with compare-and-swap
//! ([`SharedWrites::Remote`](bongos_project_repo::SharedWrites)), the holds of each project pool
//! live on the remote, one record per pool (`pool/<name>`, [`RecordKey::Pool`]), so every engine
//! of the project counts against the same size. Only each engine's dispatcher writes them, through
//! [`RemotePoolStore`]; machine pools stay in the machine store and are not touched here.
//!
//! The store keeps a local cache: the declared pools (kind, size, guard), this engine's own holds
//! and waiters and the ticket counter. Waiters never leave their engine; only holds are shared.
//! A transaction reads every declared pool's record fresh, takes this engine's holds there as the
//! truth, prunes this engine's dead holders, applies the caller's change and grants this engine's
//! waiters against every engine's holds, then swaps each pool record whose holds changed at the
//! version it read. A swap lost to another engine reads again and decides again from that read
//! ([`swap_with_retry`]), so the caller's change may run more than once and must only touch the
//! table it is handed. The cache changes only after the swap is known to have won. The
//! transactions, fresh views and a person's releases of one store run one at a time.
//!
//! - A pool without a record has its declared size and no holds.
//! - When the remote cannot be reached nothing is granted and nothing changes: the cache keeps
//!   this engine's holds and waiters, and [`RemotePoolStore::view`] shows the cached holds with
//!   their [`Provenance::Cache`].
//! - A grant that reached the remote but not the cache (the answer of the swap was lost, or the
//!   process stopped) is found on the next transaction's read: the waiter it came from is taken
//!   as granted, never granted a second time.
//! - Another engine's hold is never removed by a transaction. Its engine's ledger ref
//!   (`ledger/<engine id>`) tells whether that engine still writes: a hold whose engine's ledger
//!   ref has not changed for `lock_expiry_seconds`, counting from when this reader first saw its
//!   current version (never the other engine's clock), is shown as stale. It still counts against
//!   the size; only a person releases it ([`RemotePoolStore::release_by_person`]).
//!
//! The store's operations are async (the remote answers through tasks), so it stands in for the
//! [`ProjectStore`](crate::ProjectStore) with the same shapes rather than through the synchronous
//! [`PoolStore`](crate::PoolStore) trait. Requests that also name a machine pool (`mixed`) are
//! never converted here.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context as _, Result, anyhow};
use bongos_pools_model::{
    Grant, GrantedPool, Hold, HolderPath, Level, OwnerKey, PoolKind, PoolTable, Pruned, RequestId,
};
use bongos_project_repo::{
    Decision, Fresh, RecordWrite, RetryWaiter, SharedState, SwapOutcome, swap_with_retry,
};
use bongos_project_repo_model::authority::{
    EngineId, Provenance, RecordKey, RetryPolicy, UnixSeconds,
};
use serde::{Deserialize, Serialize};

use crate::declare::{DeclareOutcome, PoolConfig};
use crate::project_store::declare_in;
use crate::store::{HELD_BACK, StoreContext, Transacted, is_mixed};

/// How many seconds an engine's ledger ref may stay unchanged before its holds are shown as
/// stale, when the project sets nothing else.
pub const DEFAULT_LOCK_EXPIRY_SECONDS: u64 = 600;

/// The start of the project and owner another engine's holds stand under while a transaction
/// decides; a NUL never starts a project id or an owner key.
const STAND_IN_PREFIX: &str = "\u{0}engine:";

/// The body of a pool's record: every engine's holds of the pool.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PoolRecord {
    #[serde(default)]
    pub holds: Vec<RemoteHold>,
}

/// One hold of a project pool, with the engine whose dispatcher granted it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RemoteHold {
    pub engine: EngineId,
    pub hold: Hold,
}

/// The record of pool `name`, or why the name cannot be one.
pub fn pool_key(name: &str) -> Result<RecordKey> {
    RecordKey::Pool(name.to_string())
        .validated()
        .map_err(|error| anyhow!("pool {name} cannot be shared: {error}"))
}

/// The ledger ref of `engine`.
pub fn ledger_key(engine: &EngineId) -> RecordKey {
    RecordKey::Ledger(engine.clone())
}

/// The holds in `fresh` of the pool at `key`; a pool without a record has none.
fn record_in(fresh: &Fresh, key: &RecordKey) -> Result<PoolRecord> {
    match fresh.get(key) {
        None => Ok(PoolRecord::default()),
        Some(record) => toml::from_str(&record.body)
            .with_context(|| format!("reading the record {}", key.ref_name())),
    }
}

/// What the store remembers between transactions.
#[derive(Clone, Debug, Default)]
struct Cache {
    /// The declared pools with this engine's holds and waiters, and the ticket counter.
    table: PoolTable,
    /// The holds of other engines by pool, as last read.
    foreign: BTreeMap<String, Vec<RemoteHold>>,
    generation: u64,
    /// When the remote was last read.
    fetched_at: Option<UnixSeconds>,
}

/// One engine's ledger ref as this reader saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Seen {
    version: Option<String>,
    first_seen: UnixSeconds,
}

/// A hold as shown.
#[derive(Clone, Debug, PartialEq)]
pub struct HoldView {
    pub engine: EngineId,
    pub hold: Hold,
    /// The engine's ledger ref has not changed for `lock_expiry_seconds`: the hold is shown as
    /// stale and still counts; a person decides whether to release it.
    pub stale: bool,
}

/// A pool as shown.
#[derive(Clone, Debug, PartialEq)]
pub struct PoolView {
    pub name: String,
    pub kind: PoolKind,
    pub size: u32,
    pub holds: Vec<HoldView>,
}

impl PoolView {
    /// The slots held, by every engine.
    pub fn used(&self) -> u32 {
        self.holds.iter().map(|hold| hold.hold.need.count()).sum()
    }

    /// The slots left of a `slots` pool or a mutex; `None` for kinds without a size.
    pub fn free(&self) -> Option<u32> {
        match self.kind {
            PoolKind::Slots | PoolKind::Mutex => Some(self.size.saturating_sub(self.used())),
            PoolKind::Rw | PoolKind::Guard => None,
        }
    }
}

/// The project pools as shown, and where the holds were read.
#[derive(Clone, Debug, PartialEq)]
pub struct RemotePoolsView {
    pub pools: Vec<PoolView>,
    pub provenance: Provenance,
}

/// The project pools of one engine's dispatcher on a remote authority.
pub struct RemotePoolStore {
    engine: EngineId,
    state: Arc<dyn SharedState>,
    context: StoreContext,
    retry: RetryPolicy,
    waiter: Arc<dyn RetryWaiter>,
    lock_expiry_seconds: u64,
    cache: Mutex<Cache>,
    seen: Mutex<BTreeMap<EngineId, Seen>>,
    /// Taken for each transaction, person's release and fresh view, so they run one at a time
    /// on this store: each starts from the cache the one before left.
    turn: futures::lock::Mutex<()>,
}

/// What one decision from a fresh read came to.
struct Stepped<T> {
    value: T,
    pruned: Pruned,
    grants: Vec<Grant>,
    table: PoolTable,
    foreign: BTreeMap<String, Vec<RemoteHold>>,
    writes: Vec<RecordWrite>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl RemotePoolStore {
    /// A store for `engine`'s dispatcher over `state`, with an empty cache. `context` is the
    /// dispatcher's process and clock; `waiter` waits between lost swaps.
    pub fn new(
        engine: EngineId,
        state: Arc<dyn SharedState>,
        context: StoreContext,
        retry: RetryPolicy,
        waiter: Arc<dyn RetryWaiter>,
        lock_expiry_seconds: u64,
    ) -> RemotePoolStore {
        RemotePoolStore {
            engine,
            state,
            context,
            retry,
            waiter,
            lock_expiry_seconds,
            cache: Mutex::new(Cache::default()),
            seen: Mutex::new(BTreeMap::new()),
            turn: futures::lock::Mutex::new(()),
        }
    }

    /// The same store started from `table`, a cache kept from before (this engine's holds and
    /// waiters); the next transaction checks every hold against the remote.
    pub fn with_cache(self, table: PoolTable) -> RemotePoolStore {
        locked(&self.cache).table = table;
        self
    }

    pub fn engine(&self) -> &EngineId {
        &self.engine
    }

    pub fn context(&self) -> &StoreContext {
        &self.context
    }

    /// The cached table: the declared pools with this engine's holds and waiters, as the last
    /// transaction left them.
    pub fn read(&self) -> PoolTable {
        locked(&self.cache).table.clone()
    }

    /// The generation of the last transaction that finished.
    pub fn generation(&self) -> u64 {
        locked(&self.cache).generation
    }

    fn now_seconds(&self) -> UnixSeconds {
        self.context.now().0 / 1000
    }

    /// Registers the project's pools (scope `project`) as [`ProjectStore::declare`] does: a new
    /// pool starts at its declared size with the holds the remote has for it (none without a
    /// record); a pool in use by any engine never changes kind. When the transaction fails the
    /// new pools are not kept.
    ///
    /// [`ProjectStore::declare`]: crate::ProjectStore::declare
    pub async fn declare(&self, configs: &[PoolConfig]) -> Result<Transacted<DeclareOutcome>> {
        let _turn = self.turn.lock().await;
        let mut added = Vec::new();
        {
            let mut cache = locked(&self.cache);
            for config in configs {
                if !cache.table.pools.contains_key(&config.name) {
                    cache
                        .table
                        .pools
                        .insert(config.name.clone(), config.state());
                    added.push(config.name.clone());
                }
            }
        }
        let done = self
            .transact_in_turn(|table| Ok(declare_in(table, configs)))
            .await;
        if done.is_err() {
            let mut cache = locked(&self.cache);
            for name in &added {
                cache.table.pools.remove(name);
            }
        }
        done
    }

    /// Runs one transaction whose change cannot fail.
    pub async fn transact<T>(&self, mut f: impl FnMut(&mut PoolTable) -> T) -> Result<T> {
        self.try_transact_full(|table| Ok(f(table)))
            .await
            .map(|done| done.value)
    }

    /// Runs one transaction on the declared pools: reads their records fresh, prunes this
    /// engine's dead holders, applies `f` to a table holding every engine's holds (another
    /// engine's under a host no process is), grants this engine's waiters and swaps each record
    /// whose holds changed. `f` runs again on a new read after a lost swap. An error from `f`
    /// writes nothing; an unreachable remote grants nothing and changes nothing (the error is a
    /// [`StateError`](bongos_project_repo::StateError)).
    pub async fn try_transact_full<T>(
        &self,
        f: impl FnMut(&mut PoolTable) -> Result<T>,
    ) -> Result<Transacted<T>> {
        let _turn = self.turn.lock().await;
        self.transact_in_turn(f).await
    }

    /// [`Self::try_transact_full`] for a caller that holds the turn.
    async fn transact_in_turn<T>(
        &self,
        mut f: impl FnMut(&mut PoolTable) -> Result<T>,
    ) -> Result<Transacted<T>> {
        let base = self.read();
        let keys = base
            .pools
            .keys()
            .map(|name| pool_key(name))
            .collect::<Result<Vec<_>>>()?;
        let mut last: Option<Result<Stepped<T>>> = None;
        let swapped = swap_with_retry(
            self.state.as_ref(),
            &keys,
            |fresh| match self.step(&base, fresh, &mut f) {
                Ok(stepped) => {
                    let decision = if stepped.writes.is_empty() {
                        Decision::GiveUp
                    } else {
                        Decision::Writes(stepped.writes.clone())
                    };
                    last = Some(Ok(stepped));
                    decision
                }
                Err(error) => {
                    last = Some(Err(error));
                    Decision::GiveUp
                }
            },
            self.retry,
            self.waiter.as_ref(),
        )
        .await;
        let swapped = swapped.map_err(anyhow::Error::new)?;
        let stepped = last.context("the pools were never read")??;
        debug_assert!(matches!(
            (&swapped, stepped.writes.is_empty()),
            (SwapOutcome::Written(_), false) | (SwapOutcome::GaveUp, true)
        ));
        let mut cache = locked(&self.cache);
        cache.table = stepped.table;
        cache.foreign = stepped.foreign;
        cache.generation += 1;
        cache.fetched_at = Some(self.now_seconds());
        Ok(Transacted {
            value: stepped.value,
            pruned: stepped.pruned,
            grants: stepped.grants,
            generation: cache.generation,
        })
    }

    /// Decides one transaction from `fresh`, starting from the cached `base`.
    fn step<T>(
        &self,
        base: &PoolTable,
        fresh: &Fresh,
        f: &mut impl FnMut(&mut PoolTable) -> Result<T>,
    ) -> Result<Stepped<T>> {
        let mut local = base.clone();
        let mut foreign = BTreeMap::new();
        let mut remote_ours = BTreeMap::new();
        let mut adopted: BTreeMap<RequestId, Grant> = BTreeMap::new();
        let mut top_ticket = None;
        for (name, pool) in &mut local.pools {
            let record = record_in(fresh, &pool_key(name)?)?;
            let (ours, theirs): (Vec<RemoteHold>, Vec<RemoteHold>) = record
                .holds
                .into_iter()
                .partition(|hold| hold.engine == self.engine);
            let ours: Vec<Hold> = ours.into_iter().map(|hold| hold.hold).collect();
            for hold in &ours {
                top_ticket = top_ticket.max(Some(hold.ticket));
                // A grant the remote has and the cache lost: its waiter is granted already.
                if let Some(index) = pool.waiters.iter().position(|waiter| {
                    waiter.ticket == hold.ticket && waiter.request == hold.request
                }) {
                    let waiter = pool.waiters.remove(index);
                    adopted
                        .entry(waiter.request)
                        .or_insert_with(|| Grant {
                            request: waiter.request,
                            host: waiter.holder.host,
                            at: hold.since,
                            pools: Vec::new(),
                            satisfied: Vec::new(),
                        })
                        .pools
                        .push(GrantedPool {
                            pool: name.clone(),
                            ticket: hold.ticket,
                            reading: None,
                        });
                }
            }
            pool.holds = ours.clone();
            remote_ours.insert(name.clone(), ours);
            foreign.insert(name.clone(), theirs);
        }
        if let Some(top) = top_ticket {
            local.next_ticket = local.next_ticket.max(top + 1);
        }
        let pruned = self.context.prune(&mut local);

        // Every engine's holds count; another engine's stand under a host no process is, with
        // tickets and requests of their own that no change of `f` can name, and under a project
        // and owner of that engine that no local holder has, so they never enclose, cover or
        // count as the own holds of a local request with the same holder path.
        let mut view = local;
        let mut stand_in = BTreeSet::new();
        let mut next_stand_in = u64::MAX;
        for (name, holds) in &foreign {
            let Some(pool) = view.pools.get_mut(name) else {
                continue;
            };
            for remote in holds {
                let mut hold = remote.hold.clone();
                let owner = format!("{STAND_IN_PREFIX}{}", remote.engine);
                hold.ticket = next_stand_in;
                hold.request = RequestId(next_stand_in);
                hold.holder.project = owner.clone();
                hold.holder.path = HolderPath {
                    owner: OwnerKey(owner),
                    level: Level::Job,
                };
                hold.holder.host = HELD_BACK;
                hold.holder.process = None;
                stand_in.insert(next_stand_in);
                next_stand_in -= 1;
                pool.holds.push(hold);
            }
        }
        let value = f(&mut view)?;
        let mut grants: Vec<Grant> = adopted
            .into_values()
            .filter(|grant| {
                // A grant of a process that is gone was pruned with its hold.
                grant.pools.iter().all(|granted| {
                    view.pools.get(&granted.pool).is_some_and(|pool| {
                        pool.holds.iter().any(|hold| hold.ticket == granted.ticket)
                    })
                })
            })
            .collect();
        grants.extend(self.context.grant(&mut view, is_mixed));
        for pool in view.pools.values_mut() {
            pool.holds.retain(|hold| !stand_in.contains(&hold.ticket));
        }

        let mut writes = Vec::new();
        for (name, before) in &remote_ours {
            let after = view
                .pools
                .get(name)
                .map(|pool| pool.holds.clone())
                .unwrap_or_default();
            if &after == before {
                continue;
            }
            let key = pool_key(name)?;
            let mut holds = foreign.get(name).cloned().unwrap_or_default();
            holds.extend(after.into_iter().map(|hold| RemoteHold {
                engine: self.engine.clone(),
                hold,
            }));
            writes.push(record_write(fresh, key, holds)?);
        }
        Ok(Stepped {
            value,
            pruned,
            grants,
            table: view,
            foreign,
            writes,
        })
    }

    /// The project pools with every engine's holds, read fresh, each other engine's hold marked
    /// stale when that engine's ledger ref has not changed for `lock_expiry_seconds`. When the
    /// remote cannot be read, the cached holds with [`Provenance::Cache`].
    pub async fn view(&self) -> RemotePoolsView {
        match self.read_view().await {
            Ok(view) => view,
            Err(error) => {
                log::warn!("pools: reading the remote pools: {error:#}");
                self.cached_view()
            }
        }
    }

    async fn read_view(&self) -> Result<RemotePoolsView> {
        let _turn = self.turn.lock().await;
        let table = self.read();
        let keys = table
            .pools
            .keys()
            .map(|name| pool_key(name))
            .collect::<Result<Vec<_>>>()?;
        let fresh = self.state.read_fresh(&keys).await?;
        let mut records = BTreeMap::new();
        for key in &keys {
            if let RecordKey::Pool(name) = key {
                records.insert(name.clone(), record_in(&fresh, key)?);
            }
        }
        let engines: BTreeSet<EngineId> = records
            .values()
            .flat_map(|record| &record.holds)
            .map(|hold| hold.engine.clone())
            .filter(|engine| engine != &self.engine)
            .collect();
        let ledger_keys: Vec<RecordKey> = engines.iter().map(ledger_key).collect();
        let ledgers = if ledger_keys.is_empty() {
            Fresh::default()
        } else {
            self.state.read_fresh(&ledger_keys).await?
        };
        let now = self.now_seconds();
        self.note_ledgers(&engines, &ledgers, now);

        let mut foreign = BTreeMap::new();
        let mut pools = Vec::new();
        for (name, pool) in &table.pools {
            let record = records.remove(name).unwrap_or_default();
            foreign.insert(
                name.clone(),
                record
                    .holds
                    .iter()
                    .filter(|hold| hold.engine != self.engine)
                    .cloned()
                    .collect(),
            );
            pools.push(PoolView {
                name: name.clone(),
                kind: pool.kind,
                size: pool.size,
                holds: self.hold_views(record.holds, now),
            });
        }
        {
            let mut cache = locked(&self.cache);
            cache.foreign = foreign;
            cache.fetched_at = Some(now);
        }
        Ok(RemotePoolsView {
            pools,
            provenance: Provenance::Remote { at: now },
        })
    }

    /// The cached holds: this engine's from the table, the others' as last read.
    fn cached_view(&self) -> RemotePoolsView {
        let cache = locked(&self.cache).clone();
        let now = self.now_seconds();
        let pools = cache
            .table
            .pools
            .iter()
            .map(|(name, pool)| {
                let mut holds = cache.foreign.get(name).cloned().unwrap_or_default();
                holds.extend(pool.holds.iter().map(|hold| RemoteHold {
                    engine: self.engine.clone(),
                    hold: hold.clone(),
                }));
                PoolView {
                    name: name.clone(),
                    kind: pool.kind,
                    size: pool.size,
                    holds: self.hold_views(holds, now),
                }
            })
            .collect();
        RemotePoolsView {
            pools,
            provenance: Provenance::Cache {
                at: cache.fetched_at,
            },
        }
    }

    /// Remembers when each engine's ledger ref was first seen at its current version, and forgets
    /// the engines that no longer hold anything.
    fn note_ledgers(&self, engines: &BTreeSet<EngineId>, ledgers: &Fresh, now: UnixSeconds) {
        let mut seen = locked(&self.seen);
        seen.retain(|engine, _| engines.contains(engine));
        for engine in engines {
            let version = ledgers.version(&ledger_key(engine));
            let changed = seen
                .get(engine)
                .is_none_or(|known| known.version != version);
            if changed {
                seen.insert(
                    engine.clone(),
                    Seen {
                        version,
                        first_seen: now,
                    },
                );
            }
        }
    }

    /// Whether `engine`'s holds are stale at `now`: another engine whose ledger ref this reader
    /// has seen unchanged for `lock_expiry_seconds`. This engine's own holds never are.
    pub fn is_stale(&self, engine: &EngineId, now: UnixSeconds) -> bool {
        if engine == &self.engine {
            return false;
        }
        locked(&self.seen).get(engine).is_some_and(|seen| {
            now >= seen.first_seen && now - seen.first_seen >= self.lock_expiry_seconds
        })
    }

    fn hold_views(&self, holds: Vec<RemoteHold>, now: UnixSeconds) -> Vec<HoldView> {
        holds
            .into_iter()
            .map(|remote| HoldView {
                stale: self.is_stale(&remote.engine, now),
                engine: remote.engine,
                hold: remote.hold,
            })
            .collect()
    }

    /// A person releases the hold `ticket` of `engine` in `pool`, stale or not: one swap at the
    /// version read removes it, and a lost swap reads again. Nothing else ever releases another
    /// engine's hold. Answers whether the hold was there to release.
    pub async fn release_by_person(
        &self,
        pool: &str,
        engine: &EngineId,
        ticket: u64,
    ) -> Result<bool> {
        let key = pool_key(pool)?;
        let keys = [key.clone()];
        let _turn = self.turn.lock().await;
        let mut failed = None;
        let outcome = swap_with_retry(
            self.state.as_ref(),
            &keys,
            |fresh| {
                let record = match record_in(fresh, &key) {
                    Ok(record) => record,
                    Err(error) => {
                        failed = Some(error);
                        return Decision::GiveUp;
                    }
                };
                let mut holds = record.holds;
                let before = holds.len();
                holds.retain(|hold| !(&hold.engine == engine && hold.hold.ticket == ticket));
                if holds.len() == before {
                    return Decision::GiveUp;
                }
                match record_write(fresh, key.clone(), holds) {
                    Ok(write) => Decision::Writes(vec![write]),
                    Err(error) => {
                        failed = Some(error);
                        Decision::GiveUp
                    }
                }
            },
            self.retry,
            self.waiter.as_ref(),
        )
        .await
        .map_err(anyhow::Error::new)?;
        if let Some(error) = failed {
            return Err(error);
        }
        let released = matches!(outcome, SwapOutcome::Written(_));
        if released {
            let mut cache = locked(&self.cache);
            if engine == &self.engine {
                if let Some(state) = cache.table.pools.get_mut(pool) {
                    state.holds.retain(|hold| hold.ticket != ticket);
                }
            } else if let Some(holds) = cache.foreign.get_mut(pool) {
                holds.retain(|hold| !(&hold.engine == engine && hold.hold.ticket == ticket));
            }
        }
        Ok(released)
    }
}

/// The write that leaves `holds` in the record at `key`, at the version `fresh` read; a pool
/// left with no hold loses its record.
fn record_write(fresh: &Fresh, key: RecordKey, holds: Vec<RemoteHold>) -> Result<RecordWrite> {
    let body = if holds.is_empty() {
        None
    } else {
        Some(
            toml::to_string(&PoolRecord { holds })
                .with_context(|| format!("writing the record {}", key.ref_name()))?,
        )
    };
    Ok(RecordWrite {
        expected: fresh.version(&key),
        key,
        body,
    })
}
