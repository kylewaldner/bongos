//! Registries other features fill from their `init`: exporters of their state into a snapshot,
//! and sources of activity that a restore must wait for.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use parking_lot::Mutex;
use util::rel_path::RelPathBuf;

use crate::state::{StateRead, StateTx};

/// Writes one feature's `kv` state into a snapshot and reads it back on restore.
pub trait StateExporter: Send + Sync + 'static {
    /// The file or folder of the snapshot this exporter owns.
    fn namespace(&self) -> &str;

    /// The files of the snapshot, relative to its root.
    fn export(&self, read: &StateRead) -> Result<Vec<(RelPathBuf, String)>>;

    /// Replaces the feature's state with the files of a snapshot.
    fn import(&self, tx: &mut StateTx, files: &[(RelPathBuf, String)]) -> Result<()>;

    /// Adds to the feature's state the records of `files` (in the snapshot's layout) it lacks,
    /// leaving everything it has as it is. An exporter that cannot merge refuses, which is the
    /// default.
    fn import_missing(&self, tx: &mut StateTx, files: &[(RelPathBuf, String)]) -> Result<()> {
        let _ = (tx, files);
        anyhow::bail!(
            "the {} state cannot take records without being replaced",
            self.namespace()
        )
    }
}

/// Reports work running against a project (runs, lanes), which a restore refuses to replace.
pub trait ActivitySource: Send + Sync + 'static {
    fn name(&self) -> &str;

    /// A line for each activity running in the project, empty when idle.
    fn activity(&self, project_id: &str) -> Vec<String>;

    /// Asks the activity of the project to stop at its next job boundary (a run between two
    /// steps, a lane between two jobs), so a restore can follow. Returns at once; the
    /// activity ends later. A source that cannot be stopped from here says so.
    fn stop_at_job_boundary(&self, project_id: &str) -> Result<()> {
        let _ = project_id;
        anyhow::bail!(
            "{} cannot be stopped from here; stop it where it runs",
            self.name()
        )
    }

    /// Holds back new work in the project (a run or lane job that would start) until
    /// [`Self::release_new_work`]: a restore takes the hold before it checks the activity and
    /// releases it once its import ended, so no job starts between the check and the import
    /// and writes the state the restore replaces. Work held back starts after the release, or
    /// is refused with a message that says to try again. A source that never starts work
    /// implements it with an empty body.
    fn hold_new_work(&self, project_id: &str);

    /// Ends a hold of [`Self::hold_new_work`]; held work may start again.
    fn release_new_work(&self, project_id: &str);
}

pub struct StateExporters {
    exporters: Mutex<Vec<Arc<dyn StateExporter>>>,
}

static GLOBAL_EXPORTERS: StateExporters = StateExporters {
    exporters: Mutex::new(Vec::new()),
};

impl StateExporters {
    pub fn global() -> &'static Self {
        &GLOBAL_EXPORTERS
    }

    pub fn register(&self, exporter: Arc<dyn StateExporter>) {
        self.exporters.lock().push(exporter);
    }

    pub fn all(&self) -> Vec<Arc<dyn StateExporter>> {
        self.exporters.lock().clone()
    }
}

pub struct ActivitySources {
    sources: Mutex<Vec<Arc<dyn ActivitySource>>>,
}

static GLOBAL_ACTIVITY_SOURCES: ActivitySources = ActivitySources {
    sources: Mutex::new(Vec::new()),
};

impl ActivitySources {
    pub fn global() -> &'static Self {
        &GLOBAL_ACTIVITY_SOURCES
    }

    pub fn register(&self, source: Arc<dyn ActivitySource>) {
        self.sources.lock().push(source);
    }

    pub fn all(&self) -> Vec<Arc<dyn ActivitySource>> {
        self.sources.lock().clone()
    }
}

/// Keeps per-machine records about projects outside the project's folder (inbox items, chats,
/// pins), which removing a project counts in its listing and then forgets.
pub trait MachineRecordSource: Send + Sync + 'static {
    fn name(&self) -> &str;

    /// What the source holds for the project, as `(what, how many)` (`("chats", 2)`).
    fn count(&self, project_id: &str) -> Vec<(String, usize)>;

    /// The files or folders the source keeps for the project, which a remove deletes.
    fn paths(&self, project_id: &str) -> Vec<PathBuf>;

    /// Drops every record the source holds for the project.
    fn forget(&self, project_id: &str) -> Result<()>;
}

/// Deletes `paths` one by one, in order. A file already gone is fine; any other failure is
/// returned at once and leaves the files after it, so a rerun deletes the rest.
pub fn remove_files(paths: &[PathBuf]) -> Result<()> {
    for path in paths {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(
                    anyhow::Error::new(error).context(format!("cannot delete {}", path.display()))
                );
            }
        }
    }
    Ok(())
}

pub struct MachineRecordSources {
    sources: Mutex<Vec<Arc<dyn MachineRecordSource>>>,
}

static GLOBAL_MACHINE_RECORD_SOURCES: MachineRecordSources = MachineRecordSources {
    sources: Mutex::new(Vec::new()),
};

impl MachineRecordSources {
    pub fn global() -> &'static Self {
        &GLOBAL_MACHINE_RECORD_SOURCES
    }

    pub fn register(&self, source: Arc<dyn MachineRecordSource>) {
        self.sources.lock().push(source);
    }

    pub fn all(&self) -> Vec<Arc<dyn MachineRecordSource>> {
        self.sources.lock().clone()
    }

    /// The counts of every source for the project, in the order the sources registered.
    pub fn counts(&self, project_id: &str) -> Vec<(String, usize)> {
        self.all()
            .iter()
            .flat_map(|source| source.count(project_id))
            .collect()
    }
}

#[cfg(test)]
mod remove_files_tests {
    use super::remove_files;

    #[test]
    fn failure_stops_and_rerun_deletes_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first");
        let missing = dir.path().join("missing");
        let blocked = dir.path().join("blocked");
        let last = dir.path().join("last");
        std::fs::write(&first, "a").unwrap();
        std::fs::write(&last, "b").unwrap();
        std::fs::create_dir(&blocked).unwrap();
        std::fs::write(blocked.join("inner"), "c").unwrap();

        let paths = vec![first.clone(), missing, blocked.clone(), last.clone()];
        let error = remove_files(&paths).unwrap_err();
        assert!(error.to_string().contains("cannot delete"));
        assert!(!first.exists());
        assert!(last.exists());

        std::fs::remove_dir_all(&blocked).unwrap();
        remove_files(&paths).unwrap();
        assert!(!last.exists());
    }
}
