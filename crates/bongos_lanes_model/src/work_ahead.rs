//! Step pipelining types: the `[pipeline]` table of the lane table, the record of a leaf worked
//! ahead of its parent, and why a leaf was or was not taken.
//!
//! Nothing here reads a clock or a store. Ids are plain strings (task, run and commit ids) and
//! the start marker of a pending merge is a value the caller injects.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::state::{LaneId, TaskId};

/// Default for `safe_point_wait_seconds`: how long a worked-ahead run waits at a safe point for
/// its parent before it gives up waiting.
pub const DEFAULT_SAFE_POINT_WAIT_SECONDS: u32 = 120;
/// Default for `remote_poll_seconds`: how often the state of a parent on a remote is polled.
pub const DEFAULT_REMOTE_POLL_SECONDS: u32 = 60;

/// The `[pipeline]` table of `lanes.toml`.
///
/// - `enabled` (bool, default `false`): whether leaves may be worked ahead of their parent.
/// - `safe_point_wait_seconds` (integer, default 120).
/// - `remote_poll_seconds` (integer, default 60).
///
/// An absent table is the default, which is off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PipelineSettings {
    /// The line of the `[pipeline]` table; `None` when the table is absent.
    pub line: Option<usize>,
    pub enabled: bool,
    pub safe_point_wait_seconds: u32,
    pub remote_poll_seconds: u32,
}

impl Default for PipelineSettings {
    fn default() -> Self {
        Self {
            line: None,
            enabled: false,
            safe_point_wait_seconds: DEFAULT_SAFE_POINT_WAIT_SECONDS,
            remote_poll_seconds: DEFAULT_REMOTE_POLL_SECONDS,
        }
    }
}

impl PipelineSettings {
    /// Whether the table is written in the file.
    pub fn is_present(&self) -> bool {
        self.line.is_some()
    }
}

/// Where a worked-ahead leaf stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkAheadState {
    Active,
    /// The parent changed after the leaf started.
    ParentChanged,
    Parked,
}

/// A merge of the parent's commit into the child that has started and not finished.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingMerge {
    /// The parent commit being merged.
    pub parent_sha: String,
    /// When the merge started: a marker the caller passes in, never read from a clock here.
    pub started_at: String,
}

/// A leaf being worked ahead of its parent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkAheadRecord {
    pub child: TaskId,
    pub parent: TaskId,
    /// The dependency edge that was worked ahead of, as the graph names it.
    pub edge: String,
    pub state: WorkAheadState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<LaneId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_merge: Option<PendingMerge>,
}

/// Why a leaf is not worked ahead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkAheadReason {
    /// Pipelining is off (the table or the user setting).
    SwitchOff,
    /// The leaf or a group above it opted out with `pipeline = false`.
    OptedOut,
    /// The edge is on a group, not a leaf.
    EdgeOnGroup,
    /// The leaf waits on more than one parent.
    TwoParents,
    /// The parent is not in review yet.
    ParentNotInReview,
    /// The parent's own parent is not complete.
    GrandparentNotComplete,
    /// The parent already has a leaf worked ahead of it.
    WorkAheadUsed,
    /// No lane is free for it.
    NoFreeLane,
    /// The leaf shares an area with a running task.
    Area,
}

impl fmt::Display for WorkAheadReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            WorkAheadReason::SwitchOff => "pipelining is off",
            WorkAheadReason::OptedOut => "opted out of pipelining",
            WorkAheadReason::EdgeOnGroup => "the dependency is on a group",
            WorkAheadReason::TwoParents => "waits on two parents",
            WorkAheadReason::ParentNotInReview => "the parent is not in review",
            WorkAheadReason::GrandparentNotComplete => "the parent's own parent is not complete",
            WorkAheadReason::WorkAheadUsed => "the parent already has work ahead of it",
            WorkAheadReason::NoFreeLane => "no free lane to work ahead on",
            WorkAheadReason::Area => "shares an area with a running task",
        })
    }
}

/// What was decided for a leaf.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkAheadVerdict {
    Taken,
    Refused(WorkAheadReason),
}

/// One leaf and what was decided for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkAheadLine {
    pub leaf: TaskId,
    pub verdict: WorkAheadVerdict,
}

impl WorkAheadLine {
    pub fn taken(leaf: TaskId) -> Self {
        Self {
            leaf,
            verdict: WorkAheadVerdict::Taken,
        }
    }

    pub fn refused(leaf: TaskId, reason: WorkAheadReason) -> Self {
        Self {
            leaf,
            verdict: WorkAheadVerdict::Refused(reason),
        }
    }
}

/// Counts of what pipelining did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Counters {
    pub taken: u64,
    pub parked: u64,
    pub parent_changed: u64,
    pub merged: u64,
    pub refused: u64,
}
