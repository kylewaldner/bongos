//! The waiting list and the ledger's environment waits (feature 53, D13 and D14).
//!
//! - The waiting rows `waiting/<owner>/<key>` of the `kv` namespace `unattended`, rebuilt by the
//!   writer from run state and the project's other rows ([`refresh_waiting`]): a run's attention,
//!   its environment waits and prerequisite waits, a trigger's, a lane's and the dispatcher's
//!   environment waits, the changes of runs that wait for a person, and the count of decisions
//!   nobody reviewed. An item is one row and has one notice: the run waits keep the notices they
//!   already send (`wait_keeping`), and the items this adds (a run's attention, a change) send
//!   theirs through the same once-only notice rows.
//! - A wait on the environment that no run owns (a trigger that did not fire, a lane that waits,
//!   lanes that did not start) is also one wait row of the ledger, `wait/trigger:<name>/<n>`,
//!   `wait/lane:<lane id>/<n>` and `wait/dispatcher/<n>`, kept after it ended with the time it
//!   ended ([`sync_environment_waits`]). The unattended rows stay as they are.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use anyhow::Result;
use bongos_project_repo::{
    ChangeFilter, ChangeState, LandingEvent, StateRead, StateReader, StateWriter,
};
use bongos_unattended_model::decisions::{Decision, DecisionStatus, newest_first};
use bongos_unattended_model::ledger::{LEDGER_NAMESPACE, Row, WAIT_PREFIX, WaitKind, WaitRow};
use bongos_unattended_model::prereq::PrereqWaitInfo;
use bongos_unattended_model::secrets::{self, SecretPatterns};
use bongos_unattended_model::usage::rfc3339;
use bongos_unattended_model::waiting::{
    GROUP_YOU, WAITING_PREFIX, WaitingKind, WaitingRow, run_rows,
};
use bongos_wait_graph_model::{GraphSnapshot, ItemRef};
use chrono::{DateTime, Utc};
use gpui::App;

use crate::UnattendedRuns;
use crate::decisions::read_all;
use crate::engine_waits::repo_of;
use crate::lane_waits::{LANE_WAIT_PREFIX, LaneWaitRow, UNATTENDED_NAMESPACE};
use crate::trigger_waits::{
    DISPATCHER_WAIT_KEY, DispatcherWaitRow, TRIGGER_WAIT_PREFIX, TriggerWaitRow,
};
use crate::wait_keeping::{NOTIFIED_PREFIX, notice_once};

/// The owner part of the rows of a trigger's wait.
const TRIGGER_OWNER: &str = "trigger:";
/// The owner part of the rows of a lane's wait.
const LANE_OWNER: &str = "lane:";
/// The owner of the dispatcher's wait rows.
const DISPATCHER_OWNER: &str = "dispatcher";
/// The key of an environment item's single waiting row.
const ITEM_KEY: &str = "wait";

fn short(text: &str, patterns: &SecretPatterns) -> String {
    secrets::redact_short(text, patterns)
}

/// Which decisions [`UnattendedRuns::decisions`] lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionFilter {
    All,
    /// Nobody looked at them yet.
    Pending,
    /// A person may still accept or overturn them.
    Open,
}

impl DecisionFilter {
    pub fn matches(self, decision: &Decision) -> bool {
        match self {
            Self::All => true,
            Self::Pending => decision.status == DecisionStatus::Pending,
            Self::Open => decision.status.is_open(),
        }
    }
}

/// `decisions` with the pending ones first, then the reviewed ones, newest first in each.
pub fn pending_first(mut decisions: Vec<Decision>) -> Vec<Decision> {
    newest_first(&mut decisions);
    let (mut pending, reviewed): (Vec<_>, Vec<_>) = decisions
        .into_iter()
        .partition(|decision| decision.status == DecisionStatus::Pending);
    pending.extend(reviewed);
    pending
}

/// The waiting rows of a state read, in key order.
pub fn waiting_in(read: &StateRead) -> Result<Vec<WaitingRow>> {
    read.kv(UNATTENDED_NAMESPACE)
        .scan(WAITING_PREFIX)?
        .into_iter()
        .map(|(key, value)| {
            value
                .try_into()
                .map_err(|error| anyhow::anyhow!("reading the waiting row {key}: {error}"))
        })
        .collect()
}

/// The waiting rows of a project's state read with no writer.
pub fn open_waiting(reader: &StateReader) -> Result<Vec<WaitingRow>> {
    reader.read(waiting_in)
}

/// Makes the waiting rows exactly `rows`: rows no longer built are deleted and a row is written
/// only when it changed. Whether anything was written.
pub fn replace_waiting(writer: &StateWriter, rows: &[WaitingRow]) -> Result<bool> {
    let mut want: BTreeMap<String, toml::Value> = BTreeMap::new();
    for row in rows {
        want.insert(row.key(), row.to_value()?);
    }
    let have: BTreeMap<String, toml::Value> = writer.read(|read| {
        Ok(read
            .kv(UNATTENDED_NAMESPACE)
            .scan(WAITING_PREFIX)?
            .into_iter()
            .collect())
    })?;
    if have == want {
        return Ok(false);
    }
    writer.transact(|tx| {
        let mut kv = tx.kv(UNATTENDED_NAMESPACE);
        for key in have.keys().filter(|key| !want.contains_key(*key)) {
            kv.delete(key)?;
        }
        for (key, value) in &want {
            if have.get(key) != Some(value) {
                kv.put(key, value.clone())?;
            }
        }
        Ok(true)
    })
}

/// The environment waits no run owns, from the `unattended` rows the trigger and lane waits keep:
/// the ledger's wait row and the waiting row of each.
struct Item {
    wait: WaitRow,
    row: WaitingRow,
}

fn environment_items(read: &StateRead, patterns: &SecretPatterns) -> Result<Vec<Item>> {
    let kv = read.kv(UNATTENDED_NAMESPACE);
    let mut items = Vec::new();
    for (key, value) in kv.scan(TRIGGER_WAIT_PREFIX)? {
        let Some(name) = key.strip_prefix(TRIGGER_WAIT_PREFIX) else {
            continue;
        };
        let row: TriggerWaitRow = value.try_into()?;
        let owner = format!("{TRIGGER_OWNER}{name}");
        items.push(Item {
            wait: WaitRow {
                run: owner.clone(),
                n: 0,
                kind: WaitKind::Environment,
                key: None,
                reason: "trigger refused".to_string(),
                class: "definition".to_string(),
                action: if row.ask.is_some() { "ask" } else { "wait" }.to_string(),
                waits_for: short(&row.text, patterns),
                since: row.since.clone(),
                until: None,
                next_check: None,
                probes: 0,
                cleanup_tries: 0,
            },
            row: WaitingRow::environment(
                &owner,
                ITEM_KEY,
                WaitingKind::Trigger,
                short(row.ask.as_deref().unwrap_or(&row.text), patterns),
                &row.since,
                None,
                row.ask.is_some(),
            ),
        });
    }
    for (key, value) in kv.scan(LANE_WAIT_PREFIX)? {
        let Some(lane) = key.strip_prefix(LANE_WAIT_PREFIX) else {
            continue;
        };
        let row: LaneWaitRow = value.try_into()?;
        let owner = format!("{LANE_OWNER}{lane}");
        let text = match &row.ask {
            Some(ask) => format!("lane {lane}: {ask}"),
            None => format!("lane {lane}: {}", row.reason),
        };
        items.push(Item {
            wait: WaitRow {
                run: owner.clone(),
                n: 0,
                kind: WaitKind::Environment,
                key: None,
                reason: "lane environment".to_string(),
                class: "environment".to_string(),
                action: if row.ask.is_some() { "ask" } else { "wait" }.to_string(),
                waits_for: short(&row.reason, patterns),
                since: row.since.clone(),
                until: None,
                next_check: row.next_check.clone(),
                probes: 0,
                cleanup_tries: row.tries,
            },
            row: WaitingRow::environment(
                &owner,
                ITEM_KEY,
                WaitingKind::Lane,
                short(&text, patterns),
                &row.since,
                row.next_check.clone(),
                row.ask.is_some(),
            ),
        });
    }
    if let Some(value) = kv.get(DISPATCHER_WAIT_KEY)? {
        let row: DispatcherWaitRow = value.try_into()?;
        items.push(Item {
            wait: WaitRow {
                run: DISPATCHER_OWNER.to_string(),
                n: 0,
                kind: WaitKind::Environment,
                key: None,
                reason: "lanes not started".to_string(),
                class: "definition".to_string(),
                action: "wait".to_string(),
                waits_for: short(&row.text, patterns),
                since: row.since.clone(),
                until: None,
                next_check: None,
                probes: 0,
                cleanup_tries: 0,
            },
            row: WaitingRow::environment(
                DISPATCHER_OWNER,
                ITEM_KEY,
                WaitingKind::Dispatcher,
                short(&row.text, patterns),
                &row.since,
                None,
                false,
            ),
        });
    }
    Ok(items)
}

/// Whether a ledger wait row belongs to an environment wait no run owns.
fn is_item_run(run: &str) -> bool {
    run.starts_with(TRIGGER_OWNER) || run.starts_with(LANE_OWNER) || run == DISPATCHER_OWNER
}

/// Keeps the ledger's wait rows of the environment waits no run owns: a wait is one row from the
/// time its row appears in the `unattended` rows until it goes, whatever is rechecked meanwhile
/// (the row's text, next check and tries are updated in place); a later wait of the same target
/// is another row. Rows are written only when they changed. Whether anything was written.
pub fn sync_environment_waits(
    writer: &StateWriter,
    now: DateTime<Utc>,
    patterns: &SecretPatterns,
) -> Result<bool> {
    let (items, kept) = writer.read(|read| {
        let items = environment_items(read, patterns)?;
        let kept: Vec<WaitRow> = read
            .kv(LEDGER_NAMESPACE)
            .scan(WAIT_PREFIX)?
            .into_iter()
            .filter_map(|(key, value)| Row::from_value(&key, value).transpose())
            .filter_map(|row| match row {
                Ok(Row::Wait(wait)) if is_item_run(&wait.run) => Some(Ok(wait)),
                Ok(_) => None,
                Err(error) => Some(Err(error)),
            })
            .collect::<Result<_>>()?;
        Ok((items, kept))
    })?;
    let ended = rfc3339(now);
    let mut want: BTreeMap<String, WaitRow> = BTreeMap::new();
    let mut matched: BTreeSet<String> = BTreeSet::new();
    let mut next: BTreeMap<String, u32> = BTreeMap::new();
    for wait in &kept {
        let top = next.entry(wait.run.clone()).or_default();
        *top = (*top).max(wait.n);
    }
    for item in items {
        let mut wait = item.wait;
        let same = kept
            .iter()
            .find(|row| row.run == wait.run && row.since == wait.since);
        wait.n = match same {
            Some(row) => row.n,
            None => {
                let top = next.entry(wait.run.clone()).or_default();
                *top += 1;
                *top
            }
        };
        matched.insert(Row::Wait(wait.clone()).key());
        want.insert(Row::Wait(wait.clone()).key(), wait);
    }
    // A wait whose row went has ended now; it keeps the time it was first seen to end.
    for row in &kept {
        let key = Row::Wait(row.clone()).key();
        if !matched.contains(&key) {
            let mut row = row.clone();
            if row.until.is_none() {
                row.until = Some(ended.clone());
            }
            want.insert(key, row);
        }
    }
    let mut changed = false;
    let mut puts: Vec<(String, toml::Value)> = Vec::new();
    for (key, wait) in &want {
        let old = kept
            .iter()
            .find(|row| Row::Wait((*row).clone()).key() == *key);
        if old != Some(wait) {
            puts.push((key.clone(), Row::Wait(wait.clone()).to_value()?));
            changed = true;
        }
    }
    if changed {
        writer.transact(|tx| {
            let mut kv = tx.kv(LEDGER_NAMESPACE);
            for (key, value) in puts {
                kv.put(&key, value)?;
            }
            Ok(())
        })?;
    }
    Ok(changed)
}

/// The waiting rows of the changes of runs (overturns included) that wait for a person.
fn change_rows(project: &str, patterns: &SecretPatterns, cx: &App) -> Vec<WaitingRow> {
    let Some(repo) = repo_of(project, cx) else {
        return Vec::new();
    };
    let filter = ChangeFilter {
        state: Some(ChangeState::Requested),
        ..ChangeFilter::default()
    };
    let changes = match repo.changes(&filter) {
        Ok(changes) => changes,
        Err(error) => {
            log::warn!("unattended: reading the changes of {project}: {error:#}");
            return Vec::new();
        }
    };
    let overturns: BTreeSet<String> = repo
        .state()
        .and_then(|state| {
            state
                .read(|read| {
                    Ok(read
                        .kv(bongos_unattended_model::decisions::DECISIONS_NAMESPACE)
                        .scan(bongos_unattended_model::decisions::OVERTURN_PREFIX)?
                        .into_iter()
                        .filter_map(|(key, _)| {
                            key.strip_prefix(bongos_unattended_model::decisions::OVERTURN_PREFIX)
                                .map(str::to_string)
                        })
                        .collect())
                })
                .ok()
        })
        .unwrap_or_default();
    changes
        .into_iter()
        .filter(|change| change.author.run.is_some() || overturns.contains(&change.change_id))
        .filter_map(|change| {
            let Some(LandingEvent::Waiting { reason, .. }) = repo.landing_status(&change.change_id)
            else {
                return None;
            };
            let overturn = overturns.contains(&change.change_id);
            let text = format!(
                "change {}{} waits for a person: {reason}",
                change.name,
                if overturn {
                    " (overturns a decision)"
                } else {
                    ""
                }
            );
            Some(WaitingRow::for_you(
                &format!("change:{}", change.change_id),
                "landing",
                WaitingKind::Change,
                short(&text, patterns),
                &rfc3339(change.updated),
            ))
        })
        .collect()
}

/// The waiting row of the decisions nobody reviewed, when there are any.
fn decision_row(read: &StateRead) -> Result<Option<WaitingRow>> {
    let pending: Vec<Decision> = read_all(read)?
        .into_iter()
        .filter(|decision| decision.status == DecisionStatus::Pending)
        .collect();
    let Some(oldest) = pending.iter().map(|decision| decision.at.as_str()).min() else {
        return Ok(None);
    };
    let count = u32::try_from(pending.len()).unwrap_or(u32::MAX);
    let mut row = WaitingRow::for_you(
        "decisions",
        "pending",
        WaitingKind::Decisions,
        format!(
            "{count} decision{} to review",
            if count == 1 { "" } else { "s" }
        ),
        oldest,
    );
    row.count = Some(count);
    Ok(Some(row))
}

/// With the wait graph on, the arrival and the chain of each row as the graph has them; see
/// [`apply_graph`].
fn graph_columns(project: &str, infos: &[PrereqWaitInfo], rows: &mut [WaitingRow], cx: &App) {
    if let Some(snapshot) = bongos_wait_graph::WaitGraph::snapshot(project, cx) {
        apply_graph(&snapshot, infos, rows);
    }
}

/// The graph item a row stands for: a prerequisite row its target task (from `infos`), a run's
/// attention row (a gate, a question, a stop) or judge halt row the run, a lane row the lane.
/// `None` for rows the graph has no item for (environment waits, triggers, the dispatcher,
/// changes, decisions).
fn graph_item(row: &WaitingRow, infos: &[PrereqWaitInfo]) -> Option<ItemRef> {
    match row.kind {
        WaitingKind::Prerequisite => infos
            .iter()
            .find(|info| info.key.to_string() == row.key)
            .map(|info| ItemRef::Task(info.target.clone())),
        WaitingKind::Attention | WaitingKind::JudgeHalt => Some(ItemRef::Run(row.run.clone())),
        WaitingKind::Lane => row
            .run
            .strip_prefix(LANE_OWNER)
            .map(|lane| ItemRef::Lane(lane.to_string())),
        _ => None,
    }
}

/// The arrival and the chain of each row's graph item as `snapshot` has them; rows it has no
/// entry for keep what they say.
pub(crate) fn apply_graph(
    snapshot: &GraphSnapshot,
    infos: &[PrereqWaitInfo],
    rows: &mut [WaitingRow],
) {
    for row in rows.iter_mut() {
        let Some(item) = graph_item(row, infos) else {
            continue;
        };
        if let Some(verdict) = crate::wait_graph_runs::item_verdict(snapshot, &item) {
            row.arrival = Some(verdict.arrival_text());
            row.chain = Some(verdict.chain);
        }
    }
}

impl UnattendedRuns {
    /// Everything of `project` that waits, listed once: every run whose attention is set, its
    /// environment and prerequisite waits, the environment waits of triggers, lanes and the
    /// dispatcher, the changes of runs waiting for a person, and the pending decisions.
    pub fn waiting_list(&self, project: &str, cx: &App) -> Vec<WaitingRow> {
        let waits = self.waits();
        let patterns = crate::judge::secret_patterns(cx);
        let mut rows: Vec<WaitingRow> = waits
            .sources()
            .runs(project, cx)
            .iter()
            .flat_map(|facts| {
                let infos = waits.infos(facts, cx);
                let attention = waits.attention(facts, cx);
                let mut rows = run_rows(&facts.run, &facts.state, &infos, attention.as_ref());
                graph_columns(project, &infos, &mut rows, cx);
                rows
            })
            .collect();
        if let Some(writer) = crate::env::repo_writer(project, cx) {
            let read =
                |read: &StateRead| Ok((environment_items(read, &patterns)?, decision_row(read)?));
            match writer.read(read) {
                Ok((items, decisions)) => {
                    let mut items: Vec<WaitingRow> =
                        items.into_iter().map(|item| item.row).collect();
                    graph_columns(project, &[], &mut items, cx);
                    rows.extend(items);
                    rows.extend(decisions);
                }
                Err(error) => log::warn!("unattended: reading the waiting items: {error:#}"),
            }
        }
        rows.extend(change_rows(project, &patterns, cx));
        rows
    }

    /// The decisions of `project` `filter` lets through, pending first.
    pub fn decisions(&self, project: &str, filter: DecisionFilter, cx: &App) -> Vec<Decision> {
        let Some(writer) = crate::env::repo_writer(project, cx) else {
            return Vec::new();
        };
        match writer.read(read_all) {
            Ok(decisions) => pending_first(
                decisions
                    .into_iter()
                    .filter(|decision| filter.matches(decision))
                    .collect(),
            ),
            Err(error) => {
                log::warn!("unattended: reading the decisions: {error:#}");
                Vec::new()
            }
        }
    }
}

/// Rebuilds the ledger's environment wait rows and the waiting rows of `project`, where this
/// process is the writer, and sends the notice each new item is owed.
pub(crate) fn refresh_waiting(project: &str, cx: &mut App) {
    let Some(writer) = crate::env::repo_writer(project, cx) else {
        return;
    };
    let patterns = crate::judge::secret_patterns(cx);
    if let Err(error) = sync_environment_waits(&writer, Utc::now(), &patterns) {
        log::error!("ledger: recording the environment waits of {project}: {error:#}");
    }
    let Some(runs) = UnattendedRuns::global(cx) else {
        return;
    };
    let rows = runs.waiting_list(project, cx);
    if let Err(error) = replace_waiting(&writer, &rows) {
        log::error!("unattended: writing the waiting rows of {project}: {error:#}");
        return;
    }
    notify_items(&writer, &rows, cx);
    crate::inbox_bridge::post_waiting(project, &writer, &rows, cx);
}

/// One notice for each item whose wait keeps no notice of its own: a run's attention and a
/// change that waits for a person. The notice rows keep it to one, across restarts too.
fn notify_items(writer: &Arc<StateWriter>, rows: &[WaitingRow], cx: &mut App) {
    // The notice of a change that no longer waits goes, so a later wait of it is told again.
    let waiting: BTreeSet<String> = rows
        .iter()
        .filter(|row| row.kind == WaitingKind::Change)
        .map(|row| {
            format!(
                "{NOTIFIED_PREFIX}change/{}",
                row.run.trim_start_matches("change:")
            )
        })
        .collect();
    let stale = writer.read(|read| {
        Ok(read
            .kv(UNATTENDED_NAMESPACE)
            .scan(&format!("{NOTIFIED_PREFIX}change/"))?
            .into_iter()
            .map(|(key, _)| key)
            .filter(|key| !waiting.contains(key))
            .collect::<Vec<_>>())
    });
    for key in stale.unwrap_or_default() {
        crate::wait_keeping::delete_row(writer, &key);
    }
    for row in rows {
        let (notice, since, body) = match row.kind {
            WaitingKind::Attention => (
                format!("{NOTIFIED_PREFIX}{}/attention", row.run),
                row.text.clone(),
                format!(
                    "Run {}: {}",
                    bongos_lanes_model::short_run(&row.run),
                    row.text
                ),
            ),
            WaitingKind::Change => (
                format!("{NOTIFIED_PREFIX}{}", row.run.replacen(':', "/", 1)),
                row.since.clone(),
                row.text.clone(),
            ),
            _ => continue,
        };
        debug_assert!(row.in_group(GROUP_YOU));
        match notice_once(writer, &notice, &since, true) {
            Ok(Some(title)) => crate::wait_keeping::tell(title, &body, cx),
            Ok(None) => {}
            Err(error) => log::error!("unattended: recording a notice: {error:#}"),
        }
    }
}
