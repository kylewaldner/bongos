//! Lane waits: while unattended runs are on, a lane waiting on its environment (a drive not
//! mounted, a disk below its floor) is checked again every `wait.recheck_seconds` and goes on by
//! itself once the environment is fixed; it is never handed to a person. Every other wait keeps
//! the lanes' own handling.
//!
//! Each environment wait keeps a row `unattended/lane-wait/<lane id>` (`reason`, `since`, `tries`)
//! in the project's state store.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use bongos_lanes::{LaneWaitAction, LaneWaitHandler, LaneWaitHandlers, WindowLanes};
use bongos_lanes_model::{LaneId, WaitReason};
use bongos_project_repo::StateWriter;
use gpui::{App, Task};
use serde::{Deserialize, Serialize};
use settings::Settings as _;

use crate::UnattendedRunsSettings;

/// The state store namespace of unattended runs.
pub const UNATTENDED_NAMESPACE: &str = "unattended";
/// The key prefix of the lane wait rows, followed by the lane id.
pub const LANE_WAIT_PREFIX: &str = "lane-wait/";

/// What unattended runs keep of one lane's environment wait.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneWaitRow {
    /// The text of the wait.
    pub reason: String,
    /// When the lane started waiting with this reason.
    pub since: String,
    /// How many times the wait was checked.
    pub tries: u32,
}

/// The key of `lane`'s row in [`UNATTENDED_NAMESPACE`].
pub fn lane_wait_key(lane: &LaneId) -> String {
    format!("{LANE_WAIT_PREFIX}{lane}")
}

/// Where the rows go: the writer of the project whose lanes wait and the time now, as the lanes
/// write it.
pub(crate) type RowTarget = Box<dyn Fn(&App) -> Option<(Arc<StateWriter>, String)>>;

/// The lanes this window runs, when it runs them.
fn window_lanes(cx: &App) -> Option<(Arc<StateWriter>, String)> {
    let lanes = cx.try_global::<WindowLanes>()?.0.clone()?;
    Some((lanes.parts.writer.clone(), lanes.parts.host.now()))
}

/// Registers the handler of environment waits with the lanes.
pub(crate) fn register(cx: &mut App) {
    LaneWaitHandlers::register(Rc::new(EnvironmentWaits::new(Box::new(window_lanes))), cx);
}

/// The lane wait handler of unattended runs.
pub(crate) struct EnvironmentWaits {
    target: RowTarget,
    /// The reason of each lane's last written row and when it was written. The lanes ask again
    /// at every pass and a row write is itself a pass trigger, so a row is written again only
    /// for a new reason or once a recheck's time passed.
    written: RefCell<BTreeMap<LaneId, (String, Instant)>>,
}

impl EnvironmentWaits {
    pub(crate) fn new(target: RowTarget) -> Self {
        Self {
            target,
            written: RefCell::default(),
        }
    }

    /// Writes the row of `lane` waiting with `reason`: a new one at a new reason, else one more
    /// try of the one there.
    fn record(&self, lane: &LaneId, reason: &str, recheck: Duration, cx: &App) {
        let now = cx.background_executor().now();
        let recent = self
            .written
            .borrow()
            .get(lane)
            .is_some_and(|(written, at)| {
                written == reason && now.saturating_duration_since(*at) < recheck
            });
        if recent {
            return;
        }
        let Some((writer, since)) = (self.target)(cx) else {
            return;
        };
        match writer.transact(|tx| bump_row(tx, lane, reason, since)) {
            Ok(()) => {
                self.written
                    .borrow_mut()
                    .insert(lane.clone(), (reason.to_string(), now));
            }
            Err(error) => log::error!("unattended: recording the wait of {lane}: {error:#}"),
        }
    }
}

fn bump_row(
    tx: &mut bongos_project_repo::StateTx,
    lane: &LaneId,
    reason: &str,
    since: String,
) -> Result<()> {
    let key = lane_wait_key(lane);
    let mut kv = tx.kv(UNATTENDED_NAMESPACE);
    let existing: Option<LaneWaitRow> = kv
        .get(&key)?
        .map(|value| value.try_into())
        .transpose()
        .with_context(|| format!("reading the wait row of {lane}"))?;
    let row = match existing {
        Some(row) if row.reason == reason => LaneWaitRow {
            tries: row.tries.saturating_add(1),
            ..row
        },
        _ => LaneWaitRow {
            reason: reason.to_string(),
            since,
            tries: 1,
        },
    };
    let value = toml::Value::try_from(&row).context("serializing a lane wait row")?;
    kv.put(&key, value)
}

impl LaneWaitHandler for EnvironmentWaits {
    fn on_wait(&self, lane: &LaneId, reason: &WaitReason, cx: &mut App) -> Task<LaneWaitAction> {
        let settings = UnattendedRunsSettings::get_global(cx);
        let WaitReason::Environment(text) = reason else {
            return Task::ready(LaneWaitAction::Keep);
        };
        if !settings.enabled {
            return Task::ready(LaneWaitAction::Keep);
        }
        let recheck = settings.recheck;
        self.record(lane, text, recheck, cx);
        Task::ready(LaneWaitAction::RecheckAfter(recheck))
    }
}
