//! The inbox items of a project, for a project removal: the items whose target is a task of the
//! project (`task:<id>`) are counted and deleted; items with another target or none are kept.
//!
//! The sources are read from any thread, so which tasks belong to the project comes from an
//! injected lookup that must not need the main thread.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use bongos_inbox_model::maildir::{self, ScanOptions};
use bongos_project_repo::{MachineRecordSource, ProjectHooks, remove_files};

use crate::InboxDirs;
use crate::targets::TASK_SCHEME;

/// The name of the source.
pub const SOURCE_NAME: &str = "inbox";

/// Whether a task (second argument) belongs to a project (first argument).
pub type TaskOfProject = Arc<dyn Fn(&str, &str) -> bool + Send + Sync>;

/// The inbox items about the tasks of a project.
pub struct InboxRecords {
    dirs: InboxDirs,
    task_of_project: TaskOfProject,
}

impl InboxRecords {
    pub fn new(dirs: InboxDirs, task_of_project: TaskOfProject) -> Self {
        Self {
            dirs,
            task_of_project,
        }
    }

    /// The item files (`new/`, `cur/` and `archive/`) aimed at a task of the project. A missing
    /// inbox has none; an unreadable item is not the project's.
    fn item_paths(&self, project_id: &str) -> Vec<PathBuf> {
        let options = ScanOptions {
            include_archive: true,
        };
        let Ok(entries) = maildir::scan_with(&self.dirs.root, options) else {
            return Vec::new();
        };
        let mut cache = maildir::ParseCache::new();
        let results = cache.parse(&entries);
        entries
            .into_iter()
            .zip(results)
            .filter(|(_, result)| {
                let Ok(item) = result.as_ref() else {
                    return false;
                };
                item.target
                    .as_deref()
                    .and_then(|target| target.strip_prefix(TASK_SCHEME))
                    .and_then(|rest| rest.strip_prefix(':'))
                    .is_some_and(|task_id| (self.task_of_project)(project_id, task_id))
            })
            .map(|(entry, _)| entry.path)
            .collect()
    }
}

impl MachineRecordSource for InboxRecords {
    fn name(&self) -> &str {
        SOURCE_NAME
    }

    fn count(&self, project_id: &str) -> Vec<(String, usize)> {
        vec![("inbox items".to_string(), self.item_paths(project_id).len())]
    }

    fn paths(&self, project_id: &str) -> Vec<PathBuf> {
        self.item_paths(project_id)
    }

    fn forget(&self, project_id: &str) -> Result<()> {
        remove_files(&self.item_paths(project_id))
    }
}

/// Registers the inbox source in `hooks`.
pub fn init(dirs: InboxDirs, task_of_project: TaskOfProject, hooks: &ProjectHooks) {
    hooks
        .machine_record_sources
        .push(Arc::new(InboxRecords::new(dirs, task_of_project)));
}
