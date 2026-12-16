//! Whether another engine still writes, judged by one reader of a remote authority's shared state.
//!
//! Each engine's ledger ref (`ledger/<engine id>`) changes whenever that engine writes. A reader
//! remembers when it first saw each engine's ledger ref at its current version, by its own clock
//! (never the other engine's), and takes an engine whose ledger ref has not changed for
//! `lock_expiry_seconds` since then as stopped: what it holds is shown as stale. Nothing here
//! releases anything.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, MutexGuard};

use bongos_project_repo::Fresh;
use bongos_project_repo_model::authority::{EngineId, RecordKey, UnixSeconds};

/// The ledger ref of `engine`.
pub fn ledger_key(engine: &EngineId) -> RecordKey {
    RecordKey::Ledger(engine.clone())
}

/// One engine's ledger ref as this reader saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Seen {
    version: Option<String>,
    first_seen: UnixSeconds,
}

/// The ledger refs of the other engines as one reader saw them.
pub(crate) struct LedgerWatch {
    /// The reader's own engine, never stale to itself.
    engine: EngineId,
    lock_expiry_seconds: u64,
    seen: Mutex<BTreeMap<EngineId, Seen>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl LedgerWatch {
    pub(crate) fn new(engine: EngineId, lock_expiry_seconds: u64) -> LedgerWatch {
        LedgerWatch {
            engine,
            lock_expiry_seconds,
            seen: Mutex::new(BTreeMap::new()),
        }
    }

    /// The other engines of `holders`: those whose ledger refs a view reads.
    pub(crate) fn others<'a>(
        &self,
        holders: impl IntoIterator<Item = &'a EngineId>,
    ) -> BTreeSet<EngineId> {
        holders
            .into_iter()
            .filter(|engine| *engine != &self.engine)
            .cloned()
            .collect()
    }

    /// Remembers when each of `engines`' ledger ref was first seen at its current version, and
    /// forgets the engines that no longer hold anything.
    pub(crate) fn note(&self, engines: &BTreeSet<EngineId>, ledgers: &Fresh, now: UnixSeconds) {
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

    /// Whether `engine` is stale at `now`: another engine whose ledger ref this reader has seen
    /// unchanged for `lock_expiry_seconds`. The reader's own engine never is.
    pub(crate) fn is_stale(&self, engine: &EngineId, now: UnixSeconds) -> bool {
        if engine == &self.engine {
            return false;
        }
        locked(&self.seen).get(engine).is_some_and(|seen| {
            now >= seen.first_seen && now - seen.first_seen >= self.lock_expiry_seconds
        })
    }
}
