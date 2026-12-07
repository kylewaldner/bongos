//! The run-state rows the landing hooks of heals read, in the `kv` namespace `heal`, and the
//! digest of a change's files a review row records.
//!
//! Both rows are written by the heal coordinator, never by the healer: `changes/<change id>` when
//! it creates the change, `review/<change id>` when the heal's independent review said ship.

use std::path::Path;

use bongos_project_repo::{Location, RepositoryLocations, StateStore};
use bongos_project_repo_model::FileChange;
use bongos_project_repo_model::layout::{
    DEFINITIONS_DIR, DOCUMENTS_DIR, PLAN_FILE, TASK_FILE, TASKS_DIR,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// The `kv` namespace of the heal coordinator's rows.
pub const HEAL_NAMESPACE: &str = "heal";

/// The key of the row a heal's change was created with: `changes/<change id>`.
pub fn change_key(change_id: &str) -> String {
    format!("changes/{change_id}")
}

/// The key of the row a heal's independent review wrote: `review/<change id>`.
pub fn review_key(change_id: &str) -> String {
    format!("review/{change_id}")
}

/// What a heal's change is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HealChangeKind {
    /// The fix of the failure: lands only through an independent review that said ship.
    Fix,
    /// The workflow's notes file only.
    Notes,
    /// A change only a person may approve (it touches what the healer may not).
    Proposal,
    /// A test case the heal added.
    Test,
}

/// Row `heal/changes/<change id>`: the heal that made the change and what it is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealChangeRow {
    pub heal_id: String,
    pub kind: HealChangeKind,
    /// The workflow the heal is of.
    pub workflow: String,
    /// The workflow's notes file, relative to `definitions/`.
    pub notes_path: String,
}

/// The verdict of a review that lets a fix land.
pub const SHIP: &str = "ship";

/// Row `heal/review/<change id>`: what the heal's independent review said of the change.
///
/// `reviewer_session` is the session id of the review try, and `fix_sessions` the session id of
/// every fix try of the heal; the review counts only when it ran in none of them. The
/// `reviewed_digest` is [`change_digest`] of the files the review saw, so a change whose files
/// differ now (after a rebase, say) is not approved by it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealReviewRow {
    pub heal_id: String,
    /// `ship`, `fix_first` or `block`.
    pub verdict: String,
    /// The review round, from 1.
    pub round: u32,
    pub reviewer_session: String,
    #[serde(default)]
    pub fix_sessions: Vec<String>,
    pub reviewed_digest: String,
    /// When the coordinator wrote the row (RFC 3339); not read by the hooks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

impl HealChangeRow {
    pub fn to_value(&self) -> toml::Value {
        toml::Value::try_from(self).expect("a heal change row is a table")
    }
}

impl HealReviewRow {
    pub fn to_value(&self) -> toml::Value {
        toml::Value::try_from(self).expect("a heal review row is a table")
    }
}

/// Whether `path` (relative to `definitions/`) is in the task tree: the top group's `task.toml`
/// and `plan.md`, and everything under `tasks/` and `documents/`.
pub fn in_task_tree(path: &str) -> bool {
    path == TASK_FILE
        || path == PLAN_FILE
        || path.starts_with(&format!("{TASKS_DIR}/"))
        || path.starts_with(&format!("{DOCUMENTS_DIR}/"))
}

/// The digest a review row records: sha256, in lowercase hex, over the changed files outside the
/// task tree sorted by path, each as its path, a NUL, then `0` for a file the change removes or
/// `1`, its length as 8 little-endian bytes and its bytes. `root` is the change's checkout (with
/// `definitions/` under it); `files` are relative to `definitions/`.
pub fn change_digest(root: &Path, files: &[(String, FileChange)]) -> String {
    let mut paths: Vec<&str> = files
        .iter()
        .map(|(path, _)| path.as_str())
        .filter(|path| !in_task_tree(path))
        .collect();
    paths.sort_unstable();
    paths.dedup();
    let definitions = root.join(DEFINITIONS_DIR);
    let mut hasher = Sha256::new();
    for path in paths {
        hasher.update(path.as_bytes());
        hasher.update([0u8]);
        let blob = safe_relative(path).then(|| std::fs::read(definitions.join(path)).ok());
        match blob.flatten() {
            Some(bytes) => {
                hasher.update([1u8]);
                hasher.update((bytes.len() as u64).to_le_bytes());
                hasher.update(&bytes);
            }
            None => hasher.update([0u8]),
        }
    }
    hex::encode(hasher.finalize())
}

/// Whether `path` stays inside the folder it is relative to.
pub(crate) fn safe_relative(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

/// Reads the `heal` rows of a project by id.
pub trait HealRows: Send + Sync + 'static {
    /// The row at `key` of the `heal` namespace of project `project_id`; `None` when there is
    /// none or it cannot be read.
    fn get(&self, project_id: &str, key: &str) -> Option<toml::Value>;

    fn change(&self, project_id: &str, change_id: &str) -> Option<HealChangeRow> {
        self.get(project_id, &change_key(change_id))?
            .try_into()
            .ok()
    }

    fn review(&self, project_id: &str, change_id: &str) -> Option<HealReviewRow> {
        self.get(project_id, &review_key(change_id))?
            .try_into()
            .ok()
    }
}

/// The rows of the projects this machine records, read from each project's state store with a
/// reader (which never writes and never takes the writer's lock).
pub struct ProjectStateRows {
    locations_file: std::path::PathBuf,
}

impl ProjectStateRows {
    /// Over the project locations recorded in `locations_file`.
    pub fn new(locations_file: impl Into<std::path::PathBuf>) -> Self {
        Self {
            locations_file: locations_file.into(),
        }
    }

    /// Over this machine's record of project locations.
    pub fn of_this_machine() -> Self {
        Self::new(RepositoryLocations::default_path())
    }

    fn location(&self, project_id: &str) -> Option<Location> {
        RepositoryLocations::load(&self.locations_file)
            .ok()?
            .location(project_id)
            .cloned()
    }
}

impl HealRows for ProjectStateRows {
    fn get(&self, project_id: &str, key: &str) -> Option<toml::Value> {
        let location = self.location(project_id)?;
        let reader = StateStore::open_reader(&location).ok()?;
        match reader.read(|read| read.kv(HEAL_NAMESPACE).get(key)) {
            Ok(row) => row,
            Err(error) => {
                log::error!("supervision: reading heal row {key} of {project_id}: {error:#}");
                None
            }
        }
    }
}
