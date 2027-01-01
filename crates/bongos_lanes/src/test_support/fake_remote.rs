//! An in-memory remote shared state for the claim tests, and the records the claim and hosted
//! tests put on it.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::Result;
use bongos_hosted_model::note::{EndClass, HostedNote};
use bongos_lanes_model::{OwnerState, TaskId};
use bongos_project_repo::{
    Fresh, LedgerAppend, RecordWrite, SharedState, StateError, Swapped, Versioned,
};
use bongos_project_repo_model::authority::{EngineId, RecordKey, UnixSeconds};
use bongos_work_model::{ResultKind, ResultState};
use futures::channel::oneshot;
use gpui::{BackgroundExecutor, Task};
use parking_lot::Mutex;

use crate::remote_claims::{ClaimResult, KeptState, TaskClaim, task_key};

pub type Hook = Box<dyn FnOnce(&FakeRemote) + Send>;

/// A remote shared state kept in memory: each record has a version, and a swap applies all of
/// its writes only when every record still has the version the write names.
#[derive(Default)]
pub struct FakeRemote {
    pub records: Mutex<HashMap<RecordKey, Versioned>>,
    pub next_version: Mutex<u64>,
    /// Every swap asked for, in order.
    pub swaps: Mutex<Vec<Vec<RecordWrite>>>,
    /// Every swap fails as if the remote could not be reached.
    pub unreachable: Mutex<bool>,
    /// The next swaps are lost to another writer that leaves no trace.
    pub contend: Mutex<u32>,
    /// Runs once, right before the next swap is checked: another engine's swap landing first.
    pub before_swap: Mutex<Option<Hook>>,
    /// Every read fails as if the remote could not be reached.
    pub unreadable: Mutex<bool>,
    /// The next swap lands at once but its answer waits until the gate opens.
    pub gate: Mutex<Option<(BackgroundExecutor, oneshot::Receiver<()>)>>,
    /// Every swap that writes no lane ref (a release) fails as if the remote could not be
    /// reached.
    pub refuse_releases: Mutex<bool>,
    /// The engines with a ledger ref and when each last wrote it.
    pub ledgers: Mutex<Vec<(EngineId, Option<UnixSeconds>)>>,
    /// How many ledger appends were asked for.
    pub appends: Mutex<usize>,
    /// How many fresh reads were asked for.
    pub reads: Mutex<usize>,
    /// How many times the ledger writes were read (once by each claim that passed over a task a
    /// lane holds).
    pub ledger_reads: Mutex<usize>,
    /// The write budget of the minute is spent.
    pub budget_spent: Mutex<bool>,
}

impl FakeRemote {
    /// Applies `writes` atomically, or none of them on any version mismatch.
    pub fn apply(&self, writes: &[RecordWrite]) -> Result<Swapped, StateError> {
        let mut records = self.records.lock();
        let matches = writes.iter().all(|write| {
            records.get(&write.key).map(|record| record.version.clone()) == write.expected
        });
        if !matches {
            return Err(StateError::Contention { attempts: 1 });
        }
        let mut versions = Vec::new();
        for write in writes {
            match &write.body {
                Some(body) => {
                    let mut next = self.next_version.lock();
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

    pub fn put(&self, key: RecordKey, body: String) {
        let version = self
            .records
            .lock()
            .get(&key)
            .map(|record| record.version.clone());
        self.apply(&[RecordWrite {
            key,
            expected: version,
            body: Some(body),
        }])
        .unwrap();
    }

    pub fn snapshot(&self, keys: &[RecordKey]) -> Fresh {
        let records = self.records.lock();
        Fresh {
            records: keys
                .iter()
                .filter_map(|key| records.get(key).map(|record| (key.clone(), record.clone())))
                .collect(),
        }
    }

    pub fn body(&self, key: &RecordKey) -> Option<String> {
        self.records
            .lock()
            .get(key)
            .map(|record| record.body.clone())
    }

    pub fn swap_count(&self) -> usize {
        self.swaps.lock().len()
    }
}

impl SharedState for FakeRemote {
    fn read_fresh(&self, keys: &[RecordKey]) -> Task<Result<Fresh>> {
        *self.reads.lock() += 1;
        if *self.unreadable.lock() {
            return Task::ready(Err(StateError::RemoteUnreachable(
                "the remote did not answer".to_string(),
            )
            .into()));
        }
        Task::ready(Ok(self.snapshot(keys)))
    }

    fn swap(&self, writes: Vec<RecordWrite>) -> Task<Result<Swapped, StateError>> {
        self.swaps.lock().push(writes.clone());
        let hook = self.before_swap.lock().take();
        if let Some(hook) = hook {
            hook(self);
        }
        if *self.unreachable.lock()
            || (*self.refuse_releases.lock()
                && writes
                    .iter()
                    .all(|write| write.body.is_none() || matches!(write.key, RecordKey::Task(_))))
        {
            return Task::ready(Err(StateError::RemoteUnreachable(
                "the remote did not answer".to_string(),
            )));
        }
        {
            let mut contend = self.contend.lock();
            if *contend > 0 {
                *contend -= 1;
                return Task::ready(Err(StateError::Contention { attempts: 1 }));
            }
        }
        let swapped = self.apply(&writes);
        let gate = self.gate.lock().take();
        match gate {
            Some((executor, gate)) => executor.spawn(async move {
                gate.await.ok();
                swapped
            }),
            None => Task::ready(swapped),
        }
    }

    fn list(
        &self,
        kind: bongos_project_repo_model::authority::RecordKind,
    ) -> Task<Result<Vec<RecordKey>>> {
        let keys = self
            .records
            .lock()
            .keys()
            .filter(|key| kind.includes(key))
            .cloned()
            .collect();
        Task::ready(Ok(keys))
    }

    fn append(&self, _append: LedgerAppend) -> Task<Result<(), StateError>> {
        *self.appends.lock() += 1;
        Task::ready(Ok(()))
    }

    fn ledger_writes(&self) -> Task<Result<Vec<(EngineId, Option<UnixSeconds>)>, StateError>> {
        *self.ledger_reads.lock() += 1;
        Task::ready(Ok(self.ledgers.lock().clone()))
    }

    fn write_budget_spent(&self) -> bool {
        *self.budget_spent.lock()
    }
}

pub fn tkey(id: &str) -> RecordKey {
    task_key(&TaskId::new(id)).unwrap()
}

pub fn task_claim(remote: &FakeRemote, id: &str) -> Option<TaskClaim> {
    remote
        .body(&tkey(id))
        .map(|body| toml::from_str(&body).unwrap())
}

pub fn kept(state: OwnerState, commit: Option<&str>) -> KeptState {
    KeptState {
        state,
        prepared_commit: commit.map(str::to_string),
        finished: BTreeSet::new(),
        finished_todos: BTreeMap::new(),
    }
}

pub fn hosted_note(attempts: u32, tree: &str) -> HostedNote {
    HostedNote {
        attempts,
        class: EndClass::JobTimeLimit,
        tree: tree.to_string(),
        cancels: 0,
        held_by: None,
        ending: None,
        limit_ends: 0,
        usage_ends: 0,
        give_backs: 0,
    }
}

pub fn open_pr(url: &str) -> ClaimResult {
    ClaimResult {
        kind: ResultKind::Pr,
        url: Some(url.to_string()),
        state: Some(ResultState::Open),
        landed: None,
    }
}

/// Puts on `remote` the record of `id` kept halted with its note held by `item` (none with
/// `None`) after two tries, carrying a published result.
pub fn held_halted(remote: &FakeRemote, id: &str, item: Option<&str>) -> TaskClaim {
    let note = HostedNote {
        held_by: item.map(str::to_string),
        ending: Some(bongos_hosted_model::healing::Ending::FixQueued {
            item: item.unwrap_or("fixes#9").to_string(),
        }),
        ..hosted_note(2, "tree-a")
    };
    let record = TaskClaim {
        result: Some(open_pr("https://github.com/acme/widgets/pull/7")),
        ..TaskClaim::released_with(Some(&kept(OwnerState::Halted, Some("c8"))), Some(&note))
            .unwrap()
    };
    remote.put(tkey(id), toml::to_string(&record).unwrap());
    record
}
