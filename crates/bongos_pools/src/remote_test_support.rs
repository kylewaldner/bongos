//! A remote authority's shared state kept in memory, for the tests of the stores that live on it.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use bongos_project_repo::{
    Fresh, LedgerAppend, RecordWrite, RetryWaiter, SharedState, StateError, Swapped, Versioned,
};
use bongos_project_repo_model::authority::{EngineId, RecordKey};
use futures::channel::oneshot;
use gpui::{BackgroundExecutor, Task};

use crate::remote_pools::{PoolRecord, pool_key};
use crate::store_test_support::NOW;

/// A remote shared state kept in memory: each record has a version, and a swap applies all of
/// its writes only when every record still has the version the write names.
#[derive(Default)]
pub(crate) struct FakeRemote {
    pub(crate) records: Arc<Records>,
    /// Every read and swap fails as if the remote could not be reached.
    pub(crate) unreachable: Mutex<bool>,
    /// The next swap lands, but its answer is lost on the way back.
    pub(crate) lose_next_answer: Mutex<bool>,
    /// The next swap fails as if the remote could not be reached, writing nothing; reads and the
    /// swaps after it are answered.
    pub(crate) fail_next_swap: Mutex<bool>,
    /// The next swap waits for the gate to open before it is checked and applied.
    pub(crate) gate: Mutex<Option<(BackgroundExecutor, oneshot::Receiver<()>)>>,
    pub(crate) swaps: Mutex<u32>,
    pub(crate) reads: Mutex<u32>,
    /// The reads that named each record.
    key_reads: Mutex<HashMap<RecordKey, u32>>,
    /// The next read that names the key waits for the gate to open before it reads.
    read_gate: Mutex<Option<(RecordKey, BackgroundExecutor, oneshot::Receiver<()>)>>,
    /// Runs as the next swap arrives, before it is checked: another engine's change that lands
    /// between this engine's read and its swap.
    before_next_swap: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

/// The records of the remote, with the versions they were written at.
#[derive(Default)]
pub(crate) struct Records {
    pub(crate) records: Mutex<HashMap<RecordKey, Versioned>>,
    next_version: Mutex<u64>,
    lost_swaps: Mutex<u32>,
}

impl Records {
    /// The records at `keys` that exist.
    fn read(&self, keys: &[RecordKey]) -> Fresh {
        let records = self.records.lock().unwrap();
        Fresh {
            records: keys
                .iter()
                .filter_map(|key| records.get(key).map(|record| (key.clone(), record.clone())))
                .collect(),
        }
    }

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

    pub(crate) fn lost_swaps(&self) -> u32 {
        *self.records.lost_swaps.lock().unwrap()
    }

    /// Writes `key` as another engine would, whatever its version.
    pub(crate) fn put(&self, key: RecordKey, body: &str) {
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

    /// The body of the record at `key`, if there is one.
    pub(crate) fn body(&self, key: &RecordKey) -> Option<String> {
        self.records
            .records
            .lock()
            .unwrap()
            .get(key)
            .map(|record| record.body.clone())
    }

    /// The holds of the pool's record, by engine and request id.
    pub(crate) fn holds(&self, pool: &str) -> Vec<(String, u64)> {
        let Some(body) = self.body(&pool_key(pool).unwrap()) else {
            return Vec::new();
        };
        let record: PoolRecord = toml::from_str(&body).unwrap();
        record
            .holds
            .iter()
            .map(|hold| (hold.engine.to_string(), hold.hold.request.0))
            .collect()
    }

    pub(crate) fn swaps(&self) -> u32 {
        *self.swaps.lock().unwrap()
    }

    pub(crate) fn reads(&self) -> u32 {
        *self.reads.lock().unwrap()
    }

    /// How many reads named `key`.
    pub(crate) fn reads_of(&self, key: &RecordKey) -> u32 {
        self.key_reads
            .lock()
            .unwrap()
            .get(key)
            .copied()
            .unwrap_or(0)
    }

    /// Holds the next read that names `key` until the returned sender is used (or dropped).
    pub(crate) fn gate_next_read_of(
        &self,
        key: RecordKey,
        executor: &BackgroundExecutor,
    ) -> oneshot::Sender<()> {
        let (open, gate) = oneshot::channel();
        *self.read_gate.lock().unwrap() = Some((key, executor.clone(), gate));
        open
    }

    /// Runs `change` as the next swap arrives, before that swap is checked.
    pub(crate) fn before_next_swap(&self, change: impl FnOnce() + Send + 'static) {
        *self.before_next_swap.lock().unwrap() = Some(Box::new(change));
    }

    pub(crate) fn set_unreachable(&self, unreachable: bool) {
        *self.unreachable.lock().unwrap() = unreachable;
    }

    /// Fails the next swap (and only it) as if the remote could not be reached, writing nothing.
    pub(crate) fn fail_next_swap(&self) {
        *self.fail_next_swap.lock().unwrap() = true;
    }

    /// Holds the next swap until the returned sender is used (or dropped).
    pub(crate) fn gate_next_swap(&self, executor: &BackgroundExecutor) -> oneshot::Sender<()> {
        let (open, gate) = oneshot::channel();
        *self.gate.lock().unwrap() = Some((executor.clone(), gate));
        open
    }

    fn unreachable() -> StateError {
        StateError::RemoteUnreachable("the remote did not answer".to_string())
    }
}

impl SharedState for FakeRemote {
    fn read_fresh(&self, keys: &[RecordKey]) -> Task<Result<Fresh>> {
        *self.reads.lock().unwrap() += 1;
        {
            let mut key_reads = self.key_reads.lock().unwrap();
            for key in keys {
                *key_reads.entry(key.clone()).or_default() += 1;
            }
        }
        if *self.unreachable.lock().unwrap() {
            return Task::ready(Err(FakeRemote::unreachable().into()));
        }
        let gated = {
            let mut gate = self.read_gate.lock().unwrap();
            match gate.as_ref() {
                Some((key, _, _)) if keys.contains(key) => gate.take(),
                _ => None,
            }
        };
        if let Some((_, executor, gate)) = gated {
            // Read only once the gate opens, as a slow fetch would be.
            let records = self.records.clone();
            let keys = keys.to_vec();
            return executor.spawn(async move {
                gate.await.ok();
                Ok(records.read(&keys))
            });
        }
        Task::ready(Ok(self.records.read(keys)))
    }

    fn swap(&self, writes: Vec<RecordWrite>) -> Task<Result<Swapped, StateError>> {
        *self.swaps.lock().unwrap() += 1;
        let change = self.before_next_swap.lock().unwrap().take();
        if let Some(change) = change {
            change();
        }
        if *self.unreachable.lock().unwrap() {
            return Task::ready(Err(FakeRemote::unreachable()));
        }
        if std::mem::take(&mut *self.fail_next_swap.lock().unwrap()) {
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
pub(crate) struct InstantWaiter;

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
pub(crate) struct Clock(Arc<AtomicU64>);

impl Clock {
    pub(crate) fn new() -> Clock {
        Clock(Arc::new(AtomicU64::new(NOW.0 / 1000)))
    }

    pub(crate) fn seconds(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }

    pub(crate) fn advance(&self, seconds: u64) {
        self.0.fetch_add(seconds, Ordering::SeqCst);
    }
}

pub(crate) fn engine(name: &str) -> EngineId {
    EngineId::new(name).unwrap()
}
