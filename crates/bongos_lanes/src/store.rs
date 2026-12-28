//! The run state of lanes in a project's state store, all in the `kv` namespace
//! [`LANES_NAMESPACE`]: one owner record per owned top-level task under `owner/<task id>`, one
//! lane record per lane under `lane/<lane id>` (`lane/build-2`), and the ask of a lane waiting on
//! a person under `ask/<lane id>` ([`crate::lane_waits`]), and one work-ahead record per leaf
//! worked ahead of its parent under `workahead/<leaf id>`. Later records of the namespace (the
//! dispatcher's, interruptions, notifications) use other key prefixes.
//!
//! A work-ahead record is written in the lane transaction that reserves its job, cleared of its
//! lane and run when that job ends or its start is refused, and never deleted here.

use std::collections::BTreeMap;

use anyhow::{Context as _, Result, bail};
use bongos_lanes_model::{LaneId, LaneRecord, LanesState, OwnerRecord, TaskId, WorkAheadRecord};
use bongos_project_repo::{StateRead, StateTx};

/// The `kv` namespace of the run state of lanes.
pub const LANES_NAMESPACE: &str = "lanes";
/// The key prefix of the owner records, followed by the task id.
pub const OWNER_PREFIX: &str = "owner/";
/// The key prefix of the lane records, followed by the lane id.
pub const LANE_PREFIX: &str = "lane/";
/// The key prefix of the work-ahead records, followed by the worked-ahead leaf's task id.
pub const WORK_AHEAD_PREFIX: &str = "workahead/";

/// Reads the owner record of `task` from `value`.
pub(crate) fn owner_from(task: &str, value: toml::Value) -> Result<OwnerRecord> {
    if task.is_empty() {
        bail!("an owner record names no task");
    }
    value
        .try_into()
        .with_context(|| format!("reading the lane owner of task {task}"))
}

/// Reads the record of lane `id` from `value`; `id` must be the record's own id.
pub(crate) fn lane_from(id: &str, value: toml::Value) -> Result<LaneRecord> {
    let record: LaneRecord = value
        .try_into()
        .with_context(|| format!("reading lane {id}"))?;
    let Some(parsed) = LaneId::parse(id) else {
        bail!("{id} is not a lane id");
    };
    if record.id() != parsed {
        bail!("lane {id} holds the record of lane {}", record.id());
    }
    Ok(record)
}

/// The owner records, by task id, and the lane records, by lane id, as stored.
pub(crate) fn rows(
    read: &StateRead,
) -> Result<(Vec<(String, toml::Value)>, Vec<(String, toml::Value)>)> {
    let strip = |prefix: &str| -> Result<Vec<(String, toml::Value)>> {
        Ok(read
            .kv(LANES_NAMESPACE)
            .scan(prefix)?
            .into_iter()
            .map(|(key, value)| (key[prefix.len()..].to_string(), value))
            .collect())
    };
    Ok((strip(OWNER_PREFIX)?, strip(LANE_PREFIX)?))
}

/// The lanes state of the project.
pub fn read_state(read: &StateRead) -> Result<LanesState> {
    let (owners, lanes) = rows(read)?;
    state_from(owners, lanes)
}

/// The lanes state of the project as the transaction `tx` sees it.
pub fn read_state_in(tx: &mut StateTx) -> Result<LanesState> {
    let kv = tx.kv(LANES_NAMESPACE);
    let strip = |prefix: &str| -> Result<Vec<(String, toml::Value)>> {
        Ok(kv
            .scan(prefix)?
            .into_iter()
            .map(|(key, value)| (key[prefix.len()..].to_string(), value))
            .collect())
    };
    let owners = strip(OWNER_PREFIX)?;
    let lanes = strip(LANE_PREFIX)?;
    state_from(owners, lanes)
}

fn state_from(
    owners: Vec<(String, toml::Value)>,
    lanes: Vec<(String, toml::Value)>,
) -> Result<LanesState> {
    let mut state = LanesState::default();
    for (task, value) in owners {
        let owner = owner_from(&task, value)?;
        state.owners.insert(TaskId::new(task), owner);
    }
    for (id, value) in lanes {
        let lane = lane_from(&id, value)?;
        state.lanes.insert(lane.id(), lane);
    }
    Ok(state)
}

/// Writes the owner record of `task`.
pub fn put_owner(tx: &mut StateTx, task: &TaskId, owner: &OwnerRecord) -> Result<()> {
    let value = toml::Value::try_from(owner).context("serializing a lane owner")?;
    tx.kv(LANES_NAMESPACE)
        .put(&format!("{OWNER_PREFIX}{}", task.0), value)
}

/// Removes the owner record of `task`.
pub fn delete_owner(tx: &mut StateTx, task: &TaskId) -> Result<()> {
    tx.kv(LANES_NAMESPACE)
        .delete(&format!("{OWNER_PREFIX}{}", task.0))
}

/// Writes the record of its lane.
pub fn put_lane(tx: &mut StateTx, lane: &LaneRecord) -> Result<()> {
    let value = toml::Value::try_from(lane).context("serializing a lane")?;
    tx.kv(LANES_NAMESPACE)
        .put(&format!("{LANE_PREFIX}{}", lane.id()), value)
}

/// Records `commit` as the definition commit of the job of `lane` (its
/// `LaneRecord.job.definition_commit`), in the transaction `tx`. Refused, writing nothing, when
/// the lane has no record or no job, or when its job is another run than `run`.
pub fn set_job_commit(tx: &mut StateTx, lane: &LaneId, run: &str, commit: &str) -> Result<()> {
    let key = format!("{LANE_PREFIX}{lane}");
    let Some(value) = tx.kv(LANES_NAMESPACE).get(&key)? else {
        bail!("lane {lane} has no record");
    };
    let mut record = lane_from(&lane.to_string(), value)?;
    let Some(job) = record.job.as_mut() else {
        bail!("lane {lane} runs no job, so run {run} is not its job");
    };
    if job.run_id != run {
        bail!(
            "lane {lane} runs the job of run {}, not of run {run}",
            job.run_id
        );
    }
    job.definition_commit = Some(commit.to_string());
    put_lane(tx, &record)
}

/// Removes the record of lane `id`.
pub fn delete_lane(tx: &mut StateTx, id: &LaneId) -> Result<()> {
    tx.kv(LANES_NAMESPACE).delete(&format!("{LANE_PREFIX}{id}"))
}

/// Reads the work-ahead record of the leaf `child` from `value`; `child` must be the record's
/// own leaf.
pub(crate) fn work_ahead_from(child: &str, value: toml::Value) -> Result<WorkAheadRecord> {
    let record: WorkAheadRecord = value
        .try_into()
        .with_context(|| format!("reading the work-ahead record of {child}"))?;
    if record.child.0 != child {
        bail!(
            "the work-ahead record of {child} is the record of {}",
            record.child
        );
    }
    Ok(record)
}

/// The work-ahead records, by leaf id, as stored.
pub(crate) fn work_ahead_rows(read: &StateRead) -> Result<Vec<(String, toml::Value)>> {
    Ok(read
        .kv(LANES_NAMESPACE)
        .scan(WORK_AHEAD_PREFIX)?
        .into_iter()
        .map(|(key, value)| (key[WORK_AHEAD_PREFIX.len()..].to_string(), value))
        .collect())
}

fn work_ahead_map(rows: Vec<(String, toml::Value)>) -> Result<BTreeMap<TaskId, WorkAheadRecord>> {
    rows.into_iter()
        .map(|(child, value)| {
            let record = work_ahead_from(&child, value)?;
            Ok((record.child.clone(), record))
        })
        .collect()
}

/// Every work-ahead record of the project, by leaf.
pub fn read_work_ahead(read: &StateRead) -> Result<BTreeMap<TaskId, WorkAheadRecord>> {
    work_ahead_map(work_ahead_rows(read)?)
}

/// Every work-ahead record of the project as the transaction `tx` sees it, by leaf.
pub fn read_work_ahead_in(tx: &mut StateTx) -> Result<BTreeMap<TaskId, WorkAheadRecord>> {
    let rows = tx
        .kv(LANES_NAMESPACE)
        .scan(WORK_AHEAD_PREFIX)?
        .into_iter()
        .map(|(key, value)| (key[WORK_AHEAD_PREFIX.len()..].to_string(), value))
        .collect();
    work_ahead_map(rows)
}

/// Writes the work-ahead record of its leaf.
pub fn put_work_ahead(tx: &mut StateTx, record: &WorkAheadRecord) -> Result<()> {
    let value = toml::Value::try_from(record).context("serializing a work-ahead record")?;
    tx.kv(LANES_NAMESPACE)
        .put(&format!("{WORK_AHEAD_PREFIX}{}", record.child.0), value)
}

/// Removes the work-ahead record of the leaf `child`: it is no longer worked
/// ahead.
pub fn delete_work_ahead(tx: &mut StateTx, child: &TaskId) -> Result<()> {
    tx.kv(LANES_NAMESPACE)
        .delete(&format!("{WORK_AHEAD_PREFIX}{}", child.0))
}

/// Clears `lane` and `run_id` of every work-ahead record whose job is over, in the transaction
/// `tx`: its lane no longer holds that run (the job ended, was cleared or never started), or
/// `dead` says the run is over. The records stay; another engine's are left alone. The leaves
/// whose record was cleared.
pub(crate) fn release_ended_work_ahead(
    tx: &mut StateTx,
    dead: &dyn Fn(&str) -> bool,
) -> Result<Vec<TaskId>> {
    let records = read_work_ahead_in(tx)?;
    if records.values().all(|record| record.lane.is_none()) {
        return Ok(Vec::new());
    }
    let state = read_state_in(tx)?;
    let mut released = Vec::new();
    for (child, mut record) in records {
        let Some(lane) = &record.lane else {
            continue;
        };
        let holds = state
            .lanes
            .get(lane)
            .and_then(|lane| lane.job.as_ref())
            .is_some_and(|job| Some(job.run_id.as_str()) == record.run_id.as_deref());
        let over = !holds || record.run_id.as_deref().is_some_and(dead);
        if !over {
            continue;
        }
        record.lane = None;
        record.run_id = None;
        put_work_ahead(tx, &record)?;
        released.push(child);
    }
    Ok(released)
}

/// Whether the job of `run` on `lane` works a leaf ahead of its parent, as the transaction `tx`
/// sees the records.
pub(crate) fn works_ahead(tx: &mut StateTx, lane: &LaneId, run: &str) -> Result<bool> {
    Ok(read_work_ahead_in(tx)?
        .values()
        .any(|record| record.lane.as_ref() == Some(lane) && record.run_id.as_deref() == Some(run)))
}

/// Removes every owner and lane record, with the lanes' asks, leaving the other records of the
/// namespace.
pub(crate) fn clear_owners_and_lanes(tx: &mut StateTx) -> Result<()> {
    let mut kv = tx.kv(LANES_NAMESPACE);
    let mut keys = Vec::new();
    for prefix in [OWNER_PREFIX, LANE_PREFIX, crate::lane_waits::ASK_PREFIX] {
        keys.extend(kv.scan(prefix)?.into_iter().map(|(key, _)| key));
    }
    for key in keys {
        kv.delete(&key)?;
    }
    Ok(())
}

/// Replaces the owner and lane records of the project with those of `state`.
pub fn write_state(tx: &mut StateTx, state: &LanesState) -> Result<()> {
    clear_owners_and_lanes(tx)?;
    for (task, owner) in &state.owners {
        put_owner(tx, task, owner)?;
    }
    for lane in state.lanes.values() {
        put_lane(tx, lane)?;
    }
    Ok(())
}
