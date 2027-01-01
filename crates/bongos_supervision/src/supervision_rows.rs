//! The supervision rows of a project as plain data: what the supervision view and the hand-off
//! are built from. Reading is read-only, so a client window can do it from its own state reader.
//!
//! Rows live in three `kv` namespaces: `supervision` (alerts, wake mode, mutes), `heal` (the heal
//! coordinator's rows) and `roll` (the roll coordinator's rows). A row that does not parse is
//! left out.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use bongos_project_repo::StateRead;
use bongos_supervision_model::estimate::{ESTIMATE_PREFIX, Estimate};
use bongos_supervision_model::heal::{
    ACTIVE_PREFIX, ActiveHeal, HealLine, HealLogRow, KEPT_PREFIX, KeptCopy, LINE_PREFIX,
    LOG_PREFIX, PAUSED_KEY, QUEUE_PREFIX, QueueItem,
};
use bongos_supervision_model::roll::{
    CANARY_KEY, CHANGE_PREFIX, CanaryRow, ChangeRow, CommitAt, FLEET_KEY, JsonRow as _,
    LANE_PREFIX, LaneCommit, ROLL_NAMESPACE, STOP_PREFIX, StopRow,
};
use bongos_supervision_model::router::{AlertRow, WakeMode};

use crate::core::heal_store::{HEAL_NAMESPACE, json_of};
use crate::router::router_store::{RouterRows, SUPERVISION_NAMESPACE, decode_rows};

/// A queued heal trigger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedHeal {
    pub workflow: String,
    pub n: u64,
    pub item: QueueItem,
}

/// Every supervision row of a project.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SupervisionRows {
    /// `supervision/alert/...`, with their keys.
    pub alerts: Vec<(String, AlertRow)>,
    pub wake: Option<WakeMode>,
    /// Run ids with a mute row.
    pub mutes: BTreeSet<String>,
    /// Healing is paused for the project.
    pub paused: bool,
    /// `log/<n>` rows, by `n`.
    pub log: Vec<(u64, HealLogRow)>,
    /// `line/<workflow>` rows.
    pub lines: BTreeMap<String, HealLine>,
    /// `active/<workflow>` rows.
    pub active: BTreeMap<String, ActiveHeal>,
    pub queue: Vec<QueuedHeal>,
    pub kept: Vec<KeptCopy>,
    /// `change/<seq>` rows in landing order.
    pub changes: Vec<ChangeRow>,
    /// `lane/<lane id>` rows.
    pub lane_commits: BTreeMap<String, LaneCommit>,
    pub fleet: Option<CommitAt>,
    /// The `canary` row: the lane probing the newest change marked safe.
    pub canary: Option<CanaryRow>,
    /// `stop/<seq>` rows in landing order.
    pub stops: Vec<StopRow>,
    /// `supervision/estimate/<run id>` rows, with the run id, by run id.
    pub estimates: Vec<(String, Estimate)>,
}

/// The scans of the three namespaces, as the state store returns them.
#[derive(Debug, Clone, Default)]
pub struct RawRows {
    pub supervision: Vec<(String, toml::Value)>,
    pub heal: Vec<(String, toml::Value)>,
    pub roll: Vec<(String, toml::Value)>,
}

fn row<T>(value: &toml::Value, from_json: fn(&str) -> Result<T, String>) -> Option<T> {
    from_json(json_of(value)?).ok()
}

impl SupervisionRows {
    /// Reads the rows from `read`.
    pub fn read(read: &StateRead) -> Result<Self> {
        let mut raw = RawRows {
            supervision: read.kv(SUPERVISION_NAMESPACE).scan("supervision/")?,
            ..RawRows::default()
        };
        let heal = read.kv(HEAL_NAMESPACE);
        for prefix in [
            PAUSED_KEY,
            LOG_PREFIX,
            LINE_PREFIX,
            ACTIVE_PREFIX,
            QUEUE_PREFIX,
            KEPT_PREFIX,
        ] {
            raw.heal.extend(heal.scan(prefix)?);
        }
        let roll = read.kv(ROLL_NAMESPACE);
        for prefix in [
            CHANGE_PREFIX,
            LANE_PREFIX,
            STOP_PREFIX,
            FLEET_KEY,
            CANARY_KEY,
        ] {
            raw.roll.extend(roll.scan(prefix)?);
        }
        Ok(Self::decode(raw))
    }

    /// The rows `raw` holds.
    pub fn decode(raw: RawRows) -> Self {
        let RouterRows {
            alerts,
            mutes,
            wake,
            ..
        } = decode_rows(raw.supervision.clone());
        let mut estimates: Vec<(String, Estimate)> = raw
            .supervision
            .iter()
            .filter_map(|(key, value)| {
                let run = key.strip_prefix(ESTIMATE_PREFIX)?;
                Some((run.to_string(), row(value, Estimate::from_json)?))
            })
            .collect();
        estimates.sort_by(|a, b| a.0.cmp(&b.0));
        let mut rows = Self {
            alerts,
            mutes,
            wake,
            estimates,
            ..Self::default()
        };
        for (key, value) in &raw.heal {
            if key == PAUSED_KEY {
                rows.paused = true;
            } else if let Some(n) = key.strip_prefix(LOG_PREFIX) {
                if let (Ok(n), Some(log)) = (n.parse(), row(value, HealLogRow::from_json)) {
                    rows.log.push((n, log));
                }
            } else if let Some(workflow) = key.strip_prefix(LINE_PREFIX) {
                if let Some(line) = row(value, HealLine::from_json) {
                    rows.lines.insert(workflow.to_string(), line);
                }
            } else if let Some(workflow) = key.strip_prefix(ACTIVE_PREFIX) {
                if let Some(active) = row(value, ActiveHeal::from_json) {
                    rows.active.insert(workflow.to_string(), active);
                }
            } else if let Some(rest) = key.strip_prefix(QUEUE_PREFIX) {
                let parsed = rest
                    .rsplit_once('/')
                    .and_then(|(workflow, n)| Some((workflow.to_string(), n.parse().ok()?)));
                if let (Some((workflow, n)), Some(item)) =
                    (parsed, row(value, QueueItem::from_json))
                {
                    rows.queue.push(QueuedHeal { workflow, n, item });
                }
            } else if key.starts_with(KEPT_PREFIX)
                && let Some(kept) = row(value, KeptCopy::from_json)
            {
                rows.kept.push(kept);
            }
        }
        rows.log.sort_by_key(|(n, _)| *n);
        rows.queue
            .sort_by(|a, b| (&a.workflow, a.n).cmp(&(&b.workflow, b.n)));
        rows.kept
            .sort_by(|a, b| (a.at, &a.heal_id).cmp(&(b.at, &b.heal_id)));
        for (key, value) in &raw.roll {
            if key.starts_with(CHANGE_PREFIX) {
                if let Some(change) = row(value, ChangeRow::from_json) {
                    rows.changes.push(change);
                }
            } else if let Some(lane) = key.strip_prefix(LANE_PREFIX) {
                if let Some(commit) = row(value, LaneCommit::from_json) {
                    rows.lane_commits.insert(lane.to_string(), commit);
                }
            } else if key.starts_with(STOP_PREFIX) {
                if let Some(stop) = row(value, StopRow::from_json) {
                    rows.stops.push(stop);
                }
            } else if key == FLEET_KEY {
                rows.fleet = row(value, CommitAt::from_json);
            } else if key == CANARY_KEY {
                rows.canary = row(value, CanaryRow::from_json);
            }
        }
        rows.changes.sort_by_key(|change| change.seq);
        rows.stops.sort_by_key(|stop| stop.seq);
        rows
    }
}
