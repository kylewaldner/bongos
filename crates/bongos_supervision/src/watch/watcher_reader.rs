//! The watcher host's reader of a project's definitions: the files under `watchers/` at master's
//! verified commit, read with `git ls-tree` and `git show <commit>:<path>` (the reader main has).
//! The verified commit comes from the project's state store opened for reading only.

use std::collections::BTreeMap;

use bongos_project_repo::{Git, Location, StateStore};
use bongos_project_repo_model::layout::DEFINITIONS_DIR;

use crate::watch::watcher_folder::WATCHERS_FOLDER;

/// Reads `watchers/` at the verified commit of the project at `location`.
pub struct VerifiedDefinitions {
    location: Location,
    git: Git,
}

impl VerifiedDefinitions {
    pub fn new(location: Location, git: Git) -> Self {
        Self { location, git }
    }

    fn verified_commit(&self) -> Result<Option<String>, String> {
        let reader =
            StateStore::open_reader(&self.location).map_err(|error| format!("{error:#}"))?;
        reader
            .read(|read| read.verified_commit())
            .map_err(|error| format!("{error:#}"))
    }

    /// Every file under `watchers/` (declarations and scripts), text by path relative to the
    /// definitions folder. Empty when no commit is verified yet.
    pub fn watcher_files(&self) -> Result<BTreeMap<String, String>, String> {
        let Some(commit) = self.verified_commit()? else {
            return Ok(BTreeMap::new());
        };
        let repository = &self.location.repository;
        let folder = format!("{DEFINITIONS_DIR}/{WATCHERS_FOLDER}");
        let listing = bongos_git::run_blocking(self.git.run_raw(
            repository,
            &["ls-tree", "-r", "-z", "--name-only", &commit, "--", &folder],
        ))
        .map_err(|error| error.to_string())?;
        let mut files = BTreeMap::new();
        for path in listing
            .split(|byte| *byte == 0)
            .filter(|path| !path.is_empty())
        {
            let path = String::from_utf8_lossy(path).into_owned();
            let Some(relative) = path
                .strip_prefix(DEFINITIONS_DIR)
                .and_then(|rest| rest.strip_prefix('/'))
            else {
                continue;
            };
            let object = format!("{commit}:{path}");
            let text = bongos_git::run_blocking(self.git.run_raw(repository, &["show", &object]))
                .map_err(|error| error.to_string())?;
            files.insert(
                relative.to_string(),
                String::from_utf8_lossy(&text).into_owned(),
            );
        }
        Ok(files)
    }
}
