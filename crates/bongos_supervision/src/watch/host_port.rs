//! One port over everything the watch side reads or starts outside its own pass: the watcher
//! definitions, the live probes, the scripts, the host spawner, process liveness and the
//! participant's view of a project. It carries the methods of [`DefinitionReader`], [`Probe`],
//! [`ScriptRunner`], [`HostSpawner`], [`Liveness`] and [`SnapshotSource`] under distinct names, so
//! one `Arc<dyn HostPort>` stands for all six.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};

use bongos_supervision_model::pass::Inputs;
use bongos_supervision_model::snapshot::{Snapshot, Writer};
use gpui::App;
use serde_json::Value;

use crate::watch::snapshot_writer::{HostSpawner, Liveness, Observed};
use crate::watch::supervision_participant::SnapshotSource;
use crate::watch::watcher_host::{DefinitionReader, Probe};
use crate::watch::watcher_scripts::{ScriptJob, ScriptRunner};

/// Why a host port call failed: the text the wrapped implementation gave.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct HostError(pub String);

/// The watch side's outside world. Every method takes `&self`; an implementation that needs
/// mutation keeps it behind a lock.
pub trait HostPort: Send + Sync {
    /// [`DefinitionReader::watcher_files`].
    fn watcher_files(&self) -> Result<BTreeMap<String, String>, HostError>;
    /// [`Probe::writer_alive`].
    fn writer_alive(&self, writer: &Writer) -> bool;
    /// [`Probe::inputs`].
    fn probe_inputs(&self, snapshot: &Snapshot) -> Inputs;
    /// [`ScriptRunner::run`].
    fn run_script(&self, job: &ScriptJob) -> Result<Value, HostError>;
    /// [`HostSpawner::spawn`].
    fn spawn_host(&self, project_id: &str) -> Result<(), HostError>;
    /// [`Liveness::alive`].
    fn process_alive(&self, pid: u32, start_time: Option<u64>) -> bool;
    /// [`SnapshotSource::state_dir`].
    fn state_dir(&self, project: &str, cx: &App) -> Option<PathBuf>;
    /// [`SnapshotSource::observe`].
    fn observe(&self, project: &str, cx: &App) -> Observed;
}

/// [`HostPort`] over the six existing implementations. Each sits behind a lock, so the port is
/// `Send + Sync` whenever the wrapped ones are `Send`.
pub struct RealHostPort {
    definitions: Mutex<Box<dyn DefinitionReader + Send>>,
    probe: Mutex<Box<dyn Probe + Send>>,
    scripts: Mutex<Box<dyn ScriptRunner + Send>>,
    spawner: Mutex<Box<dyn HostSpawner>>,
    liveness: Mutex<Box<dyn Liveness>>,
    source: Mutex<Box<dyn SnapshotSource + Send>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl RealHostPort {
    pub fn new(
        definitions: Box<dyn DefinitionReader + Send>,
        probe: Box<dyn Probe + Send>,
        scripts: Box<dyn ScriptRunner + Send>,
        spawner: Box<dyn HostSpawner>,
        liveness: Box<dyn Liveness>,
        source: Box<dyn SnapshotSource + Send>,
    ) -> Self {
        Self {
            definitions: Mutex::new(definitions),
            probe: Mutex::new(probe),
            scripts: Mutex::new(scripts),
            spawner: Mutex::new(spawner),
            liveness: Mutex::new(liveness),
            source: Mutex::new(source),
        }
    }
}

impl HostPort for RealHostPort {
    fn watcher_files(&self) -> Result<BTreeMap<String, String>, HostError> {
        lock(&self.definitions).watcher_files().map_err(HostError)
    }

    fn writer_alive(&self, writer: &Writer) -> bool {
        lock(&self.probe).writer_alive(writer)
    }

    fn probe_inputs(&self, snapshot: &Snapshot) -> Inputs {
        lock(&self.probe).inputs(snapshot)
    }

    fn run_script(&self, job: &ScriptJob) -> Result<Value, HostError> {
        lock(&self.scripts).run(job).map_err(HostError)
    }

    fn spawn_host(&self, project_id: &str) -> Result<(), HostError> {
        lock(&self.spawner).spawn(project_id).map_err(HostError)
    }

    fn process_alive(&self, pid: u32, start_time: Option<u64>) -> bool {
        lock(&self.liveness).alive(pid, start_time)
    }

    fn state_dir(&self, project: &str, cx: &App) -> Option<PathBuf> {
        lock(&self.source).state_dir(project, cx)
    }

    fn observe(&self, project: &str, cx: &App) -> Observed {
        lock(&self.source).observe(project, cx)
    }
}
