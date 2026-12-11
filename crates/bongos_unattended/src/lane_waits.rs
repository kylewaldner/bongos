//! Lane waits: while unattended runs are on, a lane waiting on its environment (a drive not
//! mounted, a disk below its floor) is checked again every `wait.recheck_seconds` and goes on by
//! itself once the environment is fixed; it is never handed to a person. Every other wait keeps
//! the lanes' own handling.
//!
//! Each environment wait keeps a row `unattended/lane-wait/<lane id>` (`reason`, `since`, `tries`)
//! in the project's state store. The row goes once the lane no longer waits on its environment,
//! so a later wait starts afresh.
//!
//! At each check (`tries` counts them) the environment handler reads the lane's places: a disk
//! below its floor runs the lane's `cleanup` hook before the lanes check again, up to
//! `wait.cleanup_tries` times, and the row then says what a person must do (`ask`); a lane with no
//! `cleanup` hook, or a drive not mounted, says so at once. The lane is still rechecked, so it
//! goes on by itself once the environment is fixed. A lane probe (`wait: probe now`) writes what
//! it found and when the lane is checked next (`reading`, `next_check`).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use bongos_lanes::{
    LANES_NAMESPACE, LaneWaitAction, LaneWaitHandler, LaneWaitHandlers, WindowLanes, read_state,
    read_state_in,
};
use bongos_lanes_model::{LaneId, LaneState, LanesState, WaitReason};
use bongos_project_repo::{StateEvent, StateWriter};
use futures::StreamExt as _;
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
    /// How many times the wait was checked; for a disk below its floor, how many cleanups ran.
    pub tries: u32,
    /// What the last check or probe read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reading: Option<String>,
    /// Set when a run in the same state would be asked: the lane needs a person, though it is
    /// still rechecked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<String>,
    /// When the lane is checked next, after a probe that did not pass (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_check: Option<String>,
}

/// The key of `lane`'s row in [`UNATTENDED_NAMESPACE`].
pub fn lane_wait_key(lane: &LaneId) -> String {
    format!("{LANE_WAIT_PREFIX}{lane}")
}

/// Where the rows go: the writer of the project whose lanes wait, the time now as the lanes
/// write it, and the project.
pub(crate) struct RowPlace {
    pub writer: Arc<StateWriter>,
    pub now: String,
    pub project: String,
}

pub(crate) type RowTarget = Box<dyn Fn(&App) -> Option<RowPlace>>;

/// The lanes this window runs, when it runs them.
fn window_lanes(cx: &App) -> Option<RowPlace> {
    let lanes = cx.try_global::<WindowLanes>()?.0.clone()?;
    Some(RowPlace {
        writer: lanes.parts.writer.clone(),
        now: lanes.parts.host.now(),
        project: lanes.parts.host.project_id(),
    })
}

/// Registers the handler of environment waits with the lanes, following the state of the lanes
/// this window runs from when they start.
pub(crate) fn register(cx: &mut App) {
    let handler = Rc::new(EnvironmentWaits::new(Box::new(window_lanes)));
    let following = handler.clone();
    cx.observe_global::<WindowLanes>(move |cx| following.follow_target(cx))
        .detach();
    LaneWaitHandlers::register(handler, cx);
}

/// The lanes' state this handler follows to drop the rows of waits that ended.
struct Following {
    writer: Weak<StateWriter>,
    _task: Task<()>,
}

/// The lane wait handler of unattended runs.
pub(crate) struct EnvironmentWaits {
    target: RowTarget,
    /// The reason of each lane's last written row and when it was written. The lanes ask again
    /// at every pass and a row write is itself a pass trigger, so a row is written again only
    /// for a new reason or once a recheck's time passed.
    written: Rc<RefCell<BTreeMap<LaneId, (String, Instant)>>>,
    following: RefCell<Option<Following>>,
}

impl EnvironmentWaits {
    pub(crate) fn new(target: RowTarget) -> Self {
        Self {
            target,
            written: Rc::default(),
            following: RefCell::default(),
        }
    }

    fn follow_target(&self, cx: &App) {
        if let Some(place) = (self.target)(cx) {
            self.follow(&place.writer, cx);
        }
    }

    /// Follows the lanes' state in `writer`, unless already: at every change of the lanes, the
    /// rows of lanes no longer waiting on their environment are removed. Removing a row writes
    /// no lane, so it starts no further sweep.
    fn follow(&self, writer: &Arc<StateWriter>, cx: &App) {
        let mut following = self.following.borrow_mut();
        if following
            .as_ref()
            .is_some_and(|following| std::ptr::eq(following.writer.as_ptr(), Arc::as_ptr(writer)))
        {
            return;
        }
        let mut events = writer.subscribe();
        let weak = Arc::downgrade(writer);
        let written = self.written.clone();
        sweep(writer, &written);
        let task = cx.spawn({
            let weak = weak.clone();
            async move |_| {
                while let Some(event) = events.next().await {
                    let StateEvent::Changed { namespaces, .. } = event;
                    if !namespaces
                        .iter()
                        .any(|namespace| namespace == LANES_NAMESPACE)
                    {
                        continue;
                    }
                    let Some(writer) = weak.upgrade() else {
                        return;
                    };
                    sweep(&writer, &written);
                }
            }
        });
        *following = Some(Following {
            writer: weak,
            _task: task,
        });
    }

    /// Writes the row of `lane` waiting with `reason`: a new one at a new reason, else one more
    /// try of the one there. The place and the row written, when one was.
    fn record(
        &self,
        lane: &LaneId,
        reason: &str,
        recheck: Duration,
        cx: &App,
    ) -> Option<(RowPlace, LaneWaitRow)> {
        let now = cx.background_executor().now();
        let recent = self
            .written
            .borrow()
            .get(lane)
            .is_some_and(|(written, at)| {
                written == reason && now.saturating_duration_since(*at) < recheck
            });
        if recent {
            return None;
        }
        let place = (self.target)(cx)?;
        self.follow(&place.writer, cx);
        match place
            .writer
            .transact(|tx| bump_row(tx, lane, reason, place.now.clone()))
        {
            Ok(row) => {
                self.written
                    .borrow_mut()
                    .insert(lane.clone(), (reason.to_string(), now));
                Some((place, row))
            }
            Err(error) => {
                log::error!("unattended: recording the wait of {lane}: {error:#}");
                None
            }
        }
    }
}

/// The lanes waiting on their environment.
fn environment_waits(state: &LanesState) -> BTreeSet<LaneId> {
    state
        .lanes
        .values()
        .filter(|record| {
            record.state == LaneState::Waiting
                && matches!(record.reason, Some(WaitReason::Environment(_)))
        })
        .map(|record| record.id())
        .collect()
}

/// The wait row keys in the store of lanes not in `waiting`.
fn ended_rows(kv: &[(String, toml::Value)], waiting: &BTreeSet<LaneId>) -> Vec<String> {
    let live: BTreeSet<String> = waiting.iter().map(lane_wait_key).collect();
    kv.iter()
        .map(|(key, _)| key)
        .filter(|key| !live.contains(*key))
        .cloned()
        .collect()
}

/// Removes the rows, and forgets the writes, of the lanes no longer waiting on their environment.
fn sweep(writer: &StateWriter, written: &RefCell<BTreeMap<LaneId, (String, Instant)>>) {
    let read = writer.read(|read| {
        let waiting = environment_waits(&read_state(read)?);
        let rows = read.kv(UNATTENDED_NAMESPACE).scan(LANE_WAIT_PREFIX)?;
        Ok((ended_rows(&rows, &waiting), waiting))
    });
    let (ended, waiting) = match read {
        Ok(read) => read,
        Err(error) => {
            log::error!("unattended: reading the lane waits: {error:#}");
            return;
        }
    };
    written
        .borrow_mut()
        .retain(|lane, _| waiting.contains(lane));
    if ended.is_empty() {
        return;
    }
    let removed = writer.transact(|tx| {
        let waiting = environment_waits(&read_state_in(tx)?);
        let mut kv = tx.kv(UNATTENDED_NAMESPACE);
        for key in ended_rows(&kv.scan(LANE_WAIT_PREFIX)?, &waiting) {
            kv.delete(&key)?;
        }
        Ok(())
    });
    if let Err(error) = removed {
        log::error!("unattended: removing the rows of ended lane waits: {error:#}");
    }
}

fn bump_row(
    tx: &mut bongos_project_repo::StateTx,
    lane: &LaneId,
    reason: &str,
    since: String,
) -> Result<LaneWaitRow> {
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
            next_check: None,
            ..row
        },
        _ => LaneWaitRow {
            reason: reason.to_string(),
            since,
            tries: 1,
            reading: None,
            ask: None,
            next_check: None,
        },
    };
    let value = toml::Value::try_from(&row).context("serializing a lane wait row")?;
    kv.put(&key, value)?;
    Ok(row)
}

/// Changes `lane`'s row with `change`, when there is one.
fn update_row(writer: &StateWriter, lane: &LaneId, change: impl FnOnce(&mut LaneWaitRow)) {
    let key = lane_wait_key(lane);
    let updated = writer.transact(|tx| {
        let mut kv = tx.kv(UNATTENDED_NAMESPACE);
        let Some(value) = kv.get(&key)? else {
            return Ok(());
        };
        let mut row: LaneWaitRow = value
            .try_into()
            .with_context(|| format!("reading the wait row of {lane}"))?;
        change(&mut row);
        let value = toml::Value::try_from(&row).context("serializing a lane wait row")?;
        kv.put(&key, value)
    });
    if let Err(error) = updated {
        log::error!("unattended: updating the wait row of {lane}: {error:#}");
    }
}

/// Notes on `lane`'s row what a probe that did not pass found, and when it is checked next.
pub(crate) fn note_probe(writer: &StateWriter, lane: &LaneId, found: &str, next_check: &str) {
    update_row(writer, lane, |row| {
        row.reading = Some(found.to_string());
        row.next_check = Some(next_check.to_string());
    });
}

/// Takes back the last try of `lane`'s row: its cleanup was stopped by a handover.
pub(crate) fn uncount_try(writer: &StateWriter, lane: &LaneId) {
    update_row(writer, lane, |row| row.tries = row.tries.saturating_sub(1));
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
        let after = LaneWaitAction::RecheckAfter(recheck);
        let (Some((place, row)), Some(handler)) = (
            self.record(lane, text, recheck, cx),
            crate::env::handler(cx),
        ) else {
            return Task::ready(after);
        };
        // The cleanup, if any, runs before the lanes check again.
        let checking = handler.lane_wait_checked(&place.project, lane, row.tries, cx);
        let lane = lane.clone();
        cx.spawn(async move |_| {
            let checked = checking.await;
            update_row(&place.writer, &lane, |row| {
                row.reading = checked.reading;
                row.ask = checked.ask;
            });
            after
        })
    }
}
