//! The changed-file record of a task: `hosted/changed-<task>`, the names a hosted job's push of
//! the task's branch changed since its merge base with the default branch.
//!
//! The give-back writes it after the push of the task's work succeeded (and only then), with
//! `queues.fix_scope` on. One record per task: a later give-back of the same task replaces it.
//! The names are sorted and each is kept once; past [`MAX_CHANGED_FILES`] the rest are dropped
//! and `truncated` says so.

use std::collections::BTreeSet;

use bongos_project_repo_model::authority::RecordKey;
use serde::{Deserialize, Serialize};

/// The start of the name of a changed-file record, `changed-<task>`, under `hosted/`.
pub const CHANGED_PREFIX: &str = "changed-";

/// The most names one record keeps.
pub const MAX_CHANGED_FILES: usize = 2000;

/// The name, under `hosted/`, of the changed-file record of `task`.
pub fn changed_name(task: &str) -> String {
    format!("{CHANGED_PREFIX}{task}")
}

/// The key of the changed-file record of `task`.
pub fn changed_key(task: &str) -> RecordKey {
    RecordKey::Hosted(changed_name(task))
}

/// The task a record name is the changed-file record of, if it is one.
pub fn changed_task(name: &str) -> Option<&str> {
    name.strip_prefix(CHANGED_PREFIX)
        .filter(|task| !task.is_empty())
}

/// The names a task's branch changed since its merge base with the default branch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedRecord {
    pub task: String,
    /// The changed names, sorted, each once, at most [`MAX_CHANGED_FILES`].
    pub files: Vec<String>,
    /// Whether names past [`MAX_CHANGED_FILES`] were dropped.
    #[serde(default)]
    pub truncated: bool,
    /// The commit the task's branch was at when the names were listed.
    pub head: String,
}

impl ChangedRecord {
    /// The record of `task` at `head` with `files`: sorted, each once, the first
    /// [`MAX_CHANGED_FILES`] kept. Empty names are not names and are left out.
    pub fn new(
        task: impl Into<String>,
        head: impl Into<String>,
        files: impl IntoIterator<Item = String>,
    ) -> Self {
        let unique: BTreeSet<String> = files.into_iter().filter(|name| !name.is_empty()).collect();
        let truncated = unique.len() > MAX_CHANGED_FILES;
        Self {
            task: task.into(),
            files: unique.into_iter().take(MAX_CHANGED_FILES).collect(),
            truncated,
            head: head.into(),
        }
    }

    /// The record's body as it is written.
    pub fn to_body(&self) -> Result<String, String> {
        serde_json::to_string(self).map_err(|error| error.to_string())
    }

    /// The record a body holds.
    pub fn parse(body: &str) -> Result<Self, String> {
        serde_json::from_str(body).map_err(|error| error.to_string())
    }
}
