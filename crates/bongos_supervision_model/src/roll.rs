//! The roll coordinator's rows a heal writes, in the project state namespace `roll`. Pure data
//! and key functions.
//!
//! - `lane/<lane id>`: [`LaneCommit`], the definition commit the lane's job runs on: written when
//!   a heal reruns the job on a new commit, in the same transaction as the lane's own record of
//!   its job.
//! - `rerun/<run id>`: [`RerunRow`], a healed run whose lane may not take the fix yet; the
//!   rollout that applies the fix reruns it and deletes the row.

use serde::{Deserialize, Serialize};

use crate::snapshot::Timestamp;

/// The `kv` namespace of the roll coordinator's rows.
pub const ROLL_NAMESPACE: &str = "roll";
pub const LANE_PREFIX: &str = "lane/";
pub const RERUN_PREFIX: &str = "rerun/";

pub fn lane_key(lane: &str) -> String {
    format!("{LANE_PREFIX}{lane}")
}

pub fn rerun_key(run: &str) -> String {
    format!("{RERUN_PREFIX}{run}")
}

/// Row `lane/<lane id>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneCommit {
    pub commit: String,
    /// The job run that runs on it.
    pub run: String,
    pub at: Timestamp,
}

/// Row `rerun/<run id>`: the failed node of `run` (failure key `key`) is rerun on `commit` (the
/// fix heal `heal_id` landed) once the rollout lets the run's lane take it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RerunRow {
    pub run: String,
    pub key: String,
    pub heal_id: String,
    pub commit: String,
}

impl LaneCommit {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn from_json(text: &str) -> Result<Self, String> {
        serde_json::from_str(text).map_err(|error| error.to_string())
    }
}

impl RerunRow {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn from_json(text: &str) -> Result<Self, String> {
        serde_json::from_str(text).map_err(|error| error.to_string())
    }
}
