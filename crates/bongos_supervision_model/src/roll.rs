//! The roll coordinator's rows a heal writes, in the project state namespace `roll`. Pure data
//! and key functions.
//!
//! - `lane/<lane id>`: [`LaneCommit`], the definition commit the lane's job runs on: written when
//!   a heal reruns the job on a new commit, in the same transaction as the lane's own record of
//!   its job.
//! - `rerun/<run id>`: [`RerunRow`], a healed run whose lane may not take the fix yet; the
//!   rollout that applies the fix reruns it and deletes the row.
//!
//! And the rows of per-lane pickup:
//!
//! - `change/<seq>`: [`ChangeRow`], one landed change of master classified, `seq` its landing
//!   order (master is linear, so "commit A is at or after commit B" compares sequence numbers).
//! - `mark/<seq>`: [`MarkRow`], a person's mark on a landed change, which wins over the mark
//!   the change's commit carries.
//! - `fleet`: [`CommitAt`], the newest commit every lane may take.
//! - `canary`: [`CanaryRow`], the lane probing the newest change marked safe.
//! - `applied_upto`: [`CommitAt`], how far lanes advance while automatic rolling is off.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::compat::{FileClass, Kind, Mark};
use crate::snapshot::Timestamp;

/// The `kv` namespace of the roll coordinator's rows.
pub const ROLL_NAMESPACE: &str = "roll";
pub const LANE_PREFIX: &str = "lane/";
pub const RERUN_PREFIX: &str = "rerun/";
pub const CHANGE_PREFIX: &str = "change/";
pub const MARK_PREFIX: &str = "mark/";
pub const FLEET_KEY: &str = "fleet";
pub const CANARY_KEY: &str = "canary";
pub const APPLIED_UPTO_KEY: &str = "applied_upto";

pub fn lane_key(lane: &str) -> String {
    format!("{LANE_PREFIX}{lane}")
}

pub fn rerun_key(run: &str) -> String {
    format!("{RERUN_PREFIX}{run}")
}

/// `change/<seq>`, zero-padded so the keys sort in landing order.
pub fn change_key(seq: u64) -> String {
    format!("{CHANGE_PREFIX}{seq:012}")
}

/// `mark/<seq>`, zero-padded like [`change_key`].
pub fn mark_key(seq: u64) -> String {
    format!("{MARK_PREFIX}{seq:012}")
}

/// The sequence number of a `change/<seq>` or `mark/<seq>` key.
pub fn seq_of_key(key: &str) -> Option<u64> {
    key.strip_prefix(CHANGE_PREFIX)
        .or_else(|| key.strip_prefix(MARK_PREFIX))?
        .parse()
        .ok()
}

/// Who set a change's mark: an author kind (`person`, `agent`, `workflow`, `healer`,
/// `unattributed`) and a name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetBy {
    pub kind: String,
    pub name: String,
}

/// Row `change/<seq>`: a landed change and how it reaches running lanes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeRow {
    pub seq: u64,
    pub commit: String,
    /// Empty for a commit that is not a landing (a split master's resolution).
    pub change_id: String,
    pub subject: String,
    pub kind: Kind,
    pub mark: Mark,
    /// Why the change has its kind.
    pub reason: String,
    pub set_by: SetBy,
    pub landed_at: Timestamp,
    /// The class of each changed file, relative to the definitions folder.
    #[serde(default)]
    pub files: Vec<FileClass>,
}

/// Row `mark/<seq>`: a person's mark on the landed change `seq`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkRow {
    pub mark: Mark,
    pub reason: String,
    pub by: SetBy,
    pub at: Timestamp,
}

/// A commit with its landing order: rows `fleet` and `applied_upto`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitAt {
    pub commit: String,
    pub seq: u64,
    pub at: Timestamp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CanaryState {
    /// The canary lane takes the change; the others wait for its jobs to pass.
    Probing,
    /// Enough of its jobs passed: every lane takes the change.
    Passed,
    /// A job of the canary failed on the change's definitions: the others stay on the last
    /// passed commit until a newer change that is not live lands or a person applies it.
    Held,
}

/// Row `canary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanaryRow {
    /// The newest change marked safe the canary takes.
    pub seq: u64,
    pub commit: String,
    pub lane: String,
    pub passes: u32,
    pub state: CanaryState,
    /// What the last pass or hold said ("passed (job succeeded; verification off)").
    #[serde(default)]
    pub note: String,
}

/// Each row as JSON, the form the rows are stored in.
pub trait JsonRow: Serialize + DeserializeOwned {
    fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    fn from_json(text: &str) -> Result<Self, String> {
        serde_json::from_str(text).map_err(|error| error.to_string())
    }
}

impl JsonRow for ChangeRow {}
impl JsonRow for MarkRow {}
impl JsonRow for CommitAt {}
impl JsonRow for CanaryRow {}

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
