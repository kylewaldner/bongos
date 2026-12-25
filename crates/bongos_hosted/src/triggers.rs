//! Triggers under hosted dispatch: the sweep of the dispatcher pass and the trigger job.
//!
//! Only the dispatcher pass sweeps triggers; a lane job does not. In the pass, [`HostedTriggers`]
//! (the pass's triggers seam) asks a [`TriggerSweep`] which triggers are due and for each:
//!
//! 1. A `dispatcher` action is a no-op: it asks lanes to start, which the pass does anyway.
//! 2. The remote mark (`trigger/<name>`) is claimed by a swap ([`TriggerEffects::claim_mark`]);
//!    the pass whose swap lost does nothing, so a due time fires once. A push trigger's mark
//!    holds the branch tip last fired for and is claimed by [`TriggerEffects::claim_tip`]: the
//!    first tip seen is only recorded, a tip the mark holds fires nothing, and a new tip fires
//!    once, for the pass whose swap moved it.
//! 3. A `push` action is written to the remote queue at once.
//! 4. A `workflow` action cannot run in the pass: the pass writes `hosted/firing-<id>` (the
//!    trigger's name and inputs) and the plan starts one job of the trigger kind with the input
//!    `firing=<id>`.
//! 5. A `record` action (a condition that is false now) only moves the mark to its tip, so the
//!    condition fires once it is true again.
//!
//! The sweep is shown the pass's time and the lane runs it listed ([`SweepInput`]), for the
//! triggers on a run's end, and the pass's own trigger runs (those that claimed a firing record),
//! for a failed one to be filed as a stop.
//!
//! The firing record is written in the same swap that claims the mark, so a crash or a failed
//! write leaves both or neither: a swap that fails moves no mark, and the next pass fires the due
//! time or the tip again. A `push` action's item is pushed after the mark is claimed, so a push
//! that fails loses that firing; the pass record names it. A dispatch call that fails leaves the
//! record unclaimed, and the next pass dispatches it again.
//!
//! The job ([`run_firing`]) claims the record by a swap, so one job wins, and then fires the
//! trigger once before its lane loop. A job that claimed the record and died is not fired again:
//! the record stays claimed. The pass deletes a claimed record once the run that claimed it is not
//! live, and names it in the pass record.

use std::collections::{BTreeMap, BTreeSet};

use bongos_project_repo_model::authority::RecordKey;
use serde::{Deserialize, Serialize};

use crate::dispatch::{
    FIRING_PREFIX, PassSeams, PassStore, PassWrite, Records, SeamInput, SeamReport,
};

/// What a due trigger does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TriggerAction {
    /// Pushes an item with `fields` onto the remote queue `queue`.
    QueuePush {
        queue: String,
        fields: BTreeMap<String, String>,
    },
    /// Runs a workflow, in a job of the trigger kind; `inputs` go to the firing record.
    Workflow { inputs: BTreeMap<String, String> },
    /// Asks the lanes to start: nothing to do in the pass.
    Dispatcher,
    /// Only moves the mark to the due trigger's tip and fires nothing: a condition that is false
    /// now is recorded so it fires when it turns true again.
    Record,
}

/// One trigger the sweep found due.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DueTrigger {
    pub name: String,
    /// The due time, in unix seconds; for a push trigger, the time of the sweep.
    pub due: u64,
    /// The branch tip a push trigger fired for; `None` for a timer. The mark of a trigger with a
    /// tip is claimed by tip, not by due time.
    pub tip: Option<String>,
    pub action: TriggerAction,
}

/// What a sweep is shown of the pass.
#[derive(Clone, Copy, Debug)]
pub struct SweepInput<'a> {
    /// The time of the pass, in unix seconds.
    pub now: u64,
    /// The runs of the lane workflows the pass listed; `None` when a listing was cut short.
    pub runs: Option<&'a [bongos_forge::RunInfo]>,
    /// The pass's own trigger runs, by run id with the trigger each ran for: the runs that claimed
    /// a firing record, less those a task claim names (the give-back files their stops).
    pub own_runs: &'a BTreeMap<u64, String>,
    /// The trigger runs a task claim names (today's exclusion from `own_runs`), each with its
    /// trigger and task: only a time limit of one is filed, since the give-back files the rest.
    pub claimed_runs: &'a BTreeMap<u64, ClaimedTriggerRun>,
}

/// A trigger run a task claim names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimedTriggerRun {
    pub trigger: String,
    pub task: String,
}

/// The firing runs of `records` that a task claim names ([`SweepInput::claimed_runs`]).
pub fn claimed_trigger_runs(records: &Records) -> BTreeMap<u64, ClaimedTriggerRun> {
    let tasks = crate::health::claimed_run_tasks(records);
    records
        .iter()
        .filter_map(|(key, stored)| {
            let RecordKey::Hosted(name) = key else {
                return None;
            };
            name.strip_prefix(FIRING_PREFIX)?;
            let record = FiringRecord::parse(&stored.body)?;
            let claim = record.claimed?;
            let task = tasks.get(&claim.run_id)?.clone();
            Some((
                claim.run_id.parse::<u64>().ok()?,
                ClaimedTriggerRun {
                    trigger: record.trigger,
                    task,
                },
            ))
        })
        .collect()
}

/// The pass's own trigger runs of `records` ([`SweepInput::own_runs`]).
pub fn own_trigger_runs(records: &Records) -> BTreeMap<u64, String> {
    let claimed = crate::health::claimed_run_ids(records);
    records
        .iter()
        .filter_map(|(key, stored)| {
            let RecordKey::Hosted(name) = key else {
                return None;
            };
            name.strip_prefix(FIRING_PREFIX)?;
            let record = FiringRecord::parse(&stored.body)?;
            let claim = record.claimed?;
            if claimed.contains(&claim.run_id) {
                return None;
            }
            Some((claim.run_id.parse::<u64>().ok()?, record.trigger))
        })
        .collect()
}

/// The sweep: which triggers are due at `now`, over the project's declarations at the fetched
/// commit. It holds no state of its own about what fired: the remote mark decides that.
pub trait TriggerSweep {
    fn due(&mut self, now: u64) -> Result<Vec<DueTrigger>, String>;
    /// Which triggers are due in the pass `input` shows; a sweep that reads nothing but the time
    /// answers as [`TriggerSweep::due`].
    fn due_in(&mut self, input: &SweepInput) -> Result<Vec<DueTrigger>, String> {
        self.due(input.now)
    }
    /// The runs whose stop could not be filed in the last [`TriggerSweep::due_in`]: their firing
    /// records stay, so the next pass files them again.
    fn unfiled_runs(&self) -> BTreeSet<u64> {
        BTreeSet::new()
    }
}

/// The remote writes of a firing. A claim writes `firing` (the firing's record, when it has one)
/// in the same swap as the mark, and only when the swap claims the firing; a claim that fails
/// writes neither.
pub trait TriggerEffects {
    /// Swaps the mark of `trigger` to `due`; `true` when this swap won, `false` when the due time
    /// was marked already.
    fn claim_mark(&self, trigger: &str, due: u64, firing: Vec<PassWrite>) -> Result<bool, String>;
    /// Swaps the mark of push trigger `trigger` to `tip`; what the swap came to.
    fn claim_tip(
        &self,
        trigger: &str,
        tip: &str,
        firing: Vec<PassWrite>,
    ) -> Result<TipClaim, String>;
    /// Pushes an item with `fields` onto the remote queue `queue`, for `trigger`.
    fn push_queue(
        &self,
        trigger: &str,
        queue: &str,
        fields: &BTreeMap<String, String>,
    ) -> Result<(), String>;
}

/// What a swap of a push trigger's mark came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TipClaim {
    /// The mark held no tip: the swap recorded this one and nothing fires.
    Recorded,
    /// The swap moved the mark from another tip: this pass fires.
    Moved,
    /// The mark holds this tip already, or an engine's unsettled claim of it: nothing fires.
    Unchanged,
}

/// The job that claimed a firing record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FiringClaim {
    pub engine: String,
    /// The id of the hosted run of the job (`BONGOS_HOSTED_RUN_ID`).
    pub run_id: String,
}

/// The body of `hosted/firing-<id>`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FiringRecord {
    pub trigger: String,
    /// The due time the pass fired for, in unix seconds.
    pub due: u64,
    #[serde(default)]
    pub inputs: BTreeMap<String, String>,
    /// Set by the job that claimed the record; absent while no job has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed: Option<FiringClaim>,
}

impl FiringRecord {
    pub fn parse(body: &str) -> Option<FiringRecord> {
        toml::from_str(body).ok()
    }

    pub fn to_toml_string(&self) -> String {
        toml::to_string(self).unwrap_or_default()
    }
}

/// The id of the firing of `trigger` for the due time `due`.
pub fn firing_id(trigger: &str, due: u64) -> String {
    format!("{trigger}-{due}")
}

/// The record key of firing `id`.
pub fn firing_key(id: &str) -> RecordKey {
    RecordKey::Hosted(format!("{FIRING_PREFIX}{id}"))
}

/// The pass's triggers seam.
pub struct HostedTriggers<'a> {
    pub sweep: &'a mut dyn TriggerSweep,
    pub effects: &'a dyn TriggerEffects,
}

impl PassSeams for HostedTriggers<'_> {
    fn triggers(&mut self, input: &SeamInput) -> SeamReport {
        let mut report = SeamReport::default();
        if input.report_only {
            report
                .notes
                .push("triggers: not swept with --report".to_string());
            return report;
        }
        let own_runs = own_trigger_runs(input.records);
        let claimed_runs = claimed_trigger_runs(input.records);
        let swept = self.sweep.due_in(&SweepInput {
            now: input.now,
            runs: input.runs,
            own_runs: &own_runs,
            claimed_runs: &claimed_runs,
        });
        // A run whose stop failed to file keeps its firing record, so the next pass files it.
        report.keep_firings = self.sweep.unfiled_runs();
        let due = match swept {
            Ok(due) => due,
            Err(error) => {
                report
                    .notes
                    .push(format!("triggers: the sweep failed: {error}"));
                return report;
            }
        };
        for trigger in due {
            self.fire(&trigger, &mut report);
        }
        report
    }
}

impl HostedTriggers<'_> {
    fn fire(&self, trigger: &DueTrigger, report: &mut SeamReport) {
        if trigger.action == TriggerAction::Dispatcher {
            return;
        }
        let id = firing_id(&trigger.name, trigger.due);
        // A workflow's firing record goes in the swap that claims the mark.
        let firing = match &trigger.action {
            TriggerAction::Workflow { inputs } => vec![PassWrite {
                key: firing_key(&id),
                expected: None,
                body: FiringRecord {
                    trigger: trigger.name.clone(),
                    due: trigger.due,
                    inputs: inputs.clone(),
                    claimed: None,
                }
                .to_toml_string(),
            }],
            TriggerAction::QueuePush { .. } | TriggerAction::Dispatcher | TriggerAction::Record => {
                Vec::new()
            }
        };
        let claimed = match &trigger.tip {
            Some(tip) => self
                .effects
                .claim_tip(&trigger.name, tip, firing)
                .map(|claim| claim == TipClaim::Moved),
            None => self.effects.claim_mark(&trigger.name, trigger.due, firing),
        };
        match claimed {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                report.notes.push(format!(
                    "trigger {}: its mark could not be claimed, so nothing was written and the \
                     next pass tries again: {error}",
                    trigger.name
                ));
                return;
            }
        }
        match &trigger.action {
            TriggerAction::QueuePush { queue, fields } => {
                if let Err(error) = self.effects.push_queue(&trigger.name, queue, fields) {
                    report.firings_lost.push(id);
                    report.notes.push(format!(
                        "trigger {}: the push to {queue} failed after its mark was claimed: {error}",
                        trigger.name
                    ));
                }
            }
            TriggerAction::Workflow { .. } => report.firings.push(id),
            TriggerAction::Dispatcher | TriggerAction::Record => {}
        }
    }
}

/// Why a job did not claim its firing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotClaimed {
    /// No such record: it was deleted, or never written.
    Gone,
    /// Another job claimed it, now or before (a job that died after claiming is not replaced).
    ClaimedElsewhere,
    /// The swap failed for another reason (the remote): the record stays unclaimed, nothing is
    /// fired, and the next pass starts another job. The text says what the remote answered.
    RemoteFailed(String),
}

/// What a job did for its firing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FiringJob {
    /// The job claimed the record and fired; the text is what firing answered.
    Fired(String),
    /// Nothing was fired.
    NotClaimed(NotClaimed),
}

/// Claims firing `id` for the job `claimant` by a swap: the record read at its version is written
/// with the claim. A lost swap is a lost claim: the winner fires.
pub fn claim_firing(
    store: &dyn PassStore,
    id: &str,
    claimant: FiringClaim,
) -> Result<Result<FiringRecord, NotClaimed>, String> {
    let key = firing_key(id);
    let mut read: Records = store.read_fresh(std::slice::from_ref(&key))?;
    let Some(stored) = read.remove(&key) else {
        return Ok(Err(NotClaimed::Gone));
    };
    let Some(mut record) = FiringRecord::parse(&stored.body) else {
        return Err(format!("the firing record {id} cannot be read"));
    };
    if record.claimed.is_some() {
        return Ok(Err(NotClaimed::ClaimedElsewhere));
    }
    record.claimed = Some(claimant);
    let key_again = key.clone();
    let swapped = store.swap(vec![PassWrite {
        key,
        expected: Some(stored.version),
        body: record.to_toml_string(),
    }]);
    match swapped {
        Ok(()) => Ok(Ok(record)),
        // A failed swap whose record now shows our own claim landed; one that shows another
        // claim is a lost claim; otherwise the remote failed and the record stays unclaimed.
        Err(error) => match store.read_fresh(std::slice::from_ref(&key_again)) {
            Ok(mut now) => match now.remove(&key_again) {
                Some(stored) => match FiringRecord::parse(&stored.body).and_then(|r| r.claimed) {
                    Some(claim) if Some(&claim) == record.claimed.as_ref() => Ok(Ok(record)),
                    Some(_) => Ok(Err(NotClaimed::ClaimedElsewhere)),
                    None => Ok(Err(NotClaimed::RemoteFailed(format!(
                        "the claim's swap failed: {error}"
                    )))),
                },
                None => Ok(Err(NotClaimed::Gone)),
            },
            Err(read) => Ok(Err(NotClaimed::RemoteFailed(format!(
                "the claim's swap failed: {error}; reading the record again failed: {read}"
            )))),
        },
    }
}

/// The trigger job's part before its lane loop: claims firing `id` and, when the claim is won,
/// runs `fire` once with the record.
pub fn run_firing(
    store: &dyn PassStore,
    id: &str,
    claimant: FiringClaim,
    fire: &mut dyn FnMut(&FiringRecord) -> Result<String, String>,
) -> Result<FiringJob, String> {
    match claim_firing(store, id, claimant)? {
        Ok(record) => fire(&record).map(FiringJob::Fired),
        Err(why) => Ok(FiringJob::NotClaimed(why)),
    }
}

/// The names of the claimed firing records whose claiming run is not in `live_run_ids`.
/// A record claimed by a run in `keep` (a run whose stop is not filed yet) stays.
pub fn finished_firings(
    records: &Records,
    live_run_ids: &[String],
    keep: &BTreeSet<u64>,
) -> Vec<(String, String)> {
    let mut finished: Vec<(String, String)> = records
        .iter()
        .filter_map(|(key, stored)| {
            let RecordKey::Hosted(name) = key else {
                return None;
            };
            name.strip_prefix(FIRING_PREFIX)?;
            let claim = FiringRecord::parse(&stored.body)?.claimed?;
            let kept = claim
                .run_id
                .parse::<u64>()
                .is_ok_and(|run| keep.contains(&run));
            (!kept && !live_run_ids.contains(&claim.run_id))
                .then(|| (name.clone(), stored.version.clone()))
        })
        .collect();
    finished.sort();
    finished
}
