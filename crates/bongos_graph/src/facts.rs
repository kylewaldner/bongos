//! The live facts `apply` reads, backed by the project repository: `started` and `held` by 46's
//! [`LiveFacts`] computed for the tree's tasks before `apply` runs, `has_runs` by a listing of
//! `files/<task id>/runs/`.

use std::path::PathBuf;

use bongos_graph_model::StartedFacts;
use bongos_project_repo_model::checks::LiveFacts;

pub struct RepoFacts {
    pub live: LiveFacts,
    /// The project's files folder (`Location::files`).
    pub files: PathBuf,
}

impl StartedFacts for RepoFacts {
    fn started(&self, task: &str) -> bool {
        self.live.started(task)
    }

    fn held(&self, task: &str) -> Option<String> {
        self.live.held(task).map(|reason| reason.to_string())
    }

    fn has_runs(&self, task: &str) -> bool {
        std::fs::read_dir(self.files.join(task).join("runs"))
            .map(|mut entries| entries.next().is_some())
            .unwrap_or(false)
    }
}
