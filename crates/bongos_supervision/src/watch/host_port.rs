//! One port over everything the watch side reads or starts outside its own pass: the watcher
//! definitions, the live probes, the scripts, the host spawner, process liveness and the
//! participant's view of a project. The watcher host, the snapshot writer and the supervision
//! participant each take one `Arc<dyn HostPort>`; [`RealHostPort`] answers it from the machine.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use bongos_project_profile::ProfileDrive;
use bongos_supervision_model::pass::Inputs;
use bongos_supervision_model::snapshot::{Snapshot, Writer};
use bongos_unattended::mounts::{MountCheck, SystemMounts, expected_present};
use bongos_workflow::process::{ProcessRecord, record_alive};
use gpui::App;
use serde_json::Value;

use crate::router::writer_wiring::EngineSnapshotSource;
use crate::watch::snapshot_writer::{Observed, ProgramHostSpawner, system_process_alive};
use crate::watch::watcher_reader::VerifiedDefinitions;
use crate::watch::watcher_scripts::{ProgramScripts, ScriptJob};

/// Why a host port call failed: the text the implementation gave.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct HostError(pub String);

/// The watch side's outside world. Every method takes `&self`; an implementation that needs
/// mutation keeps it behind a lock.
pub trait HostPort: Send + Sync {
    /// Every file under `watchers/` (declarations and scripts) at master's verified commit, text
    /// by path relative to the definitions folder. Empty when no commit is verified yet.
    fn watcher_files(&self) -> Result<BTreeMap<String, String>, HostError>;
    /// Whether the snapshot's writer process still exists.
    fn writer_alive(&self, writer: &Writer) -> bool;
    /// The free space and the mounts the snapshot's locations and drives need.
    fn probe_inputs(&self, snapshot: &Snapshot) -> Inputs;
    /// Runs one watcher script; the result is the raw `$BONGOS_RESULT` value, or why there is
    /// none.
    fn run_script(&self, job: &ScriptJob) -> Result<Value, HostError>;
    /// Starts the watcher host of `project_id`, detached in a session of its own.
    fn spawn_host(&self, project_id: &str) -> Result<(), HostError>;
    /// Whether `pid` runs with `start_time` (as the system reports it); with no start time
    /// known, whether `pid` runs at all.
    fn process_alive(&self, pid: u32, start_time: Option<u64>) -> bool;
    /// The project's state folder (`<project folder>/state`); `None` when this process does not
    /// know the project.
    fn state_dir(&self, project: &str, cx: &App) -> Option<PathBuf>;
    /// The project's runs, lanes, waits, locations and drives as they are now.
    fn observe(&self, project: &str, cx: &App) -> Observed;
}

/// [`HostPort`] over the machine: git and the program runner for the definitions and scripts, the
/// process table, the disks and mounts, this executable as the host spawner, and the projects
/// open in this process. The part a process does not have (a window has no definitions reader, a
/// watcher host has no projects) answers as unavailable.
pub struct RealHostPort {
    definitions: Option<VerifiedDefinitions>,
    scripts: Option<Mutex<ProgramScripts>>,
    spawner: Result<ProgramHostSpawner, String>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl RealHostPort {
    pub fn new(
        definitions: Option<VerifiedDefinitions>,
        scripts: Option<ProgramScripts>,
        spawner: Result<ProgramHostSpawner, String>,
    ) -> Self {
        Self {
            definitions,
            scripts: scripts.map(Mutex::new),
            spawner,
        }
    }

    /// The port of a watcher host process: it reads the definitions and runs the scripts.
    pub fn for_watcher_host(definitions: VerifiedDefinitions, scripts: ProgramScripts) -> Self {
        Self::new(
            Some(definitions),
            Some(scripts),
            Err("a watcher host starts no watcher host".to_string()),
        )
    }

    /// The port of a writer process: it starts `bongos --watcher-host` from this executable.
    pub fn for_writer() -> Self {
        Self::new(None, None, ProgramHostSpawner::current_exe())
    }
}

impl HostPort for RealHostPort {
    fn watcher_files(&self) -> Result<BTreeMap<String, String>, HostError> {
        match &self.definitions {
            Some(definitions) => definitions.watcher_files().map_err(HostError),
            None => Err(HostError("this process reads no definitions".to_string())),
        }
    }

    fn writer_alive(&self, writer: &Writer) -> bool {
        writer.pid != 0
            && record_alive(ProcessRecord {
                pid: writer.pid,
                start_time: writer.start_time.max(0) as u64,
            })
    }

    fn probe_inputs(&self, snapshot: &Snapshot) -> Inputs {
        let mut inputs = Inputs::default();
        if !snapshot.locations.is_empty() {
            let disks = sysinfo::Disks::new_with_refreshed_list();
            for location in &snapshot.locations {
                let path = Path::new(&location.path);
                let Some(existing) = path
                    .ancestors()
                    .find(|ancestor| ancestor.exists())
                    .and_then(|existing| existing.canonicalize().ok())
                else {
                    continue;
                };
                if let Some(disk) = disks
                    .list()
                    .iter()
                    .filter(|disk| existing.starts_with(disk.mount_point()))
                    .max_by_key(|disk| disk.mount_point().as_os_str().len())
                {
                    inputs.free_bytes.insert(
                        location.name.clone(),
                        (disk.available_space(), disk.total_space()),
                    );
                }
            }
        }
        for drive in &snapshot.drives {
            let profile_drive = ProfileDrive {
                name: drive.name.clone(),
                mount: drive.mount.clone().into(),
                label: None,
                role: String::new(),
                floor_bytes: None,
                hint: None,
            };
            let present = !matches!(
                expected_present(&profile_drive, &SystemMounts, None),
                MountCheck::Missing
            );
            inputs.mounts_present.insert(drive.name.clone(), present);
        }
        inputs
    }

    fn run_script(&self, job: &ScriptJob) -> Result<Value, HostError> {
        match &self.scripts {
            Some(scripts) => lock(scripts).run(job).map_err(HostError),
            None => Err(HostError("this process runs no scripts".to_string())),
        }
    }

    fn spawn_host(&self, project_id: &str) -> Result<(), HostError> {
        match &self.spawner {
            Ok(spawner) => spawner.spawn(project_id).map_err(HostError),
            Err(error) => Err(HostError(error.clone())),
        }
    }

    fn process_alive(&self, pid: u32, start_time: Option<u64>) -> bool {
        system_process_alive(pid, start_time)
    }

    fn state_dir(&self, project: &str, cx: &App) -> Option<PathBuf> {
        EngineSnapshotSource.state_dir(project, cx)
    }

    fn observe(&self, project: &str, cx: &App) -> Observed {
        EngineSnapshotSource.observe(project, cx)
    }
}
