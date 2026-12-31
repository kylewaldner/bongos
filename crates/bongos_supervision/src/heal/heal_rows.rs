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

pub(crate) use crate::core::heal_store::HEAL_NAMESPACE;

/// The key of the row a heal's change was created with: `changes/<change id>`.
pub(crate) fn change_key(change_id: &str) -> String {
    format!("changes/{change_id}")
}

/// The key of the row a heal's independent review wrote: `review/<change id>`.
pub(crate) fn review_key(change_id: &str) -> String {
    format!("review/{change_id}")
}

/// What a heal's change is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum HealChangeKind {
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
pub(crate) struct HealChangeRow {
    pub heal_id: String,
    pub kind: HealChangeKind,
    /// The workflow the heal is of.
    pub workflow: String,
    /// The workflow's notes file, relative to `definitions/`.
    pub notes_path: String,
}

/// The verdict of a review that lets a fix land.
pub(crate) const SHIP: &str = "ship";

/// Row `heal/review/<change id>`: what the heal's independent review said of the change.
///
/// `reviewer_session` is the session id of the review try, and `fix_sessions` the session id of
/// every fix try of the heal; the review counts only when it ran in none of them. The
/// `reviewed_digest` is [`change_digest`] of the files the review saw, so a change whose files
/// differ now (after a rebase, say) is not approved by it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct HealReviewRow {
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
pub(crate) fn in_task_tree(path: &str) -> bool {
    path == TASK_FILE
        || path == PLAN_FILE
        || path.starts_with(&format!("{TASKS_DIR}/"))
        || path.starts_with(&format!("{DOCUMENTS_DIR}/"))
}

/// The digest a review row records: sha256, in lowercase hex, over the changed files outside the
/// task tree sorted by path, each as its path, a NUL, then a kind byte and what follows it: `0`
/// for a file the change removes (or that cannot be read); `1` for a regular file, then its
/// executable bit (`0` or `1`, always `0` off unix), its length as 8 little-endian bytes and its
/// bytes; `2` for a symlink, then the length of its target text as 8 little-endian bytes and that
/// text (the link is never followed); `3` for a path under a symlinked directory. `root` is the
/// change's checkout (with `definitions/` under it); `files` are relative to `definitions/`.
pub(crate) fn change_digest(root: &Path, files: &[(String, FileChange)]) -> String {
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
        if !safe_relative(path) {
            hasher.update([0u8]);
            continue;
        }
        if has_symlink_parent(&definitions, path) {
            hasher.update([3u8]);
            continue;
        }
        let full = definitions.join(path);
        let Ok(metadata) = std::fs::symlink_metadata(&full) else {
            hasher.update([0u8]);
            continue;
        };
        if metadata.file_type().is_symlink() {
            let target = std::fs::read_link(&full)
                .map(|target| target.to_string_lossy().into_owned())
                .unwrap_or_default();
            hasher.update([2u8]);
            hasher.update((target.len() as u64).to_le_bytes());
            hasher.update(target.as_bytes());
        } else if let Ok(bytes) = std::fs::read(&full) {
            hasher.update([1u8]);
            hasher.update([is_executable(&metadata) as u8]);
            hasher.update((bytes.len() as u64).to_le_bytes());
            hasher.update(&bytes);
        } else {
            hasher.update([0u8]);
        }
    }
    hex::encode(hasher.finalize())
}

#[cfg(unix)]
fn is_executable(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_metadata: &std::fs::Metadata) -> bool {
    false
}

/// Whether a directory above `path` (relative to `definitions`) is a symlink.
fn has_symlink_parent(definitions: &Path, path: &str) -> bool {
    let mut current = definitions.to_path_buf();
    let parts: Vec<&str> = path.split('/').collect();
    for part in &parts[..parts.len().saturating_sub(1)] {
        current.push(part);
        if std::fs::symlink_metadata(&current).is_ok_and(|m| m.file_type().is_symlink()) {
            return true;
        }
    }
    false
}

/// Whether the file at `path` (relative to `definitions/` under the checkout `root`) or any
/// directory above it is a symlink.
pub(crate) fn has_symlink(root: &Path, path: &str) -> bool {
    let definitions = root.join(DEFINITIONS_DIR);
    safe_relative(path)
        && (has_symlink_parent(&definitions, path)
            || std::fs::symlink_metadata(definitions.join(path))
                .is_ok_and(|m| m.file_type().is_symlink()))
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
pub(crate) trait HealRows: Send + Sync + 'static {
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
pub(crate) struct ProjectStateRows {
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
