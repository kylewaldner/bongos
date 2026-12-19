//! Locks shared between engines, kept as refs on the remote of a [`RemoteStore`].
//!
//! A lock is the ref of [`RecordKey::Lock`], whose commit holds a record file (as the shared
//! state's records do) with a [`LockRecord`] as its body. Every write is a compare-and-swap that
//! also leases the meta record, so a write under an older handoff is refused:
//!
//! - take expects the ref absent (or, for this engine's own leftover lock, at its commit);
//! - renew writes a new commit, leasing this engine's own commit;
//! - release deletes the ref, leasing this engine's own commit;
//! - break deletes the ref, leasing the commit that holds the record the person saw, so a lock
//!   renewed or taken again since is never broken from a stale view.
//!
//! Expiry is judged by the reader's own clock, from when this reader first saw the lock commit;
//! the holder's `taken_at` is never compared with the reader's clock. First sightings are kept
//! in the authority's `kv` namespace, keyed by lock name and commit.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use bongos_project_repo::{RefSwap, SharedLocks, StateError, StateWriter};
use bongos_project_repo_model::authority::{LockRecord, RecordKey, UnixSeconds};
use gpui::Task;

use crate::store::{Inner, RemoteRefs, RemoteStore, remote_error};

/// The prefix of the first-sighting keys in the authority's `kv` namespace.
const FIRST_SEEN_PREFIX: &str = "lock/";
/// The prefix of the keys holding the last `taken_at` this engine wrote for each lock; it must
/// not start with [`FIRST_SEEN_PREFIX`], whose stale keys are swept.
const LAST_TAKEN_PREFIX: &str = "lock-taken/";

/// The time as this engine sees it. Injected so tests control it.
pub trait LockClock: Send + Sync + 'static {
    fn now(&self) -> UnixSeconds;
}

/// The machine's clock.
pub struct SystemClock;

impl LockClock for SystemClock {
    fn now(&self) -> UnixSeconds {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0)
    }
}

/// One lock as this engine sees it now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockView {
    pub name: String,
    pub record: LockRecord,
    /// The commit the lock ref holds.
    pub commit: String,
    /// When this engine first saw that commit, by its own clock.
    pub first_seen: UnixSeconds,
    /// Seconds since `first_seen`.
    pub age_seconds: u64,
    /// Whether the lock has run out, judged from `first_seen`.
    pub expired: bool,
}

/// The shared locks of a remote authority.
#[derive(Clone)]
pub struct RemoteLocks {
    inner: Arc<LocksInner>,
}

struct LocksInner {
    store: Arc<Inner>,
    state: Arc<StateWriter>,
    clock: Arc<dyn LockClock>,
    /// How long a lock this engine takes or renews lasts without a renewal.
    expiry_seconds: u64,
}

impl RemoteLocks {
    /// The locks on `store`'s remote, recording first sightings in `state`'s authority
    /// namespace. Locks this engine takes last `expiry_seconds`.
    pub fn new(
        store: &RemoteStore,
        state: Arc<StateWriter>,
        clock: Arc<dyn LockClock>,
        expiry_seconds: u64,
    ) -> Self {
        RemoteLocks {
            inner: Arc::new(LocksInner {
                store: store.inner.clone(),
                state,
                clock,
                expiry_seconds,
            }),
        }
    }

    /// Every lock on the remote with its commit, age and expiry, ordered by name.
    pub fn views(&self) -> Task<Result<Vec<LockView>, StateError>> {
        let inner = self.inner.clone();
        self.spawn(async move { inner.views().await })
    }

    /// [`SharedLocks::take`] without the lease of the meta record, for a lock that guards the
    /// state before it exists or while its handoff number changes (the `handoff` lock): the
    /// remote may hold no meta record, or one of another handoff. Another engine's lock is the
    /// answer and is left as it is; this engine's own leftover lock is taken again.
    pub(crate) async fn take_unleased(
        &self,
        name: &str,
        purpose: &str,
    ) -> Result<LockRecord, StateError> {
        self.inner.take_unleased(name, purpose).await
    }

    /// [`SharedLocks::release`] without the lease of the meta record (see
    /// [`Self::take_unleased`]). Another engine's lock is refused; a lock that is gone already
    /// is released.
    pub(crate) async fn release_unleased(&self, name: &str) -> Result<(), StateError> {
        self.inner.release_unleased(name).await
    }

    /// The lock `name` as this engine sees it now, `None` when nobody holds it.
    pub(crate) async fn view(&self, name: &str) -> Result<Option<LockView>, StateError> {
        Ok(self
            .inner
            .views()
            .await?
            .into_iter()
            .find(|view| view.name == name))
    }

    fn spawn<T: Send + 'static>(
        &self,
        future: impl std::future::Future<Output = T> + Send + 'static,
    ) -> Task<T> {
        self.inner.store.executor.spawn(future)
    }
}

impl SharedLocks for RemoteLocks {
    /// Takes the lock `name` for this engine and answers its record. When another engine holds
    /// it (expired or not), nothing is written and the answer is that engine's record; only
    /// [`SharedLocks::break_lock`] removes another engine's lock. This engine's own leftover
    /// lock is taken again.
    fn take(&self, name: &str, purpose: &str) -> Task<Result<LockRecord, StateError>> {
        let inner = self.inner.clone();
        let name = name.to_string();
        let purpose = purpose.to_string();
        self.spawn(async move { inner.take(&name, &purpose).await })
    }

    fn renew(&self, name: &str) -> Task<Result<(), StateError>> {
        let inner = self.inner.clone();
        let name = name.to_string();
        self.spawn(async move { inner.renew(&name).await })
    }

    /// Releases this engine's lock `name`; another engine's lock is refused, and a lock that is
    /// gone already is released.
    fn release(&self, name: &str) -> Task<Result<(), StateError>> {
        let inner = self.inner.clone();
        let name = name.to_string();
        self.spawn(async move { inner.release(&name).await })
    }

    /// Breaks the lock `name` only while it still holds the record `seen`; otherwise nothing
    /// changes and the answer is `StateError::Contention { attempts: 1 }`.
    fn break_lock(&self, name: &str, seen: &LockRecord) -> Task<Result<(), StateError>> {
        let inner = self.inner.clone();
        let name = name.to_string();
        let seen = seen.clone();
        self.spawn(async move { inner.break_lock(&name, &seen).await })
    }

    fn list(&self) -> Task<Result<Vec<(String, LockRecord)>, StateError>> {
        let inner = self.inner.clone();
        self.spawn(async move {
            Ok(inner
                .views()
                .await?
                .into_iter()
                .map(|view| (view.name, view.record))
                .collect())
        })
    }

    fn expired(&self) -> Task<Result<Vec<(String, LockRecord)>, StateError>> {
        let inner = self.inner.clone();
        self.spawn(async move {
            Ok(inner
                .views()
                .await?
                .into_iter()
                .filter(|view| view.expired)
                .map(|view| (view.name, view.record))
                .collect())
        })
    }
}

/// The lock ref `name` stands for; a name that could leave the locks' namespace is refused.
fn lock_key(name: &str) -> Result<RecordKey, StateError> {
    RecordKey::Lock(name.to_string())
        .validated()
        .map_err(|error| StateError::Denied(format!("not a lock name: {error}")))
}

fn first_seen_key(name: &str, commit: &str) -> String {
    format!("{FIRST_SEEN_PREFIX}{name}/{commit}")
}

fn state_failure(error: anyhow::Error) -> StateError {
    StateError::Denied(format!("recording when a lock was first seen: {error:#}"))
}

impl LocksInner {
    fn engine(&self) -> &bongos_project_repo_model::authority::EngineId {
        &self.store.config.engine
    }

    /// The lock record `commit` holds; `None` for one of another handoff or one that does not
    /// read as a lock.
    async fn record(&self, commit: &str) -> Result<Option<LockRecord>, StateError> {
        let record = self
            .store
            .load(&[commit.to_string()])
            .await?
            .into_iter()
            .next()
            .flatten();
        let Some(record) = record.filter(|record| record.handoff == self.store.config.handoff)
        else {
            return Ok(None);
        };
        match LockRecord::parse(&record.body) {
            Ok(lock) => Ok(Some(lock)),
            Err(error) => {
                log::warn!("the lock at commit {commit} does not read as a lock: {error}");
                Ok(None)
            }
        }
    }

    /// The `taken_at` of a new record of the lock `name`: at least `at_least`, and later than
    /// every record this engine wrote for it before, so no take or renewal ever repeats an
    /// earlier record (a break from a view of the old one cannot remove the new one, and a
    /// reader never counts the new one's age from the old one's first sighting).
    fn claim_taken_at(&self, name: &str, at_least: UnixSeconds) -> Result<UnixSeconds, StateError> {
        let key = format!("{LAST_TAKEN_PREFIX}{name}");
        self.state
            .transact(|tx| {
                let mut kv = tx.authority_kv();
                let last = kv
                    .get(&key)?
                    .and_then(|value| value.as_integer())
                    .and_then(|value| u64::try_from(value).ok());
                let taken_at = match last {
                    Some(last) => at_least.max(last.saturating_add(1)),
                    None => at_least,
                };
                let stored = i64::try_from(taken_at).unwrap_or(i64::MAX);
                kv.put(&key, toml::Value::Integer(stored))?;
                Ok(taken_at)
            })
            .map_err(|error| {
                StateError::Denied(format!("recording when a lock was last taken: {error:#}"))
            })
    }

    /// The lock `reference` of `remote`: its commit and, when readable, its record.
    async fn current(
        &self,
        remote: &RemoteRefs,
        reference: &str,
    ) -> Result<Option<(String, Option<LockRecord>)>, StateError> {
        let Some(commit) = remote.get(reference) else {
            return Ok(None);
        };
        let record = self.record(commit).await?;
        Ok(Some((commit.clone(), record)))
    }

    /// Writes `record` as the new commit of the lock `key`.
    async fn write(
        &self,
        key: &RecordKey,
        record: &LockRecord,
        expected: Option<&str>,
    ) -> Result<String, StateError> {
        self.store
            .commit(key, &record.to_toml_string(), &[], expected)
            .await
    }

    /// Pushes one swap of a lock ref with the meta lease; a failure is read as the store reads
    /// it (a lost lease is `Contention`).
    async fn push(&self, swap: RefSwap, meta: &str) -> Result<(), StateError> {
        let swaps = vec![swap];
        match self.store.push(swaps.clone(), meta).await {
            Ok(()) => Ok(()),
            Err(failure) => Err(self.store.after_failed_push(failure, &swaps).await),
        }
    }

    async fn take(&self, name: &str, purpose: &str) -> Result<LockRecord, StateError> {
        let key = lock_key(name)?;
        let reference = key.ref_name();
        let policy = self.store.config.retry;
        let mut retries = 0u32;
        loop {
            let remote = self.store.fetch().await?;
            let meta = self.store.meta(&remote).await?;
            let current = self.current(&remote, &reference).await?;
            let mut taken_at = self.clock.now();
            if let Some((_, Some(record))) = &current {
                if record.holder != *self.engine() {
                    return Ok(record.clone());
                }
                // This engine's own leftover lock: the new record must differ from it, so a
                // break from a view of the old one cannot remove the new one.
                taken_at = taken_at.max(record.taken_at.saturating_add(1));
            }
            // A lock this engine released (or had broken) and takes again must differ too.
            let taken_at = self.claim_taken_at(name, taken_at)?;
            // A ref that does not read as a lock of this handoff is replaced under its lease.
            let expected = current.map(|(commit, _)| commit);
            let record = LockRecord {
                holder: self.engine().clone(),
                purpose: purpose.to_string(),
                taken_at,
                expiry_seconds: self.expiry_seconds,
            };
            let commit = self.write(&key, &record, expected.as_deref()).await?;
            let swap = RefSwap {
                reference: reference.clone(),
                new: Some(commit),
                expected,
            };
            let error = match self.push(swap, &meta).await {
                Ok(()) => return Ok(record),
                Err(error) => error,
            };
            // A lost race is read again: the winner's lock is then the answer.
            if !matches!(error, StateError::Contention { .. }) {
                return Err(error);
            }
            if policy.exhausted(retries) {
                return Err(StateError::Contention {
                    attempts: retries.saturating_add(1),
                });
            }
            self.store
                .waiter
                .wait(policy.delay(retries, self.store.waiter.jitter()))
                .await;
            retries += 1;
        }
    }

    /// Pushes one swap of a lock ref alone, with no lease of the meta record.
    async fn push_unleased(&self, swap: RefSwap) -> Result<(), StateError> {
        let config = &self.store.config;
        config
            .git
            .push_cas(
                &config.directory,
                &config.remote,
                std::slice::from_ref(&swap),
                self.store.timeout(),
            )
            .await
            .map_err(remote_error)
    }

    async fn take_unleased(&self, name: &str, purpose: &str) -> Result<LockRecord, StateError> {
        let key = lock_key(name)?;
        let reference = key.ref_name();
        let policy = self.store.config.retry;
        let mut retries = 0u32;
        loop {
            let remote = self.store.fetch().await?;
            let current = self.current(&remote, &reference).await?;
            let mut taken_at = self.clock.now();
            if let Some((_, Some(record))) = &current {
                if record.holder != *self.engine() {
                    return Ok(record.clone());
                }
                taken_at = taken_at.max(record.taken_at.saturating_add(1));
            }
            let taken_at = self.claim_taken_at(name, taken_at)?;
            let expected = current.map(|(commit, _)| commit);
            let record = LockRecord {
                holder: self.engine().clone(),
                purpose: purpose.to_string(),
                taken_at,
                expiry_seconds: self.expiry_seconds,
            };
            let commit = self.write(&key, &record, expected.as_deref()).await?;
            let swap = RefSwap {
                reference: reference.clone(),
                new: Some(commit),
                expected: expected.clone(),
            };
            let error = match self.push_unleased(swap).await {
                Ok(()) => return Ok(record),
                Err(error) => error,
            };
            // A lost race is read again: the winner's lock is then the answer. A failure git did
            // not name as a lost lease (two creations of the ref at once) still is one when the
            // ref no longer holds what the take expected.
            let lost = match &error {
                StateError::Contention { .. } => true,
                StateError::RemoteUnreachable(_) => false,
                _ => self
                    .store
                    .fetch()
                    .await
                    .is_ok_and(|remote| remote.get(&reference) != expected.as_ref()),
            };
            if !lost {
                return Err(error);
            }
            if policy.exhausted(retries) {
                return Err(StateError::Contention {
                    attempts: retries.saturating_add(1),
                });
            }
            self.store
                .waiter
                .wait(policy.delay(retries, self.store.waiter.jitter()))
                .await;
            retries += 1;
        }
    }

    async fn release_unleased(&self, name: &str) -> Result<(), StateError> {
        let key = lock_key(name)?;
        let reference = key.ref_name();
        let remote = self.store.fetch().await?;
        let commit = match self.current(&remote, &reference).await? {
            None => return Ok(()),
            Some((commit, Some(record))) if record.holder == *self.engine() => commit,
            Some((_, Some(record))) => {
                return Err(StateError::Denied(format!(
                    "the lock {reference} is held by engine {}, not by this bongos ({})",
                    record.holder,
                    self.engine()
                )));
            }
            Some((commit, None)) => {
                return Err(StateError::Denied(format!(
                    "the lock {reference} holds commit {commit}, which is not a lock of this bongos"
                )));
            }
        };
        self.push_unleased(RefSwap {
            reference,
            new: None,
            expected: Some(commit),
        })
        .await
    }

    /// This engine's lock `name` on a fresh read: its commit, record and the meta commit.
    /// Refused when the lock is held by another engine or does not read as a lock; `None` when
    /// the lock is gone.
    async fn own(
        &self,
        key: &RecordKey,
    ) -> Result<Option<(String, LockRecord, String)>, StateError> {
        let reference = key.ref_name();
        let remote = self.store.fetch().await?;
        let meta = self.store.meta(&remote).await?;
        match self.current(&remote, &reference).await? {
            None => Ok(None),
            Some((commit, Some(record))) if record.holder == *self.engine() => {
                Ok(Some((commit, record, meta)))
            }
            Some((_, Some(record))) => Err(StateError::Denied(format!(
                "the lock {reference} is held by engine {}, not by this bongos ({})",
                record.holder,
                self.engine()
            ))),
            Some((commit, None)) => Err(StateError::Denied(format!(
                "the lock {reference} holds commit {commit}, which is not a lock of this bongos"
            ))),
        }
    }

    async fn renew(&self, name: &str) -> Result<(), StateError> {
        let key = lock_key(name)?;
        let Some((commit, old, meta)) = self.own(&key).await? else {
            return Err(StateError::Denied(format!(
                "this bongos does not hold the lock {}",
                key.ref_name()
            )));
        };
        // Each renewal is a new record, so a view of an older one never breaks it.
        let record = LockRecord {
            taken_at: self
                .claim_taken_at(name, self.clock.now().max(old.taken_at.saturating_add(1)))?,
            expiry_seconds: self.expiry_seconds,
            ..old
        };
        let new = self.write(&key, &record, Some(&commit)).await?;
        self.push(
            RefSwap {
                reference: key.ref_name(),
                new: Some(new),
                expected: Some(commit),
            },
            &meta,
        )
        .await
    }

    async fn release(&self, name: &str) -> Result<(), StateError> {
        let key = lock_key(name)?;
        let Some((commit, _, meta)) = self.own(&key).await? else {
            return Ok(());
        };
        self.push(
            RefSwap {
                reference: key.ref_name(),
                new: None,
                expected: Some(commit),
            },
            &meta,
        )
        .await
    }

    async fn break_lock(&self, name: &str, seen: &LockRecord) -> Result<(), StateError> {
        let key = lock_key(name)?;
        let reference = key.ref_name();
        let remote = self.store.fetch().await?;
        let meta = self.store.meta(&remote).await?;
        let commit = match self.current(&remote, &reference).await? {
            Some((commit, Some(record))) if record == *seen => commit,
            // Gone, renewed or taken again since it was seen: not broken.
            _ => return Err(StateError::Contention { attempts: 1 }),
        };
        self.push(
            RefSwap {
                reference,
                new: None,
                expected: Some(commit),
            },
            &meta,
        )
        .await
    }

    async fn views(&self) -> Result<Vec<LockView>, StateError> {
        let remote = self.store.fetch().await?;
        let mut locks: Vec<(String, String)> = remote
            .iter()
            .filter_map(
                |(reference, commit)| match RecordKey::parse_ref(reference)? {
                    RecordKey::Lock(name) => Some((name, commit.clone())),
                    _ => None,
                },
            )
            .collect();
        locks.sort();
        let commits: Vec<String> = locks.iter().map(|(_, commit)| commit.clone()).collect();
        let records = self.store.load(&commits).await?;
        let now = self.clock.now();
        let mut present = Vec::new();
        for ((name, commit), record) in locks.into_iter().zip(records) {
            let Some(record) = record.filter(|record| record.handoff == self.store.config.handoff)
            else {
                continue;
            };
            match LockRecord::parse(&record.body) {
                Ok(lock) => present.push((name, commit, lock)),
                Err(error) => {
                    log::warn!(
                        "the lock {name} at commit {commit} does not read as a lock: {error}"
                    )
                }
            }
        }
        let keys: Vec<String> = present
            .iter()
            .map(|(name, commit, _)| first_seen_key(name, commit))
            .collect();
        let first_seen = self.first_seen(&keys, now)?;
        Ok(present
            .into_iter()
            .zip(first_seen)
            .map(|((name, commit, record), first_seen)| LockView {
                expired: record.expired(first_seen, now),
                age_seconds: now.saturating_sub(first_seen),
                name,
                record,
                commit,
                first_seen,
            })
            .collect())
    }

    /// When each of `keys` was first seen, recording `now` for a new one, and forgets the
    /// sightings of lock commits no longer on the remote.
    fn first_seen(
        &self,
        keys: &[String],
        now: UnixSeconds,
    ) -> Result<Vec<UnixSeconds>, StateError> {
        self.state
            .transact(|tx| {
                let mut kv = tx.authority_kv();
                let mut seen = Vec::with_capacity(keys.len());
                for key in keys {
                    let first = kv
                        .get(key)?
                        .and_then(|value| value.as_integer())
                        .and_then(|value| u64::try_from(value).ok());
                    match first {
                        Some(first) => seen.push(first),
                        None => {
                            let stored = i64::try_from(now).unwrap_or(i64::MAX);
                            kv.put(key, toml::Value::Integer(stored))?;
                            seen.push(now);
                        }
                    }
                }
                for (key, _) in kv.scan(FIRST_SEEN_PREFIX)? {
                    if !keys.contains(&key) {
                        kv.delete(&key)?;
                    }
                }
                Ok(seen)
            })
            .map_err(state_failure)
    }
}
