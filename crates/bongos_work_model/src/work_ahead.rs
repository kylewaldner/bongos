//! Step pipelining on the task side: the `pipeline = false` opt-out and the name of the parent a
//! leaf is worked ahead of.
//!
//! Nothing here reads or writes a file.

use serde::{Deserialize, Serialize};

use crate::types::{TaskFile, TaskId};

/// Key of the opt-out in a task file's `extra`: `pipeline = false` keeps the task, and every leaf
/// under it when it is a group, from being worked ahead.
pub const PIPELINE_KEY: &str = "pipeline";

/// The parent task a leaf is worked ahead of; the value of `TaskFile::work_ahead_parent`, named.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WorkAheadParent(pub TaskId);

impl WorkAheadParent {
    /// The parent a leaf is worked ahead of, when it is.
    pub fn of(file: &TaskFile) -> Option<Self> {
        file.work_ahead_parent.clone().map(Self)
    }
}

/// Whether `file` itself says `pipeline = false`. An absent key, or any other value, does not.
fn says_no(file: &TaskFile) -> bool {
    matches!(
        file.extra.get(PIPELINE_KEY),
        Some(toml::Value::Boolean(false))
    )
}

/// Whether `task` opted out of being worked ahead: it says `pipeline = false`, or a group above
/// it does (`ancestors` are the groups from the task's parent up, in any order). A leaf's own
/// `false` covers only that leaf.
pub fn opted_out(task: &TaskFile, ancestors: &[&TaskFile]) -> bool {
    says_no(task) || ancestors.iter().any(|group| says_no(group))
}
