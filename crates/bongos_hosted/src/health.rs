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
//! A leaf a hosted job worked ahead of its parent is held by its work-ahead record
//! (`workahead/<leaf>`), not by a task record. Once that job's run completed, one cede rewrites
//! the record with no `lane`, `run` or `engine` and deletes the job's lane ref, each at the
//! version read; no task record is touched, so the top-level task's record and owner stay as
//! they are. When the dead job's lane ref is gone already, the record alone is rewritten the
//! same way (a plain swap, with no cede). A give-back of a task claim touches no `workahead/`
//! record.
//!
//! A queue item (in a `queue/<name>` record of the read) claimed by a `hosted-` engine names the
//! hosted run that took it. Once `run_view` says that run, at that attempt (or a later one), is
//! `completed` while the item is still claimed under it, the item is given back with one try
//! used, open again or exhausted at its queue's `max_attempts`, in one swap of the queue's record
//! ([`HealthSeams::give_back_item`]); the failure's reason is the class word below. A live run or
//! an unknown answer leaves the item, and an item held by a PC's engine, or with no run, is never
//! judged (its run is never viewed).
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
//! engine with no live run (a lease on the record seen). The dispatcher's local store starts every
//! pass empty, so a lock's age is counted from the pass record's `locks_seen` (the dispatcher's own
//! clock when a pass first listed that lock, [`HealthSeams::listed_locks`]); a lock seen for its
//! whole expiry is expired too, and is broken under the same guards.
//!
//! With self-healing on (`[self_healing] enabled`, and a sink to file through,
//! [`HealthSeams::files_stops`]), what the step leaves for a person goes to the fix queue instead:
//! each claim left for a person (no run, an unknown run past the grace, a lane ref gone, a lane ref
//! naming another task) is filed as a `Health` stop, and a note that reaches `max_attempts` is
//! filed as an `AttemptsReached` stop before the cede, which then writes the kept halted record
//! held by the filed item (`held_by`, ending `FixQueued`), with no "needs you" item. A kept halted
//! record of the read held by no item (its filing failed, or a crash came between the two) is
//! filed and marked at the version read. Filing folds through the queue's dedupe, so every pass
//! may file again and one stop is one item; each filed stop is noted once per pass. A stop only a
//! person can answer (`Filed::person`) also keeps today's note and inbox item, and a filing that
//! fails is noted and leaves today's behavior, for the next pass to file.
//!
//! With self-healing on, the step is also the backstop of the release on settle: every kept
//! halted record held by an item that ended (`Done` or `Closed` in the fix queue's record of the
//! read, [`HealthSeams::ended_items`]) is released ([`HealthSeams::release_held`]), and then the
//! evidence records that item names are deleted. The same pass also sweeps the evidence records
//! no live item (open, claimed or exhausted, [`HealthSeams::live_evidence`]) names: one older than
//! three days, or outside the newest 200, is deleted; with no queue record or one that cannot be
//! read, none is.
//!
//! A cede that keeps a record halted (its note reached `max_attempts`) fires the project's halt
//! and alert triggers for an `AttemptsReached` stop once it succeeded
//! ([`HealthSeams::fire_stop_triggers`]), self-healing on or off; a trigger that fails is noted.
//!
//! With `health_actions` off, or under `--report`, the step writes, files and fires nothing and only
//! says what it would do. A remote error ends the step and leaves every claim that is still held.

use std::collections::{BTreeMap, BTreeSet};

use bongos_forge::{ForgeError, RunInfo};
use bongos_hosted_model::healing::{Ending, Filed, HealthStop, StopFacts, StopFired, StopSource};
use bongos_hosted_model::note::{self, EndClass, HostedNote, HostedRun, RunEnd, UsageReset};
use bongos_inbox_model::format::{Item, SUPPORTED_VERSION, render};
use bongos_project_repo_model::authority::{EngineId, LockRecord, RecordKey};

use crate::dispatch::{
    ClaimSeen, DISPATCHER_ENGINE, FIRING_PREFIX, LockSeen, PASS_RECORD, PassRecord, Records,
    SeamInput, SeamReport, run_name,
};
use crate::finish::class_word;
use crate::triggers::FiringRecord;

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

impl std::fmt::Display for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WriteError::Lost(reason) | WriteError::Remote(reason) => f.write_str(reason),
        }
    }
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
    /// Rewrites `key` as `body`, only while it is at `version` (one swap).
    fn rewrite(&mut self, key: &RecordKey, version: &str, body: &str) -> Result<(), WriteError>;
    /// The locks the store judges expired, each with the record it holds.
    fn expired_locks(&mut self) -> Result<Vec<(String, LockRecord)>, String>;
    /// Every lock the store lists, expired or not, each with the record it holds; the health
    /// step ages them from the pass record's first sightings. By default none.
    fn listed_locks(&mut self) -> Result<Vec<(String, LockRecord)>, WriteError> {
        Ok(Vec::new())
    }
    /// Breaks the lock `name` only while it holds `seen`.
    fn break_lock(&mut self, name: &str, seen: &LockRecord) -> Result<(), WriteError>;
    /// The tree of `task`'s pushed work: of its pushed work-in-progress snapshot when that
    /// descends from the pushed task branch tip, else of the tip; `None` when it cannot be read.
    fn tree(&mut self, task: &str) -> Option<String>;
    /// The project's id, for the inbox items.
    fn project(&self) -> String;
    /// Whether stops are filed in the fix queue (a sink to file through, made only with
    /// `[self_healing] enabled`). By default they are not, and no stop is ever filed.
    fn files_stops(&self) -> bool {
        false
    }
    /// Files `facts` in the fix queue; a stop filed before with the same signature answers the
    /// same item. Only called when [`HealthSeams::files_stops`] is true.
    fn file_stop(&mut self, _facts: &StopFacts) -> Result<Filed, String> {
        Err("no stop sink".to_string())
    }
    /// Whether a run at the job time limit is reported as one stop whichever step sees it first
    /// (`github_lanes.run_reporting`). By default it is not.
    fn reports_time_limits(&self) -> bool {
        false
    }
    /// Whether only a person can answer the stop `facts`, as a filing of it answers
    /// `Filed::person`. The default assumes unattended approvals are off.
    fn person_must_act(&self, facts: &StopFacts) -> bool {
        facts.person_must_act(false).is_some()
    }
    /// The items of the fix queue `queue` that ended (`Done` or `Closed`), read from `body`, the
    /// queue's record as the pass read it; `Err` when it cannot be read.
    fn ended_items(&mut self, _queue: &str, _body: &str) -> Result<Vec<EndedItem>, String> {
        Err("no queue reader".to_string())
    }
    /// The evidence records, as `hosted/evidence-<run id>`, that an item of the fix queue `queue`
    /// that has not ended (open, claimed or exhausted) names, read from `body`; `None` when they
    /// cannot be read.
    fn live_evidence(&mut self, _queue: &str, _body: &str) -> Option<BTreeSet<String>> {
        None
    }
    /// Releases `task`, kept halted and held by the fix item `item`, in one swap at the version
    /// read (a lost swap reads again); `Ok(false)` when the record is not halted and held by
    /// `item` (another release came first, or it was never held by it).
    fn release_held(&mut self, _task: &str, _item: &str) -> Result<bool, String> {
        Err("no release".to_string())
    }
    /// Gives item `seq` of the fix queue `queue` back after the hosted run `run_id` of `holder`
    /// was lost (`why`): one try used, the item open again or exhausted, in one swap; `Ok(false)`
    /// when the item is no longer claimed by `holder` under `run_id` (another pass came first).
    /// By default there is no queue to write.
    fn give_back_item(
        &mut self,
        _queue: &str,
        _seq: u64,
        _holder: &str,
        _run_id: &str,
        _why: &str,
    ) -> Result<bool, WriteError> {
        Err(WriteError::Remote("no queue writer".to_string()))
    }
    /// Sweeps the retry records at time `now`, once each acting pass (never under `--report`);
    /// the note lines it made. By default there is nothing to sweep.
    fn retry_sweep(&mut self, _now: u64) -> Result<Vec<String>, WriteError> {
        Ok(Vec::new())
    }
    /// Fires the project's halt and alert triggers for the stop `facts`, whether or not
    /// self-healing is on; what they pushed. Never called for an automatic end. By default no
    /// trigger is known.
    fn fire_stop_triggers(&mut self, _facts: &StopFacts) -> Result<Vec<StopFired>, String> {
        Ok(Vec::new())
    }
}

/// Fires the project's halt and alert triggers for the stop `facts` of `task` through `fire`,
/// noting what each pushed under `step`; `false` when the firing failed (noted too). An end that
/// heals by itself is never a stop: it fires nothing and answers `true`.
pub(crate) fn fire_noted(
    fire: &mut dyn FnMut(&StopFacts) -> Result<Vec<StopFired>, String>,
    facts: &StopFacts,
    step: &str,
    what: &str,
    notes: &mut Vec<String>,
) -> bool {
    if StopFacts::is_automatic(&facts.reason) {
        return true;
    }
    match fire(facts) {
        Ok(fired) => {
            notes.extend(fired.iter().map(|fired| {
                format!(
                    "{step}: {what}: trigger {} {} {}",
                    fired.trigger,
                    if fired.folded {
                        "folded into"
                    } else {
                        "pushed"
                    },
                    fired.item
                )
            }));
            true
        }
        Err(error) => {
            notes.push(format!(
                "{step}: {what}: a halt or alert trigger did not fire ({error})"
            ));
            false
        }
    }
}

/// A fix-queue item that ended (`Done` or `Closed`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndedItem {
    /// `<queue>#<seq>`, as a held record's `held_by` names it.
    pub name: String,
    /// The evidence records its stops name, as `hosted/evidence-<run id>`.
    pub evidence: Vec<String>,
}

/// The record an evidence path `hosted/evidence-<run id>` names; `None` for any other path, so
/// the step never deletes a record that is not evidence.
fn evidence_key(path: &str) -> Option<RecordKey> {
    let name = path.strip_prefix("hosted/")?;
    if !name.starts_with(crate::evidence::EVIDENCE_PREFIX) {
        return None;
    }
    RecordKey::Hosted(name.to_string()).validated().ok()
}

/// The failure reason a health stop is filed with.
pub fn health_reason(stop: HealthStop) -> &'static str {
    match stop {
        HealthStop::NoRun => "no run",
        HealthStop::UnknownRun => "unknown run",
        HealthStop::LaneRefGone => "lane ref gone",
        HealthStop::LaneRefOther => "lane ref names another task",
        HealthStop::AttemptsReached => "attempts reached",
    }
}

/// The failure class of a claim left for a person (a stop of `AttemptsReached` has the class of
/// its note's last end).
pub const HEALTH_CLASS: &str = "health";

/// The facts of the health stop `stop` of `task`, found on the run `run` (if known), with `class`.
pub fn health_facts(task: &str, run: Option<&str>, stop: HealthStop, class: &str) -> StopFacts {
    StopFacts {
        run: run.map(str::to_string),
        workflow: None,
        task: Some(task.to_string()),
        reason: health_reason(stop).to_string(),
        class: class.to_string(),
        source: StopSource::Health(stop),
        evidence: None,
        extra: bongos_hosted_model::healing::StopExtra::default(),
    }
}

/// Whether a firing record of `records` is claimed by the job of the hosted run `run_id`: the
/// run is a trigger run.
fn firing_names_run(records: &Records, run_id: &str) -> bool {
    records.iter().any(|(key, stored)| {
        let RecordKey::Hosted(name) = key else {
            return false;
        };
        name.starts_with(FIRING_PREFIX)
            && FiringRecord::parse(&stored.body)
                .and_then(|record| record.claimed)
                .is_some_and(|claim| claim.run_id == run_id)
    })
}

/// Whether the dead run `run_id` is a trigger run cut at the job time limit whose stop is filed as
/// the trigger's own filing makes it: self-healing is on (`healing`), the run timed out, no cancel
/// is recorded for it, and a firing record claimed by it is read.
fn at_time_limit(
    seams: &dyn HealthSeams,
    input: &SeamInput,
    (healing, timed_out): (bool, bool),
    run_id: &str,
) -> bool {
    healing
        && timed_out
        && !input
            .records
            .contains_key(&RecordKey::Hosted(format!("{CANCEL_PREFIX}{run_id}")))
        && seams.reports_time_limits()
        && firing_names_run(input.records, run_id)
}

/// The facts of the health stop `stop` of `task` on the hosted run `run` at the job time limit:
/// those the trigger run's own filing gives, so both fold into one item.
fn time_limit_facts(task: &str, run: &str, stop: HealthStop) -> StopFacts {
    StopFacts::time_limit(run, true, None, Some(task), StopSource::Health(stop))
}

/// `note` held by the fix-queue item `item`: the stop ended as a queued fix.
fn held_by_item(mut note: HostedNote, item: &str) -> HostedNote {
    note.held_by = Some(item.to_string());
    note.ending = Some(Ending::FixQueued {
        item: item.to_string(),
    });
    note
}

/// The stops filed by one pass, by signature, so each is noted once.
#[derive(Default)]
struct Filings {
    noted: BTreeSet<String>,
}

impl Filings {
    /// Files `facts` of `task`; a filing is noted once per pass, a failure is noted and answers
    /// `None` (the caller then keeps today's behavior and the next pass files again).
    fn file(
        &mut self,
        seams: &mut dyn HealthSeams,
        facts: &StopFacts,
        task: &str,
        notes: &mut Vec<String>,
    ) -> Option<Filed> {
        match seams.file_stop(facts) {
            Ok(filed) => {
                if self.noted.insert(facts.signature()) {
                    notes.push(format!(
                        "health: task {task}: {}: {} the fix queue as {}",
                        facts.reason,
                        if filed.new { "filed in" } else { "already in" },
                        filed.item
                    ));
                }
                Some(filed)
            }
            Err(error) => {
                notes.push(format!(
                    "health: the stop of task {task} ({}) was not filed in the fix queue ({error}); the next pass files it",
                    facts.reason
                ));
                None
            }
        }
    }

    /// The claim of `task` (on `run`, if known) left for a person with the health stop `stop`:
    /// filed while `healing`, with the facts of a run at the job time limit when `at_limit`;
    /// today's note `today` is written as well when self-healing is off, the filing failed, or
    /// only a person can answer the stop.
    fn left_for_a_person(
        &mut self,
        (healing, at_limit): (bool, bool),
        seams: &mut dyn HealthSeams,
        report: &mut SeamReport,
        (task, run, stop): (&str, Option<&str>, HealthStop),
        today: String,
    ) {
        let filed = if healing {
            let facts = match run {
                Some(run) if at_limit => time_limit_facts(task, run, stop),
                _ => health_facts(task, run, stop, HEALTH_CLASS),
            };
            self.file(seams, &facts, task, &mut report.notes)
        } else {
            None
        };
        if filed.is_none_or(|filed| filed.person) {
            report.notes.push(today);
        }
    }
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

/// The ids of the hosted runs the task claims of `records` name: a run whose stop the give-back
/// files.
pub fn claimed_run_ids(records: &Records) -> BTreeSet<String> {
    hosted_claims(records)
        .into_iter()
        .filter_map(|claim| claim.run.map(|run| run.run_id))
        .collect()
}

/// The task each hosted run id named by a task claim holds (the first task by name when two
/// claims name one run).
pub fn claimed_run_tasks(records: &Records) -> BTreeMap<String, String> {
    let mut tasks = BTreeMap::new();
    for claim in hosted_claims(records) {
        if let Some(run) = claim.run {
            tasks
                .entry(run.run_id)
                .or_insert_with(|| claim.task.to_string());
        }
    }
    tasks
}

fn hosted_claims(records: &Records) -> Vec<HostedClaim<'_>> {
    hosted_records(records, false)
}

/// The work-ahead records of `records` a lane of a `hosted-` engine holds, by leaf.
fn hosted_work_ahead(records: &Records) -> Vec<HostedClaim<'_>> {
    hosted_records(records, true)
}

/// The task records (or, with `work_ahead`, the work-ahead records) of `records` a lane of a
/// `hosted-` engine holds, by task.
fn hosted_records(records: &Records, work_ahead: bool) -> Vec<HostedClaim<'_>> {
    let mut claims: Vec<HostedClaim> = records
        .iter()
        .filter_map(|(key, stored)| {
            let task = match key {
                RecordKey::Task(task) if !work_ahead => task,
                RecordKey::WorkAhead(child) if work_ahead => child,
                _ => return None,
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

/// A released record kept halted with a note that reached `max_attempts`.
struct HaltedRecord {
    task: String,
    version: String,
    table: toml::Table,
    note: HostedNote,
}

/// The released records kept halted with a note that reached `max_attempts`, by task.
fn halted_records(
    records: &Records,
    max_attempts: u32,
    max_limit_ends: u32,
    max_give_backs: u32,
) -> Vec<HaltedRecord> {
    let mut halted: Vec<HaltedRecord> = records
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
            note::reached(&note, max_attempts, max_limit_ends, max_give_backs).then(|| {
                HaltedRecord {
                    task: task.clone(),
                    version: stored.version.clone(),
                    table,
                    note,
                }
            })
        })
        .collect();
    halted.sort_by(|a, b| a.task.cmp(&b.task));
    halted
}

/// The body of a kept halted record `table` with `note` as its note.
fn with_note(table: &toml::Table, note: &HostedNote) -> Option<String> {
    let mut table = table.clone();
    table.insert("note".into(), toml::Value::try_from(note).ok()?);
    toml::to_string(&table).ok()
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

/// The released records of the read kept halted and held by a fix item, as `(task, item)`, by
/// task.
fn held_records(records: &Records) -> Vec<(String, String)> {
    let mut held: Vec<(String, String)> = records
        .iter()
        .filter_map(|(key, stored)| {
            let RecordKey::Task(task) = key else {
                return None;
            };
            let table: toml::Table = stored.body.parse().ok()?;
            if table.contains_key("lane") || str_field(&table, "state") != Some("halted") {
                return None;
            }
            Some((task.clone(), note_of(&table)?.held_by?))
        })
        .collect();
    held.sort();
    held
}

/// The fix queue's ended items, with the queue's name: `None` with self-healing off, no queue
/// set or no queue record in the read; an `Err` inside when the record cannot be read.
type Ended = Option<(String, Result<Vec<EndedItem>, String>)>;

/// The items of the fix queue of the read that ended (see [`Ended`]).
fn read_ended(seams: &mut dyn HealthSeams, input: &SeamInput) -> Ended {
    let healing = &input.settings.self_healing;
    if !healing.enabled {
        return None;
    }
    let queue = healing.queue.as_deref()?;
    let stored = input.records.get(&RecordKey::Queue(queue.to_string()))?;
    Some((queue.to_string(), seams.ended_items(queue, &stored.body)))
}

/// The backstop of the release on settle: with self-healing on, every halted record of the read
/// held by an item that ended (`Done` or `Closed` in the fix queue's record of the read) is
/// released, and then the evidence records the item names are deleted at the version read. The
/// release comes first, so a crash between the two leaves the evidence, which the next pass
/// deletes (the item still ended, whether or not it still holds a record). A release that finds
/// the record released already (the eager release won) is not an error. A missing queue record
/// releases nothing; a queue record that cannot be read, or a release or delete that fails,
/// leaves every hold still held for the next pass. Without `acting`, it only says what it would
/// do.
fn release_settled(
    seams: &mut dyn HealthSeams,
    input: &SeamInput,
    ended: &Ended,
    acting: bool,
    why_not: &str,
    report: &mut SeamReport,
) {
    let Some((queue, ended)) = ended else {
        return;
    };
    let ended = match ended {
        Ok(ended) => ended,
        Err(error) => {
            report.notes.push(format!(
                "health: the fix queue {queue} could not be read ({error}); every hold stays for the next pass"
            ));
            return;
        }
    };
    if ended.is_empty() {
        return;
    }
    let held = held_records(input.records);
    for item in ended {
        for (task, _) in held.iter().filter(|(_, by)| *by == item.name) {
            if !acting {
                report.notes.push(format!(
                    "health: would release task {task}: its fix {} ended ({why_not})",
                    item.name
                ));
                continue;
            }
            match seams.release_held(task, &item.name) {
                Ok(true) => report.notes.push(format!(
                    "health: released task {task}: its fix {} ended",
                    item.name
                )),
                Ok(false) => report.notes.push(format!(
                    "health: task {task} was released from {} already",
                    item.name
                )),
                Err(error) => {
                    report.notes.push(format!(
                        "health: task {task} could not be released from {} ({error}); every hold stays for the next pass",
                        item.name
                    ));
                    return;
                }
            }
        }
        for (name, key) in item
            .evidence
            .iter()
            .filter_map(|path| Some((path, evidence_key(path)?)))
        {
            let Some(stored) = input.records.get(&key) else {
                continue;
            };
            if !acting {
                report.notes.push(format!(
                    "health: would delete {name}: its fix {} ended ({why_not})",
                    item.name
                ));
                continue;
            }
            match seams.delete(&key, &stored.version) {
                Ok(()) => report.notes.push(format!(
                    "health: deleted {name}: its fix {} ended",
                    item.name
                )),
                Err(WriteError::Lost(_)) => {}
                Err(WriteError::Remote(error)) => {
                    report.notes.push(format!(
                        "health: {name} was not deleted ({error}); the next pass deletes it"
                    ));
                    return;
                }
            }
        }
    }
}

/// The seconds since the Unix epoch an evidence record's body says it was made (`created`);
/// `None` for a record without one, which ranks as the oldest but is never age-expired.
fn evidence_created(body: &str) -> Option<u64> {
    let table: toml::Table = body.parse().ok()?;
    u64::try_from(table.get("created")?.as_integer()?).ok()
}

/// The sweep of evidence records no fix item needs: with self-healing on and the fix queue's
/// record read, every `hosted/evidence-<run id>` that no item that has not ended (open, claimed
/// or exhausted) names is deleted at the version read when it is older than
/// [`EVIDENCE_MAX_AGE_SECS`](crate::evidence::EVIDENCE_MAX_AGE_SECS), or when it is not among the
/// newest [`EVIDENCE_KEPT`](crate::evidence::EVIDENCE_KEPT) evidence records (live ones count in
/// that ranking but are never deleted). A record without a `created` time (written by an older
/// binary) is ranked the oldest, so the count cap removes it first, but it is never deleted for
/// its age. The records of ended items are left to [`release_settled`]. With no queue record, or one that
/// cannot be read, nothing is deleted, as what is live is not known. Without `acting`, it only
/// says what it would do.
fn sweep_evidence(
    seams: &mut dyn HealthSeams,
    input: &SeamInput,
    ended: &Ended,
    acting: bool,
    why_not: &str,
    report: &mut SeamReport,
) {
    use crate::evidence::{EVIDENCE_KEPT, EVIDENCE_MAX_AGE_SECS};
    // An unreadable queue was noted by the release; with no queue there is nothing to note.
    let Some((queue, Ok(ended))) = ended else {
        return;
    };
    let Some(queue_record) = input.records.get(&RecordKey::Queue(queue.clone())) else {
        return;
    };
    let Some(live) = seams.live_evidence(queue, &queue_record.body) else {
        report.notes.push(format!(
            "health: the queue {queue} could not be read for the evidence sweep; no evidence is deleted this pass"
        ));
        return;
    };
    let settled: BTreeSet<&str> = ended
        .iter()
        .flat_map(|item| item.evidence.iter().map(String::as_str))
        .collect();
    // Newest first; a record with no time is ranked the oldest, so the cap removes it first.
    let mut all: Vec<(Option<u64>, String, &RecordKey, &str)> = input
        .records
        .iter()
        .filter_map(|(key, stored)| {
            let RecordKey::Hosted(name) = key else {
                return None;
            };
            name.starts_with(crate::evidence::EVIDENCE_PREFIX).then(|| {
                (
                    evidence_created(&stored.body),
                    format!("hosted/{name}"),
                    key,
                    stored.version.as_str(),
                )
            })
        })
        .collect();
    all.sort_by(|a, b| (b.0, &b.1).cmp(&(a.0, &a.1)));
    let mut doomed: Vec<(&str, &RecordKey, &str, String)> = Vec::new();
    for (rank, (created, path, key, version)) in all.iter().enumerate() {
        if live.contains(path) || settled.contains(path.as_str()) {
            continue;
        }
        // A record with no time (written by an older binary) is never age-expired.
        let old = created
            .is_some_and(|created| input.now.saturating_sub(created) > EVIDENCE_MAX_AGE_SECS);
        let why = if old {
            "older than the limit".to_string()
        } else if rank >= EVIDENCE_KEPT {
            format!("beyond the newest {EVIDENCE_KEPT}")
        } else {
            continue;
        };
        doomed.push((path, key, version, why));
    }
    doomed.sort_by(|a, b| a.0.cmp(b.0));
    for (path, key, version, why) in doomed {
        if !acting {
            report
                .notes
                .push(format!("health: would delete {path}: {why} ({why_not})"));
            continue;
        }
        match seams.delete(key, version) {
            Ok(()) => report.notes.push(format!("health: deleted {path}: {why}")),
            Err(WriteError::Lost(_)) => {}
            Err(WriteError::Remote(error)) => {
                report.notes.push(format!(
                    "health: {path} was not deleted ({error}); the next pass deletes it"
                ));
                return;
            }
        }
    }
}

/// Whether a lane record's `table` names its task as a leaf worked ahead of its parent.
fn works_ahead(table: &toml::Table) -> bool {
    table
        .get("work_ahead")
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

/// The released body of the work-ahead record `claim`: its leaf, parent and edge kept, with no
/// lane, run or engine, so any lane may work the leaf again.
fn released_work_ahead(claim: &HostedClaim) -> Option<String> {
    let mut table = claim.table.clone();
    for key in ["engine", "lane", "runs_on", "run"] {
        table.remove(key);
    }
    toml::to_string(&table).ok()
}

/// What the give-backs of work-ahead records and queue items share with the rest of the step.
struct AheadPass<'a> {
    view: &'a mut dyn FnMut(u64, &mut bool) -> RunAnswer,
    rate_limited: &'a mut bool,
    live_engines: &'a mut BTreeSet<String>,
    held_runs: &'a mut BTreeSet<String>,
    acting: bool,
    why_not: &'a str,
}

/// Gives back the work-ahead record of each dead hosted job: a record whose run `run_view`
/// says completed (at its attempt or a later one) is rewritten with no lane, run or engine, and
/// the job's lane ref (naming the leaf as worked ahead) is deleted, each at the version read,
/// in one cede. No task record is read or written, so the top-level task's record and owner are
/// untouched. A live run leaves the record; a record with no run or an unknown run is left (and
/// noted) for a person; a dead job's lane ref that is gone or names something else leaves only
/// the record to rewrite, which one swap does. Answers whether the
/// remote refused or could not be reached, which ends the step.
fn give_back_work_ahead(
    seams: &mut dyn HealthSeams,
    input: &SeamInput,
    pass: &mut AheadPass,
    report: &mut SeamReport,
) -> bool {
    let mut dead = Vec::new();
    for claim in hosted_work_ahead(input.records) {
        let Some(run) = claim.run.clone() else {
            report.notes.push(format!(
                "health: the work-ahead record of {} held by {} names no hosted run: left for a person",
                claim.task, claim.engine
            ));
            continue;
        };
        let answer = match run.run_id.parse::<u64>() {
            Ok(id) => (pass.view)(id, pass.rate_limited),
            Err(_) => RunAnswer::Unknown(format!("{} is not a run id", run.run_id)),
        };
        match answer {
            RunAnswer::Completed { attempt, .. } if attempt >= run.attempt => {
                dead.push((claim, run));
            }
            RunAnswer::Live => {
                pass.live_engines.insert(claim.engine.to_string());
                pass.held_runs.insert(run.run_id.clone());
            }
            RunAnswer::Completed { .. } | RunAnswer::NotFound(_) | RunAnswer::Unknown(_) => {
                pass.held_runs.insert(run.run_id.clone());
            }
        }
    }
    if dead.is_empty() {
        return false;
    }
    let lane_key = |claim: &HostedClaim| RecordKey::Lane {
        engine: claim.engine.clone(),
        lane: claim.lane.clone(),
    };
    let missing: Vec<RecordKey> = dead
        .iter()
        .map(|(claim, _)| lane_key(claim))
        .filter(|key| !input.records.contains_key(key))
        .collect();
    let lanes = if missing.is_empty() {
        Records::new()
    } else {
        match seams.read_fresh(&missing) {
            Ok(lanes) => lanes,
            Err(error) => {
                report.notes.push(format!(
                    "health: the shared state could not be read ({error}); every work-ahead record stays"
                ));
                return true;
            }
        }
    };
    for (claim, run) in dead {
        let key = lane_key(&claim);
        let names_leaf = |stored: &crate::dispatch::Stored| {
            stored
                .body
                .parse::<toml::Table>()
                .ok()
                .is_some_and(|table| {
                    str_field(&table, "task") == Some(claim.task) && works_ahead(&table)
                })
        };
        let lane = input
            .records
            .get(&key)
            .or_else(|| lanes.get(&key))
            .filter(|stored| names_leaf(stored));
        let line = format!(
            "work-ahead record of {} of {} (run {} attempt {})",
            claim.task, claim.engine, run.run_id, run.attempt
        );
        if !pass.acting {
            report
                .notes
                .push(format!("health: would give back {line} ({})", pass.why_not));
            continue;
        }
        let Some(body) = released_work_ahead(&claim) else {
            pass.held_runs.insert(run.run_id.clone());
            report.notes.push(format!(
                "health: the released work-ahead record of {} cannot be written: left",
                claim.task
            ));
            continue;
        };
        let record_key = RecordKey::WorkAhead(claim.task.to_string());
        let Some(lane) = lane else {
            // The dead job's lane ref is gone already (or names something else): no lane is left
            // to delete, so the record alone is rewritten, at the version read. Any engine may
            // write a work-ahead record; only a lane ref of another engine needs the cede.
            match seams.rewrite(&record_key, claim.version, &body) {
                Ok(()) => {
                    report.gave_back.push(line);
                    if let Ok(id) = run.run_id.parse::<u64>() {
                        report.keep_firings.remove(&id);
                    }
                }
                Err(WriteError::Lost(error)) => {
                    pass.held_runs.insert(run.run_id.clone());
                    report.notes.push(format!(
                        "health: the work-ahead record of {} changed since it was read ({error}): left for the next pass",
                        claim.task
                    ));
                }
                Err(WriteError::Remote(error)) => {
                    report.notes.push(format!(
                        "health: the shared state refused or could not be reached ({error}); every claim still held stays"
                    ));
                    return true;
                }
            }
            continue;
        };
        let writes = vec![
            CedeWrite {
                key: record_key,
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
                if let Ok(id) = run.run_id.parse::<u64>() {
                    report.keep_firings.remove(&id);
                }
            }
            Err(WriteError::Lost(error)) => {
                pass.held_runs.insert(run.run_id.clone());
                report.notes.push(format!(
                    "health: the work-ahead record of {} changed since it was read ({error}): left for the next pass",
                    claim.task
                ));
            }
            Err(WriteError::Remote(error)) => {
                report.notes.push(format!(
                    "health: the shared state refused or could not be reached ({error}); every claim still held stays"
                ));
                return true;
            }
        }
    }
    false
}

/// A fix-queue item of the read claimed by a hosted engine under a recorded run.
struct HostedItem {
    queue: String,
    seq: u64,
    holder: EngineId,
    run: HostedRun,
}

/// The items of every queue record of the read (`queue/<name>`) that are claimed, held by a
/// `hosted-` engine and name the hosted run that took them, by queue then `seq`. An item held by
/// a person's machine, or with no run, is never one; a record that does not parse has none.
fn hosted_items(records: &Records) -> Vec<HostedItem> {
    let mut items = Vec::new();
    for (key, stored) in records {
        let RecordKey::Queue(queue) = key else {
            continue;
        };
        let Ok(table) = stored.body.parse::<toml::Table>() else {
            continue;
        };
        let Some(entries) = table.get("items").and_then(|items| items.as_array()) else {
            continue;
        };
        for entry in entries.iter().filter_map(|entry| entry.as_table()) {
            let Some(holder) = str_field(entry, "holder").and_then(|id| EngineId::new(id).ok())
            else {
                continue;
            };
            if !holder.is_hosted() {
                continue;
            }
            let Some(run) = entry
                .get("run")
                .cloned()
                .and_then(|run| run.try_into::<HostedRun>().ok())
            else {
                continue;
            };
            let Some(item) = entry.get("item").and_then(|item| item.as_table()) else {
                continue;
            };
            if str_field(item, "state") != Some("claimed") {
                continue;
            }
            let Some(seq) = item
                .get("seq")
                .and_then(|seq| seq.as_integer())
                .and_then(|seq| u64::try_from(seq).ok())
            else {
                continue;
            };
            items.push(HostedItem {
                queue: queue.clone(),
                seq,
                holder,
                run,
            });
        }
    }
    items.sort_by(|a, b| (&a.queue, a.seq).cmp(&(&b.queue, b.seq)));
    items
}

/// Gives back each queue item claimed by a dead hosted job: an item whose recorded run
/// `run_view` says completed (at its attempt or a later one) is given back with one try used
/// ([`HealthSeams::give_back_item`]), its class word (`cancelled` with a cancel record of the
/// run, `job-time-limit` when the run timed out, else `runner-lost`) as the failure's reason. A
/// live run, an unknown answer or an earlier attempt leaves the item; an item held by a person's
/// machine, or with no run, is never judged. A give-back the queue refuses is noted and the rest
/// wait for the next pass. Answers nothing: a queue writer that fails ends only this part.
fn give_back_items(
    seams: &mut dyn HealthSeams,
    input: &SeamInput,
    pass: &mut AheadPass,
    report: &mut SeamReport,
) {
    for item in hosted_items(input.records) {
        let run = &item.run;
        let answer = match run.run_id.parse::<u64>() {
            Ok(id) => (pass.view)(id, pass.rate_limited),
            Err(_) => RunAnswer::Unknown(format!("{} is not a run id", run.run_id)),
        };
        let timed_out = match answer {
            RunAnswer::Completed { attempt, timed_out } if attempt >= run.attempt => timed_out,
            RunAnswer::Live => {
                pass.live_engines.insert(item.holder.to_string());
                pass.held_runs.insert(run.run_id.clone());
                continue;
            }
            RunAnswer::Completed { .. } | RunAnswer::NotFound(_) | RunAnswer::Unknown(_) => {
                pass.held_runs.insert(run.run_id.clone());
                continue;
            }
        };
        let class = if input
            .records
            .contains_key(&RecordKey::Hosted(format!("{CANCEL_PREFIX}{}", run.run_id)))
        {
            EndClass::Cancelled
        } else if timed_out {
            EndClass::JobTimeLimit
        } else {
            EndClass::RunnerLost
        };
        let word = class_word(class);
        // Under self-healing's retries a lost runner or a cancelled job uses no try.
        let tries = match class {
            EndClass::JobTimeLimit => "one try used",
            _ => "one try used unless self-healing retries are on",
        };
        let line = format!(
            "fix item {}#{} of {} (run {} attempt {}): {word}, {tries}",
            item.queue, item.seq, item.holder, run.run_id, run.attempt
        );
        if !pass.acting {
            report
                .notes
                .push(format!("health: would give back {line} ({})", pass.why_not));
            continue;
        }
        let why = format!(
            "{word}: hosted run {} ended with the item still claimed",
            run.run_id
        );
        match seams.give_back_item(
            &item.queue,
            item.seq,
            item.holder.as_str(),
            &run.run_id,
            &why,
        ) {
            Ok(true) => report.gave_back.push(line),
            Ok(false) => report.notes.push(format!(
                "health: fix item {}#{} changed since it was read: left for the next pass",
                item.queue, item.seq
            )),
            Err(error) => {
                pass.held_runs.insert(run.run_id.clone());
                report.notes.push(format!(
                    "health: fix item {}#{} could not be given back ({error}); every item still claimed stays for the next pass",
                    item.queue, item.seq
                ));
                return;
            }
        }
    }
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
    // Stops are filed only by a pass that acts, with self-healing on and a sink to file through.
    let healing = acting && input.settings.self_healing.enabled && seams.files_stops();
    let mut filings = Filings::default();
    let mut report = SeamReport::default();
    let previous_record = input
        .records
        .get(&RecordKey::Hosted(PASS_RECORD.into()))
        .and_then(|stored| PassRecord::parse(&stored.body));
    let previous_locks = previous_record
        .as_ref()
        .map(|record| record.locks_seen.clone())
        .unwrap_or_default();
    let previous_seen = previous_record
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
            let today = format!(
                "health: task {} held by {} names no hosted run: left for a person",
                claim.task, claim.engine
            );
            let stop = (claim.task, None, HealthStop::NoRun);
            filings.left_for_a_person((healing, false), seams, &mut report, stop, today);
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
            // The claim is held and the run's end is not known: its firing record stays, so the
            // pass that learns the run was cut at the limit files the trigger's own facts.
            if at_time_limit(&*seams, input, (healing, true), &run.run_id)
                && let Ok(id) = run.run_id.parse::<u64>()
            {
                report.keep_firings.insert(id);
            }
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
                let today = format!(
                    "health: unknown: task {} held by {} for run {} ({error}): never given back on an unknown answer; a person decides",
                    claim.task, claim.engine, run.run_id
                );
                let stop = (
                    claim.task,
                    Some(run.run_id.as_str()),
                    HealthStop::UnknownRun,
                );
                filings.left_for_a_person((healing, false), seams, &mut report, stop, today);
            }
        }
    }
    report.claims_seen = Some(seen);

    // The lane refs of the dead claims the pass's read does not have.
    let lane_key = |claim: &HostedClaim| RecordKey::Lane {
        engine: claim.engine.clone(),
        lane: claim.lane.clone(),
    };
    // The firing record of a run cut at the job time limit is what makes this pass file the facts
    // of the trigger's own filing: it stays until its claim is given back, so a later pass files
    // the same stop and folds into the same item.
    for (_, run, timed_out) in &dead {
        if at_time_limit(&*seams, input, (healing, *timed_out), &run.run_id)
            && let Ok(id) = run.run_id.parse::<u64>()
        {
            report.keep_firings.insert(id);
        }
    }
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
        let cancel_recorded = input
            .records
            .contains_key(&RecordKey::Hosted(format!("{CANCEL_PREFIX}{}", run.run_id)));
        // A trigger run cut at the job time limit is filed as the one stop the trigger's own
        // filing makes, whichever of the two comes first; the claim's task stays in the item.
        let at_limit = at_time_limit(&*seams, input, (healing, timed_out), &run.run_id);
        let key = lane_key(&claim);
        let Some(lane) = input.records.get(&key).or_else(|| lanes.get(&key)) else {
            held_runs.insert(run.run_id.clone());
            let today = format!(
                "health: task {} is held by {} whose lane ref is gone: a retained claim, left for a person",
                claim.task, claim.engine
            );
            let stop = (
                claim.task,
                Some(run.run_id.as_str()),
                HealthStop::LaneRefGone,
            );
            filings.left_for_a_person((healing, at_limit), seams, &mut report, stop, today);
            continue;
        };
        let names_task = lane.body.parse::<toml::Table>().ok().is_some_and(|table| {
            str_field(&table, "task") == Some(claim.task) && !works_ahead(&table)
        });
        if !names_task {
            held_runs.insert(run.run_id.clone());
            let today = format!(
                "health: task {} is held by {} whose lane ref names another task: left for a person",
                claim.task, claim.engine
            );
            let stop = (
                claim.task,
                Some(run.run_id.as_str()),
                HealthStop::LaneRefOther,
            );
            filings.left_for_a_person((healing, at_limit), seams, &mut report, stop, today);
            continue;
        }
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
            reset: UsageReset::Named,
        };
        let prev = note_of(&claim.table);
        let tree = seams
            .tree(claim.task)
            .or_else(|| prev.as_ref().map(|prev| prev.tree.clone()))
            .unwrap_or_default();
        let written = note::after(prev.as_ref(), end, &tree);
        let halted = note::reached(
            &written,
            timing.max_attempts,
            timing.max_limit_ends,
            timing.max_give_backs,
        );
        // With self-healing on, the stop is filed before the cede, which then writes the kept
        // halted record held by the item: a crash between the two leaves the claim, and the next
        // pass folds into the same item and cedes.
        let filed = if healing && halted {
            let facts = if at_limit {
                time_limit_facts(claim.task, &run.run_id, HealthStop::AttemptsReached)
            } else {
                health_facts(
                    claim.task,
                    Some(&run.run_id),
                    HealthStop::AttemptsReached,
                    class_word(written.class),
                )
            };
            filings.file(seams, &facts, claim.task, &mut report.notes)
        } else {
            None
        };
        if at_limit && halted && filed.is_none() {
            // The stop is not filed: the claim stays, with the firing record, so the next pass
            // files the same stop and folds into the item of the trigger's filing.
            held_runs.insert(run.run_id.clone());
            continue;
        }
        let written = match &filed {
            Some(filed) => held_by_item(written, &filed.item),
            None => written,
        };
        let line = format!(
            "task {} of {} (run {} attempt {}): {}, attempt {} of {}{}",
            claim.task,
            claim.engine,
            run.run_id,
            run.attempt,
            class_word(class),
            written.attempts,
            timing.max_attempts,
            match &filed {
                Some(filed) => format!(", halted, fix queued: {}", filed.item),
                None if halted => ", halted for a person".to_string(),
                None => String::new(),
            }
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
                // The claim is released: its firing record has nothing left to fold into.
                if let Ok(id) = run.run_id.parse::<u64>() {
                    report.keep_firings.remove(&id);
                }
                // The cede that keeps the record halted is made once, so its halt fires the
                // project's triggers once, self-healing on or off. A crash before this fires
                // nothing for it; a failure is noted.
                if halted {
                    let facts = health_facts(
                        claim.task,
                        Some(&run.run_id),
                        HealthStop::AttemptsReached,
                        class_word(written.class),
                    );
                    fire_noted(
                        &mut |facts| seams.fire_stop_triggers(facts),
                        &facts,
                        "health",
                        &format!("halted task {}", claim.task),
                        &mut report.notes,
                    );
                }
                // A record held by a filed item has no inbox item, unless only a person can
                // answer its stop.
                if halted && filed.is_none_or(|filed| filed.person) {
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

    // The work-ahead records of dead hosted jobs: each is given back with its lane ref in one
    // cede, touching no task record.
    if !remote_error {
        let mut ahead = AheadPass {
            view: &mut view,
            rate_limited: &mut rate_limited,
            live_engines: &mut live_engines,
            held_runs: &mut held_runs,
            acting,
            why_not,
        };
        remote_error = give_back_work_ahead(seams, input, &mut ahead, &mut report);
        // The queue items of dead hosted jobs: each is given back with one try used.
        if !remote_error {
            give_back_items(seams, input, &mut ahead, &mut report);
            // The retry sweep, once a pass and never under `--report`; it answers nothing and
            // ends only its own part.
            if acting {
                match seams.retry_sweep(input.now) {
                    Ok(lines) => report.notes.extend(lines),
                    Err(error) => report
                        .notes
                        .push(format!("health: the retry sweep failed ({error})")),
                }
            }
        }
    }

    // The needs-you items, after the cedes: of the tasks halted now and of every kept halted
    // record of the read, each written once.
    // With self-healing on, a kept halted record is held by a fix-queue item instead: one held
    // by none yet is filed and marked at the version read, and only a stop a person must answer
    // keeps its inbox item.
    let ended = read_ended(seams, input);
    let ended_names: BTreeSet<&str> = match &ended {
        Some((_, Ok(items))) => items.iter().map(|item| item.name.as_str()).collect(),
        _ => BTreeSet::new(),
    };
    let mut kept: Vec<(String, HostedNote)> = Vec::new();
    for record in halted_records(
        input.records,
        timing.max_attempts,
        timing.max_limit_ends,
        timing.max_give_backs,
    ) {
        if !healing || remote_error {
            kept.push((record.task, record.note));
            continue;
        }
        let facts = health_facts(
            &record.task,
            None,
            HealthStop::AttemptsReached,
            class_word(record.note.class),
        );
        // A record held already has its item (released by `release_settled` once it ends). Its
        // inbox item, if only a person can answer its stop, is delivered every pass (a delivery
        // that failed is made by the next), unless its item ended this pass and it is released.
        if let Some(by) = &record.note.held_by {
            if seams.person_must_act(&facts) && !ended_names.contains(by.as_str()) {
                kept.push((record.task, record.note));
            }
            continue;
        }
        let Some(filed) = filings.file(seams, &facts, &record.task, &mut report.notes) else {
            kept.push((record.task, record.note));
            continue;
        };
        let held = held_by_item(record.note.clone(), &filed.item);
        let Some(body) = with_note(&record.table, &held) else {
            report.notes.push(format!(
                "health: the held record of halted task {} cannot be written: left",
                record.task
            ));
            continue;
        };
        let key = RecordKey::Task(record.task.clone());
        match seams.rewrite(&key, &record.version, &body) {
            Ok(()) => report.notes.push(format!(
                "health: halted task {} is held by {}",
                record.task, filed.item
            )),
            Err(WriteError::Lost(error)) => {
                report.notes.push(format!(
                    "health: halted task {} changed since it was read ({error}): left for the next pass",
                    record.task
                ));
                continue;
            }
            Err(WriteError::Remote(error)) => {
                report.notes.push(format!(
                    "health: the shared state refused or could not be reached ({error}); halted task {} is marked by the next pass",
                    record.task
                ));
                remote_error = true;
                continue;
            }
        }
        if filed.person {
            kept.push((record.task, held));
        }
    }
    if !remote_error {
        release_settled(seams, input, &ended, acting, why_not, &mut report);
        sweep_evidence(seams, input, &ended, acting, why_not, &mut report);
    }
    let mut items: BTreeMap<String, (String, HostedNote)> = BTreeMap::new();
    for (task, note) in kept.into_iter().chain(halted_now) {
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
    // Every listed lock is aged from the first pass that saw it (this pass's clock when none did),
    // even when the runs listing is missing, so a rate-limited pass still records the sightings.
    let mut aged_out: Vec<(String, LockRecord)> = Vec::new();
    match seams.listed_locks() {
        Ok(listed) => {
            let mut sightings = Vec::new();
            for (name, record) in listed {
                let holder = record.holder.as_str().to_string();
                let first = previous_locks
                    .iter()
                    .find(|entry| {
                        entry.name == name
                            && entry.holder == holder
                            && entry.taken_at == record.taken_at
                    })
                    .map_or(input.now, |entry| entry.at);
                sightings.push(LockSeen {
                    name: name.clone(),
                    holder,
                    taken_at: record.taken_at,
                    at: first,
                });
                if record.expired(first, input.now) {
                    aged_out.push((name, record));
                }
            }
            // Nothing listed and nothing recorded: leave the record's list alone.
            if !(sightings.is_empty() && previous_locks.is_empty()) {
                report.locks_seen = Some(sightings);
            }
        }
        Err(error) => report
            .notes
            .push(format!("health: the locks could not be listed ({error})")),
    }
    let Some(runs) = input.runs else {
        return report;
    };
    let mut expired = match seams.expired_locks() {
        Ok(expired) => expired,
        Err(error) => {
            report
                .notes
                .push(format!("health: the locks could not be read ({error})"));
            return report;
        }
    };
    for (name, record) in aged_out {
        if !expired.iter().any(|(known, _)| *known == name) {
            expired.push((name, record));
        }
    }
    for (name, seen_lock) in expired {
        let holder = seen_lock.holder.as_str();
        if !seen_lock.holder.is_hosted() || live_engines.contains(holder) {
            continue;
        }
        // The dispatcher runs one pass at a time, so an earlier pass's lock is dead; a slot's
        // engine is live while a listed run of its slot is not completed, or while the listing of
        // its kind is cut short of the oldest run that can still be live (its run may be older
        // than every listed one); any other hosted engine cannot be judged here.
        let live = if holder == DISPATCHER_ENGINE || holder == input.engine {
            false
        } else if let Some((kind, slot)) = slot_of(holder) {
            let name = run_name(kind, slot);
            runs.iter()
                .any(|run| run.name == name && run.status != "completed")
                || !crate::dispatch::listing_covers(runs, kind, input.now, input.settings)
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
