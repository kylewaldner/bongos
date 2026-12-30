//! Fake authority systems for tests: one configurable [`FakeAuthority`] over the local system,
//! and the [`FakeState`] it can write shared state on.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::Result;
use bongos_project_repo_model::authority::{AuthorityRecord, EngineId, Provenance, RecordKey};
use gpui::Task;
use parking_lot::Mutex;

use crate::{
    BackupMode, EngineEnvironment, Fresh, HandoffSide, LandingRoute, LedgerAppend, LocalAuthority,
    Missing, REMOTE_REFS_BACKUP_OFF, RecordWrite, RefreshReport, RemoteLanding, RemoteRestore,
    SharedLocks, SharedState, SharedWrites, StateError, Swapped, Versioned,
};

/// A shared state that loses the first `losses` swaps and gives each read a new version. The
/// first `read_losses` reads meet a ref another writer holds locked (contention).
pub struct FakeState {
    pub losses: Mutex<u32>,
    pub read_losses: Mutex<u32>,
    /// How many reads were answered; each answer's version is `v<count>`.
    pub reads: Mutex<u32>,
    /// Every batch of writes a swap was asked for, in order, lost or won.
    pub swaps: Mutex<Vec<Vec<RecordWrite>>>,
}

impl FakeState {
    /// A state that loses the first `losses` swaps and then wins every one.
    pub fn losing(losses: u32) -> Self {
        Self {
            losses: Mutex::new(losses),
            read_losses: Mutex::new(0),
            reads: Mutex::new(0),
            swaps: Mutex::new(Vec::new()),
        }
    }
}

impl SharedState for FakeState {
    fn read_fresh(&self, keys: &[RecordKey]) -> Task<Result<Fresh>> {
        let mut read_losses = self.read_losses.lock();
        if *read_losses > 0 {
            *read_losses -= 1;
            return Task::ready(Err(StateError::Contention { attempts: 1 }.into()));
        }
        drop(read_losses);
        let mut reads = self.reads.lock();
        *reads += 1;
        let version = format!("v{reads}");
        let records = keys
            .iter()
            .map(|key| {
                (
                    key.clone(),
                    Versioned {
                        version: version.clone(),
                        body: format!("body {version}"),
                    },
                )
            })
            .collect();
        Task::ready(Ok(Fresh { records }))
    }

    fn swap(&self, writes: Vec<RecordWrite>) -> Task<Result<Swapped, StateError>> {
        self.swaps.lock().push(writes.clone());
        let mut losses = self.losses.lock();
        if *losses > 0 {
            *losses -= 1;
            return Task::ready(Err(StateError::Contention { attempts: 1 }));
        }
        Task::ready(Ok(Swapped {
            versions: writes
                .into_iter()
                .map(|write| (write.key, Some("won".to_string())))
                .collect(),
        }))
    }

    fn append(&self, _append: LedgerAppend) -> Task<Result<(), StateError>> {
        Task::ready(Ok(()))
    }
}

/// An authority system for tests: the wrapped [`LocalAuthority`], with whatever the builder
/// changes. A method no knob touches answers what the local system answers, except that
/// [`AuthoritySystem::locks`](crate::AuthoritySystem::locks) is always `None`.
///
/// Defaults: the local system's sentence, shared writes, landing, provenance and approvals; a
/// reachable remote; backups on; no restore from a remote; a refresh that is the local one.
pub struct FakeAuthority {
    local: LocalAuthority,
    remote: Option<Arc<dyn RemoteLanding>>,
    shared: Option<Arc<dyn SharedState>>,
    approvals_here: Option<bool>,
    provenance: Option<Provenance>,
    down: Option<Option<u64>>,
    sentence: Option<String>,
    backups: bool,
    restore_imports: bool,
    restores: AtomicUsize,
    call_log: Option<Arc<std::sync::Mutex<Vec<&'static str>>>>,
    refresh_fails: bool,
}

impl FakeAuthority {
    /// An authority that is `local` in everything until a knob says otherwise.
    pub fn new(local: LocalAuthority) -> Self {
        Self {
            local,
            remote: None,
            shared: None,
            approvals_here: None,
            provenance: None,
            down: None,
            sentence: None,
            backups: true,
            restore_imports: false,
            restores: AtomicUsize::new(0),
            call_log: None,
            refresh_fails: false,
        }
    }

    /// Main lives on `remote`: the landing route goes through it.
    pub fn remote_main(mut self, remote: Arc<dyn RemoteLanding>) -> Self {
        self.remote = Some(remote);
        self
    }

    /// Shared state is written on `state` (a [`FakeState`] or any other [`SharedState`], as
    /// under a remote authority) instead of in the local transaction.
    pub fn shared(mut self, state: Arc<dyn SharedState>) -> Self {
        self.shared = Some(state);
        self
    }

    /// Whether approvals are given on this engine (default: as the local system says).
    pub fn approvals_here(mut self, here: bool) -> Self {
        self.approvals_here = Some(here);
        self
    }

    /// Every value comes from `provenance`, whatever the namespace.
    pub fn provenance(mut self, provenance: Provenance) -> Self {
        self.provenance = Some(provenance);
        self
    }

    /// The connection to the remote is down; `last_fetch` is when a fetch last succeeded.
    pub fn down(mut self, last_fetch: Option<u64>) -> Self {
        self.down = Some(last_fetch);
        self
    }

    /// The sentence saying where the shared state lives (default: the local system's).
    pub fn sentence(mut self, sentence: impl Into<String>) -> Self {
        self.sentence = Some(sentence.into());
        self
    }

    /// Whether state snapshots are backed up; `false` answers
    /// [`REMOTE_REFS_BACKUP_OFF`] as the reason. On by default.
    pub fn backups(mut self, on: bool) -> Self {
        self.backups = on;
        self
    }

    /// A restore from the remote imports the task record `l1` (reported as fetched at 1000)
    /// and is counted by [`Self::restores`]; without this there is no restore from a remote.
    pub fn restore_imports(mut self) -> Self {
        self.restore_imports = true;
        self
    }

    /// Records `"refresh"` and `"settled"` in `log`, in the order they are called.
    pub fn call_log(mut self, log: Arc<std::sync::Mutex<Vec<&'static str>>>) -> Self {
        self.call_log = Some(log);
        self
    }

    /// A refresh answers an error ("the remote is unreachable") instead of the local refresh.
    pub fn refresh_fails(mut self, fails: bool) -> Self {
        self.refresh_fails = fails;
        self
    }

    /// How many restores from the remote were asked for (see [`Self::restore_imports`]).
    pub fn restores(&self) -> usize {
        self.restores.load(Ordering::SeqCst)
    }

    fn log(&self, entry: &'static str) {
        if let Some(log) = &self.call_log {
            log.lock().unwrap().push(entry);
        }
    }
}

impl crate::AuthoritySystem for FakeAuthority {
    fn engine_id(&self) -> &EngineId {
        self.local.engine_id()
    }

    fn record(&self) -> &AuthorityRecord {
        self.local.record()
    }

    fn sentence(&self) -> String {
        match &self.sentence {
            Some(sentence) => sentence.clone(),
            None => self.local.sentence(),
        }
    }

    fn shared(&self) -> SharedWrites {
        match &self.shared {
            Some(state) => SharedWrites::Remote(state.clone()),
            None => self.local.shared(),
        }
    }

    fn landing(&self) -> LandingRoute {
        match &self.remote {
            Some(remote) => LandingRoute::Remote(remote.clone()),
            None => self.local.landing(),
        }
    }

    fn locks(&self) -> Option<Arc<dyn SharedLocks>> {
        None
    }

    fn provenance(&self, namespace: &str) -> Provenance {
        match self.provenance {
            Some(provenance) => provenance,
            None => self.local.provenance(namespace),
        }
    }

    fn remote_unreachable(&self) -> Option<Option<u64>> {
        self.down
    }

    fn approvals_here(&self) -> bool {
        self.approvals_here
            .unwrap_or_else(|| self.local.approvals_here())
    }

    fn readiness(&self, env: &EngineEnvironment) -> Task<Vec<Missing>> {
        self.local.readiness(env)
    }

    fn refresh(&self) -> Task<Result<RefreshReport>> {
        self.log("refresh");
        if self.refresh_fails {
            return Task::ready(Err(anyhow::anyhow!("the remote is unreachable")));
        }
        self.local.refresh()
    }

    fn settled(&self) -> Task<()> {
        self.log("settled");
        self.local.settled()
    }

    fn handoff(&self) -> Arc<dyn HandoffSide> {
        self.local.handoff()
    }

    fn backup(&self) -> BackupMode {
        if self.backups {
            self.local.backup()
        } else {
            BackupMode::Off {
                sentence: REMOTE_REFS_BACKUP_OFF.to_string(),
            }
        }
    }

    fn restore_from_remote(&self) -> Option<Task<Result<RemoteRestore>>> {
        if !self.restore_imports {
            return self.local.restore_from_remote();
        }
        self.restores.fetch_add(1, Ordering::SeqCst);
        Some(Task::ready(Ok(RemoteRestore::Imported(RefreshReport {
            changed: vec![RecordKey::Task("l1".to_string())],
            at: Some(1_000),
        }))))
    }
}
