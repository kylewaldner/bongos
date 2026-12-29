//! The counters of work ahead, one record per dispatcher run under `pipeline/counters/<run id>` in
//! the `lanes` namespace. A judgement of a child ("may be worked ahead", or the reason it may
//! not) is counted only when it differs from the one last recorded for that child, so a pass that
//! finds everything as it was writes nothing.
//!
//! `pipeline/counters-current` names the record of the newest dispatcher run, for the writers
//! that do not know the run (the watcher's parent changes, a person's park).

use std::collections::BTreeMap;

use anyhow::{Context as _, Result};
use bongos_lanes_model::{Counters, LaneId, TaskId, WorkAheadLine, WorkAheadReason};
use bongos_project_repo::{StateRead, StateTx};
use serde::{Deserialize, Serialize};

use crate::store::LANES_NAMESPACE;

/// The key prefix of the counter records, followed by the dispatcher run id.
pub const COUNTERS_PREFIX: &str = "pipeline/counters/";
/// The key holding the run id of the newest counter record.
pub const CURRENT_KEY: &str = "pipeline/counters-current";

/// The judgement text of a child that may be worked ahead.
const POSSIBLE: &str = "possible";

/// The counters of one dispatcher run, with the judgement last recorded for each child.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CounterRecord {
    pub counters: Counters,
    /// By child task id and lane (`<task>@<lane>`): `possible`, or the key of the reason it may not be.
    pub last: BTreeMap<String, String>,
}

fn key(run: &str) -> String {
    format!("{COUNTERS_PREFIX}{run}")
}

fn read_in(tx: &mut StateTx, run: &str) -> Result<CounterRecord> {
    match tx.kv(LANES_NAMESPACE).get(&key(run))? {
        Some(value) => value
            .try_into()
            .with_context(|| format!("reading the pipeline counters of run {run}")),
        None => Ok(CounterRecord::default()),
    }
}

fn write(tx: &mut StateTx, run: &str, record: &CounterRecord) -> Result<()> {
    let value = toml::Value::try_from(record).context("serializing the pipeline counters")?;
    let mut kv = tx.kv(LANES_NAMESPACE);
    kv.put(&key(run), value)?;
    kv.put(CURRENT_KEY, toml::Value::String(run.to_string()))
}

/// The counters of dispatcher run `run`; `None` when it recorded none.
pub fn read_counters(read: &StateRead, run: &str) -> Result<Option<Counters>> {
    match read.kv(LANES_NAMESPACE).get(&key(run))? {
        Some(value) => Ok(Some(
            value
                .try_into::<CounterRecord>()
                .with_context(|| format!("reading the pipeline counters of run {run}"))?
                .counters,
        )),
        None => Ok(None),
    }
}

/// The key of `last` for a child as one lane judges it: the judgement depends on the lane (the
/// first eligible leaf is taken and the later ones find no lane, areas are the lane's), so each
/// lane keeps its own.
fn last_key(child: &TaskId, lane: &LaneId) -> String {
    format!("{}@{lane}", child.0)
}

/// Records the judgements `lane` made of `lines` for dispatcher run `run`, counting each child
/// whose judgement differs from the one last recorded for that child and lane. `no_free_lane`
/// says every other lane is busy, so a child that is eligible but finds no lane free counts as
/// refused for want of one; otherwise it is left as it was. A child judged possible counts only
/// when it is `taking`, the leaf the lane is actually assigned ahead of its parent. Writes only
/// when something changed. Returns the counters when it wrote.
pub fn record_judgements(
    tx: &mut StateTx,
    run: &str,
    lane: &LaneId,
    lines: &[WorkAheadLine],
    no_free_lane: bool,
    taking: Option<&TaskId>,
) -> Result<Option<Counters>> {
    let mut record = read_in(tx, run)?;
    let mut changed = false;
    for line in lines {
        let refused = line.reason();
        if refused == Some(WorkAheadReason::NoFreeLane) && !no_free_lane {
            continue;
        }
        if refused.is_none() && taking != Some(&line.leaf) {
            continue;
        }
        let text = refused.map_or(POSSIBLE, |reason| reason.key());
        let last = last_key(&line.leaf, lane);
        if record.last.get(&last).map(String::as_str) == Some(text) {
            continue;
        }
        record.last.insert(last, text.to_string());
        record.counters.note_judgement(refused);
        changed = true;
    }
    if !changed {
        return Ok(None);
    }
    write(tx, run, &record)?;
    Ok(Some(record.counters))
}

/// Counts a leaf `lane` took for work ahead, and records it as judged possible.
pub fn record_taken(
    tx: &mut StateTx,
    run: &str,
    lane: &LaneId,
    child: &TaskId,
) -> Result<Counters> {
    let mut record = read_in(tx, run)?;
    record.counters.taken += 1;
    record
        .last
        .insert(last_key(child, lane), POSSIBLE.to_string());
    write(tx, run, &record)?;
    Ok(record.counters)
}

/// Applies `bump` to the counters of the newest dispatcher run; nothing when none recorded yet.
pub fn bump_current(tx: &mut StateTx, bump: impl FnOnce(&mut Counters)) -> Result<()> {
    let Some(toml::Value::String(run)) = tx.kv(LANES_NAMESPACE).get(CURRENT_KEY)? else {
        return Ok(());
    };
    let mut record = read_in(tx, &run)?;
    bump(&mut record.counters);
    write(tx, &run, &record)
}

/// The counters as `lanes: dry run` prints them.
pub fn counters_text(counters: &Counters) -> String {
    let mut text = format!(
        "work ahead counters: possible {}, taken {}, parent changed {}, parked {}, merged {}",
        counters.possible,
        counters.taken,
        counters.parent_changed,
        counters.parked,
        counters.merged
    );
    if !counters.not_possible.is_empty() {
        let reasons: Vec<String> = counters
            .not_possible
            .iter()
            .map(|(reason, count)| format!("{reason} {count}"))
            .collect();
        text.push_str(&format!(", not possible: {}", reasons.join(", ")));
    }
    text
}
