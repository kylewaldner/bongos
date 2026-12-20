//! The health step of the dispatcher pass: giving back the claims of hosted jobs that died.
//!
//! [`give_back`] reads the records of the pass's one fresh read and, for every task ref whose
//! owner engine starts with `hosted-`, asks the provider about the run the claim names:
//!
//! - no `run` on the claim: never touched, reported;
//! - `run_view` says that run, at that attempt (or a later one), is `completed`: one cede writes
//!   the task ref as a released record with the note `note::after` gives and deletes the lane
//!   ref, each at the version read; a change that lost to another writer (the job's own release,
//!   a new job of the slot that re-took the task) is left for the next pass;
//! - the run is live: nothing;
//! - the answer is an error or not found: nothing, however old the claim; once
//!   `unknown_run_grace_minutes` passed since this reader first saw that claim commit (kept in the
//!   pass record's `claims_seen`), it is reported as unknown for a person.
//!
//! A claim held by a PC's engine is never touched. The note's class is `Cancelled` when a
//! `hosted/cancel-<run id>` record exists, `JobTimeLimit` when the run's conclusion is
//! `timed_out`, else `RunnerLost`; its tree is the tree of the task's pushed work
//! ([`HealthSeams::tree`]), the tree the previous note names when that cannot be read. A note
//! that reaches `max_attempts` keeps the released record `halted`, and a "needs you" inbox item
//! is written to the remote (`inbox/<id>`, an id made from the task and its note, so it is one
//! item however many passes deliver it): right after the cede, and again by every later pass
//! that finds the kept halted record and no item.
//!
//! The step also deletes the `hosted/cancel-<run id>` records of runs that completed and no
//! claim still names, and breaks the locks the store reports expired whose holder is a `hosted-`
//! engine with no live run (a lease on the record seen).
//!
//! With `health_actions` off, or under `--report`, the step writes nothing and only says what it
//! would do. A remote error ends the step and leaves every claim that is still held.

use std::collections::{BTreeMap, BTreeSet};

use bongos_forge::{ForgeError, RunInfo};
use bongos_hosted_model::note::{self, EndClass, HostedNote, HostedRun, RunEnd};
use bongos_inbox_model::format::{Item, SUPPORTED_VERSION, render};
use bongos_project_repo_model::authority::{EngineId, LockRecord, RecordKey};

use crate::dispatch::{
    ClaimSeen, DISPATCHER_ENGINE, PASS_RECORD, PassRecord, Records, SeamInput, SeamReport, run_name,
};
use crate::finish::class_word;

/// The prefix of a cancel record's name: `hosted/cancel-<run id>`.
pub const CANCEL_PREFIX: &str = "cancel-";
/// The kind of the inbox item a halted task gets.
pub const NEEDS_YOU_KIND: &str = "needs-you";
/// The source of the inbox items the pass writes.
pub const INBOX_SOURCE: &str = "hosted-dispatcher";

/// One write of a cede, at the version read; `body: None` deletes the record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CedeWrite {
    pub key: RecordKey,
    pub expected: String,
    pub body: Option<String>,
}

/// Why a write of the health step was not made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriteError {
    /// A record changed since it was read: nothing was written, the next pass reads again.
    Lost(String),
    /// The remote could not be reached or refused the change.
    Remote(String),
}

/// What the health step asks of the shared state and the task's code remote. Every method
/// blocks.
pub trait HealthSeams {
    /// Reads `keys` from the remote itself.
    fn read_fresh(&mut self, keys: &[RecordKey]) -> Result<Records, String>;
    /// The cede of `writes` as one atomic change ([`SharedState::cede`]).
    fn cede(&mut self, writes: Vec<CedeWrite>) -> Result<(), WriteError>;
    /// Deletes `key` at `version`.
    fn delete(&mut self, key: &RecordKey, version: &str) -> Result<(), WriteError>;
    /// Writes `key`, expecting it absent; `Ok(false)` when it is there already.
    fn create(&mut self, key: &RecordKey, body: &str) -> Result<bool, String>;
    /// The locks the store judges expired, each with the record it holds.
    fn expired_locks(&mut self) -> Result<Vec<(String, LockRecord)>, String>;
    /// Breaks the lock `name` only while it holds `seen`.
    fn break_lock(&mut self, name: &str, seen: &LockRecord) -> Result<(), WriteError>;
    /// The tree of `task`'s pushed work: of its pushed work-in-progress snapshot when that
    /// descends from the pushed task branch tip, else of the tip; `None` when it cannot be read.
    fn tree(&mut self, task: &str) -> Option<String>;
    /// The project's id, for the inbox items.
    fn project(&self) -> String;
}

/// A task ref owned by a lane of a hosted engine.
struct HostedClaim<'a> {
    task: &'a str,
    version: &'a str,
    table: toml::Table,
    engine: EngineId,
    lane: String,
    run: Option<HostedRun>,
}

/// What the provider says of one run.
enum RunAnswer {
    Live,
    /// Completed at `attempt`, with its conclusion.
    Completed {
        attempt: u32,
        timed_out: bool,
    },
    /// The provider has no such run (deleted, or never was): it is not live.
    NotFound(String),
    Unknown(String),
}

fn answer_of(result: &Result<RunInfo, ForgeError>) -> RunAnswer {
    match result {
        Ok(info) if info.status == "completed" => RunAnswer::Completed {
            attempt: info.attempt,
            timed_out: info.conclusion.as_deref() == Some("timed_out"),
        },
        Ok(_) => RunAnswer::Live,
        Err(error @ ForgeError::NotFound) => RunAnswer::NotFound(error.to_string()),
        Err(error) => RunAnswer::Unknown(error.to_string()),
    }
}

fn minutes_between(earlier: u64, later: u64) -> u64 {
    later.saturating_sub(earlier) / 60
}

fn str_field<'a>(table: &'a toml::Table, key: &str) -> Option<&'a str> {
    table.get(key).and_then(|value| value.as_str())
}

fn note_of(table: &toml::Table) -> Option<HostedNote> {
    table.get("note").cloned()?.try_into().ok()
}

fn hosted_claims(records: &Records) -> Vec<HostedClaim<'_>> {
    let mut claims: Vec<HostedClaim> = records
        .iter()
        .filter_map(|(key, stored)| {
            let RecordKey::Task(task) = key else {
                return None;
            };
            let table: toml::Table = stored.body.parse().ok()?;
            let lane = str_field(&table, "lane")?.to_string();
            let engine = EngineId::new(str_field(&table, "engine")?).ok()?;
            if !engine.is_hosted() {
                return None;
            }
            let run = table
                .get("run")
                .cloned()
                .and_then(|run| run.try_into().ok());
            Some(HostedClaim {
                task,
                version: &stored.version,
                table,
                engine,
                lane,
                run,
            })
        })
        .collect();
    claims.sort_by(|a, b| a.task.cmp(b.task));
    claims
}

/// The released records kept halted with a note that reached `max_attempts`, by task.
fn halted_records(records: &Records, max_attempts: u32) -> Vec<(String, HostedNote)> {
    let mut halted: Vec<(String, HostedNote)> = records
        .iter()
        .filter_map(|(key, stored)| {
            let RecordKey::Task(task) = key else {
                return None;
            };
            let table: toml::Table = stored.body.parse().ok()?;
            if table.contains_key("lane") || str_field(&table, "state") != Some("halted") {
                return None;
            }
            let note = note_of(&table)?;
            note::reached(&note, max_attempts).then(|| (task.clone(), note))
        })
        .collect();
    halted.sort_by(|a, b| a.0.cmp(&b.0));
    halted
}

/// The released body of `claim` with `written` as its note: no owner, no run, the prepared
/// commit and finished leaves kept, and `halted` when the note reached `max_attempts`.
fn released_body(claim: &HostedClaim, written: &HostedNote, halted: bool) -> Option<String> {
    let mut table = claim.table.clone();
    for key in ["engine", "lane", "runs_on", "run", "state"] {
        table.remove(key);
    }
    table.insert("note".into(), toml::Value::try_from(written).ok()?);
    if halted {
        table.insert("state".into(), toml::Value::String("halted".into()));
    }
    toml::to_string(&table).ok()
}

/// The id of the inbox item of `task` halted with `note`: the same for every pass that delivers
/// it.
pub fn needs_you_id(task: &str, note: &HostedNote) -> String {
    let tree: String = note
        .tree
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(12)
        .collect();
    let tree = if tree.is_empty() { "none".into() } else { tree };
    format!("hosted-halted-{task}-{}-{tree}", note.attempts)
}

/// The inbox item of `task` halted with `note`, as the record `inbox/<id>` holds it.
pub fn needs_you_record(project: &str, task: &str, note: &HostedNote, now: u64) -> String {
    let item = Item {
        version: SUPPORTED_VERSION,
        kind: NEEDS_YOU_KIND.to_string(),
        created: chrono::DateTime::from_timestamp(i64::try_from(now).unwrap_or(0), 0)
            .unwrap_or_default(),
        source: INBOX_SOURCE.to_string(),
        group: Some(format!("task:{task}")),
        target: Some(format!("task:{task}")),
        summary: format!(
            "Task {task} is halted on GitHub-hosted lanes after {} tries",
            note.attempts
        ),
        actions: Vec::new(),
        extra: vec![(
            bongos_inbox_model::remote::PROJECT.to_string(),
            project.to_string(),
        )],
        body: format!(
            "Its hosted jobs ended {} times without finishing it on the same work (the last one: {}). \
             Hosted lanes no longer take it; take it over at a PC.\n",
            note.attempts,
            class_word(note.class)
        ),
        body_loaded: true,
    };
    bongos_inbox_model::remote::RemoteItem::new(INBOX_SOURCE, &render(&item)).render()
}

/// The slot `(kind, slot)` of a hosted lane job's engine id, `hosted-<kind>-<slot>`.
fn slot_of(engine: &str) -> Option<(&str, u32)> {
    let rest = engine.strip_prefix("hosted-")?;
    let (kind, slot) = rest.rsplit_once('-')?;
    let slot = slot.parse().ok()?;
    (!kind.is_empty()).then_some((kind, slot))
}

/// The health step (see the module documentation).
pub fn give_back(seams: &mut dyn HealthSeams, input: &SeamInput) -> SeamReport {
    let acting = input.settings.switches.health_actions && !input.report_only;
    let why_not = if input.report_only {
        "--report"
    } else {
        "health_actions is off"
    };
    let timing = &input.settings.timing;
    let mut report = SeamReport::default();
    let previous_seen = input
        .records
        .get(&RecordKey::Hosted(PASS_RECORD.into()))
        .and_then(|stored| PassRecord::parse(&stored.body))
        .map(|record| record.claims_seen)
        .unwrap_or_default();
    let mut seen = Vec::new();

    let mut views: BTreeMap<u64, Result<RunInfo, ForgeError>> = BTreeMap::new();
    let mut rate_limited = false;
    let mut view = |id: u64, rate_limited: &mut bool| -> RunAnswer {
        if *rate_limited && !views.contains_key(&id) {
            return RunAnswer::Unknown("the provider's rate limit".into());
        }
        let result = views
            .entry(id)
            .or_insert_with(|| input.forge.run_view(input.call, input.repo, id));
        if matches!(result, Err(ForgeError::RateLimited { .. })) {
            *rate_limited = true;
        }
        answer_of(result)
    };

    // The engines with a live run this pass, so their locks are not broken.
    let mut live_engines: BTreeSet<String> = BTreeSet::new();
    let mut dead = Vec::new();
    // The run ids still named by a claim that stays held.
    let mut held_runs: BTreeSet<String> = BTreeSet::new();
    for claim in hosted_claims(input.records) {
        let Some(run) = claim.run.clone() else {
            report.notes.push(format!(
                "health: task {} held by {} names no hosted run: left for a person",
                claim.task, claim.engine
            ));
            continue;
        };
        let answer = match run.run_id.parse::<u64>() {
            Ok(id) => view(id, &mut rate_limited),
            Err(_) => RunAnswer::Unknown(format!("{} is not a run id", run.run_id)),
        };
        let unknown = match answer {
            RunAnswer::Live => {
                live_engines.insert(claim.engine.to_string());
                held_runs.insert(run.run_id.clone());
                None
            }
            RunAnswer::Completed { attempt, .. } if attempt < run.attempt => Some(format!(
                "run {} shows attempt {attempt}, before the claim's {}",
                run.run_id, run.attempt
            )),
            RunAnswer::Completed { timed_out, .. } => {
                dead.push((claim, run, timed_out));
                continue;
            }
            // A claim whose run the provider does not know is left for a person, as an error is.
            RunAnswer::NotFound(error) | RunAnswer::Unknown(error) => Some(error),
        };
        if let Some(error) = unknown {
            held_runs.insert(run.run_id.clone());
            let at = previous_seen
                .iter()
                .find(|entry| entry.task == claim.task && entry.version == claim.version)
                .map_or(input.now, |entry| entry.at);
            seen.push(ClaimSeen {
                task: claim.task.to_string(),
                version: claim.version.to_string(),
                at,
            });
            if minutes_between(at, input.now) >= u64::from(timing.unknown_run_grace_minutes) {
                report.notes.push(format!(
                    "health: unknown: task {} held by {} for run {} ({error}): never given back on an unknown answer; a person decides",
                    claim.task, claim.engine, run.run_id
                ));
            }
        }
    }
    report.claims_seen = Some(seen);

    // The lane refs of the dead claims the pass's read does not have.
    let lane_key = |claim: &HostedClaim| RecordKey::Lane {
        engine: claim.engine.clone(),
        lane: claim.lane.clone(),
    };
    let missing: Vec<RecordKey> = dead
        .iter()
        .map(|(claim, _, _)| lane_key(claim))
        .filter(|key| !input.records.contains_key(key))
        .collect();
    let lanes = if missing.is_empty() {
        Records::new()
    } else {
        match seams.read_fresh(&missing) {
            Ok(lanes) => lanes,
            Err(error) => {
                report.notes.push(format!(
                    "health: the shared state could not be read ({error}); every claim stays"
                ));
                return report;
            }
        }
    };

    let mut halted_now: Vec<(String, HostedNote)> = Vec::new();
    let mut remote_error = false;
    for (claim, run, timed_out) in dead {
        let key = lane_key(&claim);
        let Some(lane) = input.records.get(&key).or_else(|| lanes.get(&key)) else {
            held_runs.insert(run.run_id.clone());
            report.notes.push(format!(
                "health: task {} is held by {} whose lane ref is gone: a retained claim, left for a person",
                claim.task, claim.engine
            ));
            continue;
        };
        let names_task = lane
            .body
            .parse::<toml::Table>()
            .ok()
            .is_some_and(|table| str_field(&table, "task") == Some(claim.task));
        if !names_task {
            held_runs.insert(run.run_id.clone());
            report.notes.push(format!(
                "health: task {} is held by {} whose lane ref names another task: left for a person",
                claim.task, claim.engine
            ));
            continue;
        }
        let cancel_recorded = input
            .records
            .contains_key(&RecordKey::Hosted(format!("{CANCEL_PREFIX}{}", run.run_id)));
        let class = if cancel_recorded {
            EndClass::Cancelled
        } else if timed_out {
            EndClass::JobTimeLimit
        } else {
            EndClass::RunnerLost
        };
        let end = RunEnd {
            class,
            usage_limit: false,
            cancel_recorded,
        };
        let prev = note_of(&claim.table);
        let tree = seams
            .tree(claim.task)
            .or_else(|| prev.as_ref().map(|prev| prev.tree.clone()))
            .unwrap_or_default();
        let written = note::after(prev.as_ref(), end, &tree);
        let halted = note::reached(&written, timing.max_attempts);
        let line = format!(
            "task {} of {} (run {} attempt {}): {}, attempt {} of {}{}",
            claim.task,
            claim.engine,
            run.run_id,
            run.attempt,
            class_word(class),
            written.attempts,
            timing.max_attempts,
            if halted { ", halted for a person" } else { "" }
        );
        if !acting {
            report
                .notes
                .push(format!("health: would give back {line} ({why_not})"));
            if halted {
                halted_now.push((claim.task.to_string(), written));
            }
            continue;
        }
        let Some(body) = released_body(&claim, &written, halted) else {
            held_runs.insert(run.run_id.clone());
            report.notes.push(format!(
                "health: the released record of task {} cannot be written: left",
                claim.task
            ));
            continue;
        };
        let writes = vec![
            CedeWrite {
                key: RecordKey::Task(claim.task.to_string()),
                expected: claim.version.to_string(),
                body: Some(body),
            },
            CedeWrite {
                key,
                expected: lane.version.clone(),
                body: None,
            },
        ];
        match seams.cede(writes) {
            Ok(()) => {
                report.gave_back.push(line);
                if halted {
                    halted_now.push((claim.task.to_string(), written));
                }
            }
            Err(WriteError::Lost(error)) => {
                held_runs.insert(run.run_id.clone());
                report.notes.push(format!(
                    "health: task {} changed since it was read ({error}): left for the next pass",
                    claim.task
                ));
            }
            Err(WriteError::Remote(error)) => {
                report.notes.push(format!(
                    "health: the shared state refused or could not be reached ({error}); every claim still held stays"
                ));
                remote_error = true;
                break;
            }
        }
    }

    // The needs-you items, after the cedes: of the tasks halted now and of every kept halted
    // record of the read, each written once.
    let mut items: BTreeMap<String, (String, HostedNote)> = BTreeMap::new();
    for (task, note) in halted_records(input.records, timing.max_attempts)
        .into_iter()
        .chain(halted_now)
    {
        let id = needs_you_id(&task, &note);
        // One item whose id is no valid record name is skipped and reported; it never ends the
        // step for the others.
        if let Err(error) = RecordKey::Inbox(id.clone()).validated() {
            report.notes.push(format!(
                "health: the needs-you item of task {task} was skipped: its id is not a valid record name ({error})"
            ));
            continue;
        }
        items.insert(id, (task, note));
    }
    if !remote_error && !items.is_empty() {
        if acting {
            let keys: Vec<RecordKey> = items.keys().cloned().map(RecordKey::Inbox).collect();
            match seams.read_fresh(&keys) {
                Ok(found) => {
                    let project = seams.project();
                    for (id, (task, note)) in &items {
                        let key = RecordKey::Inbox(id.clone());
                        if found.contains_key(&key) {
                            continue;
                        }
                        let body = needs_you_record(&project, task, note, input.now);
                        match seams.create(&key, &body) {
                            Ok(true) => report
                                .notes
                                .push(format!("health: needs you: task {task} is halted")),
                            Ok(false) => {}
                            Err(error) => {
                                report.notes.push(format!(
                                    "health: the needs-you item of task {task} was not written ({error}); the next pass writes it"
                                ));
                                remote_error = true;
                                break;
                            }
                        }
                    }
                }
                Err(error) => {
                    report.notes.push(format!(
                        "health: the inbox could not be read ({error}); the next pass delivers its items"
                    ));
                    remote_error = true;
                }
            }
        } else {
            for (task, _) in items.values() {
                report.notes.push(format!(
                    "health: would deliver a needs-you item for halted task {task} ({why_not})"
                ));
            }
        }
    }
    if remote_error {
        return report;
    }

    // The cancel records of runs that are not live (completed, or unknown to the provider) and
    // that no held claim names.
    let mut cancels: Vec<(&String, &str)> = input
        .records
        .iter()
        .filter_map(|(key, stored)| match key {
            RecordKey::Hosted(name) => Some((name, stored.version.as_str())),
            _ => None,
        })
        .filter(|(name, _)| name.starts_with(CANCEL_PREFIX))
        .collect();
    cancels.sort();
    for (name, version) in cancels {
        let run_id = &name[CANCEL_PREFIX.len()..];
        if held_runs.contains(run_id) {
            continue;
        }
        let Ok(id) = run_id.parse::<u64>() else {
            continue;
        };
        if !matches!(
            view(id, &mut rate_limited),
            RunAnswer::Completed { .. } | RunAnswer::NotFound(_)
        ) {
            continue;
        }
        if !acting {
            report.notes.push(format!(
                "health: would delete hosted/{name}: run {run_id} ended ({why_not})"
            ));
            continue;
        }
        match seams.delete(&RecordKey::Hosted(name.clone()), version) {
            Ok(()) => report
                .notes
                .push(format!("health: deleted hosted/{name}: run {run_id} ended")),
            Err(WriteError::Lost(_)) => {}
            Err(WriteError::Remote(error)) => {
                report
                    .notes
                    .push(format!("health: hosted/{name} was not deleted ({error})"));
                return report;
            }
        }
    }

    // Expired locks of hosted engines with no live run. A slot's liveness needs the runs
    // listing; without it no lock is broken.
    let Some(runs) = input.runs else {
        return report;
    };
    let expired = match seams.expired_locks() {
        Ok(expired) => expired,
        Err(error) => {
            report
                .notes
                .push(format!("health: the locks could not be read ({error})"));
            return report;
        }
    };
    for (name, seen_lock) in expired {
        let holder = seen_lock.holder.as_str();
        if !seen_lock.holder.is_hosted() || live_engines.contains(holder) {
            continue;
        }
        // The dispatcher runs one pass at a time, so an earlier pass's lock is dead; a slot's
        // engine is live while a listed run of its slot is not completed; any other hosted engine
        // cannot be judged here.
        let live = if holder == DISPATCHER_ENGINE || holder == input.engine {
            false
        } else if let Some((kind, slot)) = slot_of(holder) {
            let name = run_name(kind, slot);
            runs.iter()
                .any(|run| run.name == name && run.status != "completed")
        } else {
            true
        };
        if live {
            continue;
        }
        if !acting {
            report.notes.push(format!(
                "health: would break the expired lock {name} of {holder} ({why_not})"
            ));
            continue;
        }
        match seams.break_lock(&name, &seen_lock) {
            Ok(()) => report
                .notes
                .push(format!("health: broke the expired lock {name} of {holder}")),
            Err(WriteError::Lost(_)) => {}
            Err(WriteError::Remote(error)) => {
                report
                    .notes
                    .push(format!("health: the lock {name} was not broken ({error})"));
                return report;
            }
        }
    }
    report
}
