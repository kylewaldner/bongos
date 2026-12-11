//! Per-lane pickup: which commit's definitions a lane's next job reads. Pure.
//!
//! A lane's range is every classified change after the commit it last took (or the fleet
//! commit, the newest every lane may take, when that is newer) up to master; its verdict covers
//! the whole range. Walking it in order, the lane advances past changes outside the roll and
//! live ones, past changes marked safe whose canary passed, and past marked changes it probes as
//! the canary; it stops before the first stop-first change, before a marked change another lane
//! probes or that is held, and, with automatic rolling off, after the last applied change.
//!
//! The lane table (`lane = None`) walks the same way over the lane-table inputs only: lane files
//! and profile values. It never answers stop-first.

use std::collections::BTreeMap;

use crate::compat::{Kind, PROFILE_GLOB, PathClass};
use crate::roll::{CanaryRow, CanaryState, ChangeRow, CommitAt};

/// A commit with its landing order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Point {
    pub seq: u64,
    pub commit: String,
}

impl From<&CommitAt> for Point {
    fn from(at: &CommitAt) -> Self {
        Self {
            seq: at.seq,
            commit: at.commit.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PickupInput<'a> {
    /// The lane asking; `None` for the lane table.
    pub lane: Option<&'a str>,
    /// The commit the lane last took (for the lane table: the commit it is read at now), when
    /// it is known.
    pub lane_commit: Option<Point>,
    /// Row `fleet`; `None` before anything was recorded.
    pub fleet_commit: Option<Point>,
    /// The verified commit.
    pub master: &'a str,
    /// Every classified change, in landing order.
    pub changes: &'a [ChangeRow],
    pub canary: Option<&'a CanaryRow>,
    /// The stop-first changes whose rollout a person agreed to, by sequence number, with the
    /// reason given to a lane that asks meanwhile.
    pub stop_first: &'a BTreeMap<u64, String>,
    /// `roll.automatic`.
    pub automatic: bool,
    /// Row `applied_upto`'s sequence number, which bounds the walk while `automatic` is off.
    pub applied_upto: Option<u64>,
    /// How many lanes the project has: with one, the canary rule has no effect.
    pub lanes: usize,
    /// Whether the lane may become (or stay) the canary.
    pub may_be_canary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Use(String),
    Wait(String),
    StopFirst(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub answer: Answer,
    /// The landing order of the commit answered, when it is known.
    pub seq: Option<u64>,
    /// The canary row to write: the lane became the canary, or the canary moved to a newer
    /// marked change.
    pub canary: Option<CanaryRow>,
}

/// Whether a change marked safe at `seq` has passed its canary.
pub fn passed(seq: u64, fleet: Option<&Point>, canary: Option<&CanaryRow>) -> bool {
    fleet.is_some_and(|fleet| seq <= fleet.seq)
        || canary.is_some_and(|canary| canary.state == CanaryState::Passed && seq <= canary.seq)
}

/// The kind of `change` restricted to the lane-table inputs: lane files (never safe) and
/// profile values. `None` when it touches neither.
pub fn table_kind(change: &ChangeRow) -> Option<Kind> {
    let profile = crate::glob::Globs::lossy(&[PROFILE_GLOB]);
    let mut kind = None;
    for file in &change.files {
        let class = if file.path.starts_with("lanes/") {
            Kind::StopFirst
        } else if profile.is_match(&file.path) {
            match file.class {
                PathClass::Outside => Kind::Outside,
                PathClass::Live => Kind::Live,
                PathClass::StopFirst | PathClass::NeverSafe(_) => Kind::StopFirst,
            }
        } else {
            continue;
        };
        kind = kind.max(Some(class));
    }
    kind
}

pub fn decide(input: &PickupInput) -> Decision {
    let Some(fleet) = &input.fleet_commit else {
        // Nothing recorded yet (first start): master.
        return Decision {
            answer: Answer::Use(input.master.to_string()),
            seq: None,
            canary: None,
        };
    };
    let base = match &input.lane_commit {
        Some(lane) if lane.seq > fleet.seq => lane.clone(),
        _ => fleet.clone(),
    };
    let mut at = base.clone();
    let mut canary_row: Option<CanaryRow> = None;
    let canary = input.canary;
    for change in input.changes.iter().filter(|change| change.seq > base.seq) {
        if !input.automatic && input.applied_upto.is_none_or(|upto| change.seq > upto) {
            break;
        }
        let kind = match input.lane {
            Some(_) => change.kind,
            None => match table_kind(change) {
                Some(kind) => kind,
                None => Kind::Outside,
            },
        };
        let take = match kind {
            Kind::Outside | Kind::Live => true,
            Kind::Marked if input.lanes <= 1 || passed(change.seq, Some(fleet), canary) => true,
            Kind::Marked => {
                let lane = input.lane.filter(|_| input.may_be_canary);
                match (lane, canary_row.as_ref().or(canary)) {
                    (None, _) => false,
                    (Some(_), Some(row)) if row.state == CanaryState::Held => false,
                    (Some(lane), Some(row))
                        if row.state == CanaryState::Probing && row.lane != lane =>
                    {
                        false
                    }
                    (Some(lane), row) => {
                        let moves = row.is_none_or(|row| {
                            row.lane != lane
                                || row.state != CanaryState::Probing
                                || change.seq > row.seq
                        });
                        if moves {
                            canary_row = Some(CanaryRow {
                                seq: change.seq,
                                commit: change.commit.clone(),
                                lane: lane.to_string(),
                                passes: 0,
                                state: CanaryState::Probing,
                                note: String::new(),
                            });
                        }
                        true
                    }
                }
            }
            Kind::StopFirst => {
                if input.lane.is_some()
                    && let Some(reason) = input.stop_first.get(&change.seq)
                {
                    return Decision {
                        answer: Answer::StopFirst(reason.clone()),
                        seq: Some(at.seq),
                        canary: canary_row,
                    };
                }
                false
            }
        };
        if !take {
            break;
        }
        at = Point {
            seq: change.seq,
            commit: change.commit.clone(),
        };
    }
    Decision {
        answer: Answer::Use(at.commit),
        seq: Some(at.seq),
        canary: canary_row,
    }
}

/// The commit the routing table at `path` is read at, for a run that may take `base`: the walk
/// over the changes after it that touch `path`, advancing past each that is outside the roll,
/// live, or marked safe with its canary passed (or probed by `lane`), and stopping at the first
/// that is not. Changes that do not touch the file leave it as it is, so the commit answered is
/// the last change taken (or `base`).
pub fn routing_commit(
    path: &str,
    base: &Point,
    fleet: Option<&Point>,
    changes: &[ChangeRow],
    canary: Option<&CanaryRow>,
    lane: Option<&str>,
) -> String {
    let mut at = base.commit.clone();
    for change in changes
        .iter()
        .filter(|change| change.seq > base.seq)
        .filter(|change| change.files.iter().any(|file| file.path == path))
    {
        let take = match change.kind {
            Kind::Outside | Kind::Live => true,
            Kind::Marked => {
                passed(change.seq, fleet, canary)
                    || canary.is_some_and(|canary| {
                        canary.state == CanaryState::Probing
                            && lane == Some(canary.lane.as_str())
                            && change.seq <= canary.seq
                    })
            }
            Kind::StopFirst => false,
        };
        if !take {
            break;
        }
        at = change.commit.clone();
    }
    at
}
