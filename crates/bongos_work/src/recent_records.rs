//! The recent workspaces of a project, for a project removal: every local entry of the recent
//! history with a path under one of the project's folders is counted and dropped, so the recent
//! projects list does not offer a folder that is gone. The history keeps no file of its own.
//!
//! The source is read from any thread, so the folders of a project come from an injected lookup
//! that must not need the main thread.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use bongos_project_repo::{MachineRecordSource, ProjectHooks, is_within};
use workspace::{WorkspaceDb, WorkspaceId};

/// The name of the source.
pub const SOURCE_NAME: &str = "recent workspaces";

/// The folders of a project (by id); empty for a project the record does not know.
pub type ProjectPaths = Arc<dyn Fn(&str) -> Vec<PathBuf> + Send + Sync>;

/// The recent workspaces under the folders of a project.
pub struct RecentWorkspaces {
    db: WorkspaceDb,
    project_paths: ProjectPaths,
}

impl RecentWorkspaces {
    pub fn new(db: WorkspaceDb, project_paths: ProjectPaths) -> Self {
        Self { db, project_paths }
    }

    /// The entries with a path under a folder of the project.
    fn entries(&self, project_id: &str) -> Result<Vec<WorkspaceId>> {
        let roots = (self.project_paths)(project_id);
        if roots.is_empty() {
            return Ok(Vec::new());
        }
        Ok(self
            .db
            .local_recent_workspace_paths()?
            .into_iter()
            .filter(|(_, paths)| {
                paths
                    .paths()
                    .iter()
                    .any(|path| roots.iter().any(|root| is_within(path, root)))
            })
            .map(|(id, _)| id)
            .collect())
    }
}

impl MachineRecordSource for RecentWorkspaces {
    fn name(&self) -> &str {
        SOURCE_NAME
    }

    fn count(&self, project_id: &str) -> Vec<(String, usize)> {
        let count = self.entries(project_id).map_or(0, |entries| entries.len());
        vec![("recent workspaces".to_string(), count)]
    }

    fn paths(&self, _project_id: &str) -> Vec<PathBuf> {
        Vec::new()
    }

    fn forget(&self, project_id: &str) -> Result<()> {
        for id in self.entries(project_id)? {
            futures::executor::block_on(self.db.delete_workspace_by_id(id))?;
        }
        Ok(())
    }
}

/// Registers the recent workspaces source in `hooks`.
pub fn init(db: WorkspaceDb, project_paths: ProjectPaths, hooks: &ProjectHooks) {
    hooks
        .machine_record_sources
        .push(Arc::new(RecentWorkspaces::new(db, project_paths)));
}
