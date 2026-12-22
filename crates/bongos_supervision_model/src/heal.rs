//! The heal coordinator's rows, in the project state namespace `heal`. Pure data and key
//! functions; the coordinator owns the transactions.
//!
//! - `paused`: present while healing is paused for the project ([`PAUSED_KEY`]).
//! - `run/<run id>`: [`RunSwitch`], the person's override of whether healing is on for a run.
//! - `line/<workflow>`: [`HealLine`], the healer line of a workflow. Assigned means recorded;
//!   nothing runs.
//! - `active/<workflow>`: [`ActiveHeal`], the heal of the workflow that is in progress.
//! - `queue/<workflow>/<n>`: [`QueueItem`], a trigger waiting for the workflow's heal to end.
//! - `streak/<job run id>`: [`Streak`], the key a job's last heal was for.
//! - `count/<job run id>`: how many heals the job counted.
//! - `ended/<job run id>`: present once the job ended; no heal starts for it after.
//! - `log/<n>`: [`HealLogRow`], what the coordinator did about a trigger it handed to a person,
//!   and one row per heal that ran (its class, cause, action and cost).
//! - `kept/<heal id>`: [`KeptCopy`], the working copy of a heal that ended with its work kept
//!   (past its wall time), listed for a person.
//! - `overrun/<task or run id>`: [`OverrunStop`], the last overrun stop of a task (or of a run
//!   with no task), written before the try is stopped.
//! - `next`: the number the next heal id and log row take.

use serde::{Deserialize, Serialize};

use bongos_workflow_model::FailureClass;

use crate::snapshot::Timestamp;

pub const PAUSED_KEY: &str = "paused";
pub const NEXT_KEY: &str = "next";
pub const RUN_PREFIX: &str = "run/";
pub const LINE_PREFIX: &str = "line/";
pub const ACTIVE_PREFIX: &str = "active/";
pub const QUEUE_PREFIX: &str = "queue/";
pub const STREAK_PREFIX: &str = "streak/";
pub const COUNT_PREFIX: &str = "count/";
pub const ENDED_PREFIX: &str = "ended/";
pub const LOG_PREFIX: &str = "log/";
pub const KEPT_PREFIX: &str = "kept/";
pub const OVERRUN_PREFIX: &str = "overrun/";

/// The start of the action of every log row that records an overrun line, stop, refused stop or
/// dismissal. Such a row counts no heal by itself.
pub const OVERRUN_ACTION: &str = "overrun: ";

pub fn run_key(run_id: &str) -> String {
    format!("{RUN_PREFIX}{run_id}")
}

pub fn line_key(workflow: &str) -> String {
    format!("{LINE_PREFIX}{workflow}")
}

pub fn active_key(workflow: &str) -> String {
    format!("{ACTIVE_PREFIX}{workflow}")
}

pub fn queue_prefix(workflow: &str) -> String {
    format!("{QUEUE_PREFIX}{workflow}/")
}

pub fn queue_key(workflow: &str, n: u64) -> String {
    format!("{QUEUE_PREFIX}{workflow}/{n}")
}

/// The `<n>` of a `queue/<workflow>/<n>` key.
pub fn parse_queue_number(key: &str, workflow: &str) -> Option<u64> {
    key.strip_prefix(&queue_prefix(workflow))?.parse().ok()
}

pub fn streak_key(job: &str) -> String {
    format!("{STREAK_PREFIX}{job}")
}

pub fn count_key(job: &str) -> String {
    format!("{COUNT_PREFIX}{job}")
}

pub fn ended_key(job: &str) -> String {
    format!("{ENDED_PREFIX}{job}")
}

pub fn log_key(n: u64) -> String {
    format!("{LOG_PREFIX}{n}")
}

pub fn kept_key(heal_id: &str) -> String {
    format!("{KEPT_PREFIX}{heal_id}")
}

/// The key of the overrun stop row of a task, or of a run with no task.
pub fn overrun_key(task_or_run: &str) -> String {
    format!("{OVERRUN_PREFIX}{task_or_run}")
}

/// Row `overrun/<task or run id>`: the last overrun stop of the task (or run). Written in the
/// writer's transaction before the try is stopped, so a restart never gives a second uncounted
/// stop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverrunStop {
    /// The test that fired, and for a wait its reason (`overrun::OverrunTest::cause`).
    pub cause: String,
    pub run: String,
    pub at: Timestamp,
    /// The uncounted stop of the task is used; only progress newer than `at` clears it.
    pub uncounted_used: bool,
}

/// What started a heal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    /// A `healer` alert the router routed.
    Alert,
    /// A run failure (a halt alert).
    Failure,
    /// `heal: now`.
    Now,
}

/// `heal: now` as a person or the CLI sends it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealNow {
    pub run: String,
    /// The person at the window with the keyboard marker; `None` from the CLI.
    #[serde(default)]
    pub person: Option<String>,
    /// The person said yes to "No definition failure is recorded for this run. Let the healer
    /// edit definitions?". Counts only with a `person`.
    #[serde(default)]
    pub allow_edit: bool,
}

/// What `heal: now` asks when the last failure of the run is not of the definition class.
pub const EDIT_QUESTION: &str =
    "No definition failure is recorded for this run. Let the healer edit definitions?";

/// Row `run/<run id>`: the override `heal: toggle` wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunSwitch {
    pub on: bool,
}

/// Row `line/<workflow>`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HealLine {
    /// How many times a heal was assigned to the line.
    pub generation: u64,
    pub assigned_at: Timestamp,
    pub notes_lines: u32,
    pub context_peak: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_heal: Option<Timestamp>,
}

/// Row `queue/<workflow>/<n>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueItem {
    pub run: String,
    pub key: String,
    /// The `seq` of the alert that triggered it; 0 for `heal: now`.
    pub alert_seq: u64,
    pub trigger: Trigger,
    /// The person whose yes let this `heal: now` heal edit definitions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit_by: Option<String>,
    /// The text of the overrun line that triggered it, for an overrun heal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overrun_line: Option<String>,
    /// The watcher of the alert that triggered it, so its heal files the stop the router files
    /// for that alert even once the alert's row is gone. Absent on items queued before it was
    /// recorded and on `heal: now`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watcher: Option<String>,
}

/// Row `active/<workflow>`: the heal in progress.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveHeal {
    pub heal_id: String,
    pub workflow: String,
    pub run: String,
    /// The job the heal counts against.
    pub job: String,
    pub key: String,
    pub trigger: Trigger,
    pub started_at: Timestamp,
    /// Alerts of the same run and key this heal muted.
    pub muted: u32,
    /// Heals of the job so far, this one included; for "muted, heal 1 of 3 in progress".
    pub heal_number: u32,
    /// The job's `max_per_job` when the heal started.
    pub of: u32,
    /// The class of the run's failure when the heal started; `None` when it has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<FailureClass>,
    /// The person whose yes let this heal edit definitions although the failure is not of the
    /// definition class.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit_by: Option<String>,
    /// The cause triage stated, once triage sent the heal on to fix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    /// The heal's change once its landing was requested: each landing event is decided once and
    /// recorded here, so a restart resumes from this row and the change's state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landing: Option<HealLanding>,
    /// The failed node was rerun after the fix landed; the heal verifies the rerun.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rerun: Option<HealRerun>,
    /// The key had recurred when the heal started (`bookkeeping::recurring`): its brief says so
    /// and a landable result becomes a proposal.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recurring: bool,
    /// The text of the overrun line the heal started for; `None` for any other heal. Its
    /// snapshot values go into the brief, and a triage must quote one of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overrun_line: Option<String>,
}

/// The rerun of a heal's failed node after its fix landed.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HealRerun {
    /// The commit the fix landed as.
    pub landed: String,
    /// The commit the rerun reads its definition from (it includes `landed`).
    pub commit: String,
    /// The lane whose job the run is; `None` for a hand-started run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    pub at: Timestamp,
}

/// Row `kept/<heal id>`: a heal's working copy kept for a person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptCopy {
    pub heal_id: String,
    /// The working copy's name.
    pub working_copy: String,
    pub workflow: String,
    pub run: String,
    pub why: String,
    pub at: Timestamp,
}

/// Where the landing of a heal's change stands, on the heal's row.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HealLanding {
    pub change_id: String,
    /// The heal run that made the change (the last one, after a review of the rebased change).
    pub heal_run: String,
    /// The session id of every fix try of the heal: no review in one of them counts.
    #[serde(default)]
    pub fix_sessions: Vec<String>,
    /// The mark the fix gave: `Some(true)` safe to run beside the old version, `Some(false)` needs
    /// every lane stopped; `None` when landing was requested again without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark_safe: Option<bool>,
    #[serde(default)]
    pub mark_reason: String,
    /// Landing was requested again without the mark after `compatibility-mark` refused it.
    #[serde(default)]
    pub mark_dropped: bool,
    /// Landing accepted the last landing request; `false` from the moment one is decided until
    /// it is, so a restart in between requests it again.
    #[serde(default)]
    pub land_requested: bool,
    /// Reviews so far, and the bound on them for this heal.
    pub review_rounds: u32,
    pub review_limit: u32,
    pub fix_rounds: u32,
    #[serde(default)]
    pub untested: bool,
    /// What the fix said it did.
    #[serde(default)]
    pub summary: String,
    /// A heal run reviewing the rebased change is going.
    #[serde(default)]
    pub reviewing: bool,
    /// Every landing event decided, as `<event>: <decision>`, in order.
    #[serde(default)]
    pub decisions: Vec<String>,
    /// The last event decided since landing was last requested; the same event again is not
    /// decided twice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_event: Option<String>,
}

impl ActiveHeal {
    /// What an alert muted by this heal says.
    pub fn muted_text(&self) -> String {
        format!(
            "muted, heal {} of {} in progress",
            self.heal_number, self.of
        )
    }
}

/// Row `streak/<job run id>`: the key the job's last heal started for, and how many fixes landed
/// for that key in a row. Any other key resets it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Streak {
    pub key: String,
    pub count: u32,
}

/// Row `log/<n>`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct HealLogRow {
    pub at: Timestamp,
    pub run: String,
    pub workflow: String,
    pub key: String,
    /// `person: <reason>` for a trigger the coordinator handed to the person; for a heal that
    /// ran, what it came to (`would fix`, `retry`, `revise`, `person (...)`, `refused: ...`).
    pub action: String,
    /// The failure class (`definition (by <person>)` when a person allowed edits).
    #[serde(default)]
    pub class: String,
    /// The cause triage stated; empty when it stated none.
    #[serde(default)]
    pub cause: String,
    /// The cost of the heal run, from the ledger.
    #[serde(default)]
    pub cost_usd: f64,
    /// How the heal ended (`landed`, `proposal`, `escalated: ...`); empty for a heal that ended
    /// at triage or a trigger handed to the person.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default)]
    pub untested: bool,
    #[serde(default)]
    pub fix_rounds: u32,
    #[serde(default)]
    pub review_rounds: u32,
    /// The key had recurred (D15): the heal's brief said so and a landable result became a
    /// proposal.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recurring: bool,
    /// The heal whose end the row records; `None` for a trigger handed to the person. A restart
    /// finds by it a heal whose end was written but not finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heal_id: Option<String>,
}

/// The word the log row and the heal's outcome carry for a recurring key.
pub const RECURRING_MARK: &str = "recurring";

impl HealLogRow {
    /// Whether the row records an overrun line, stop, refused stop or dismissal (which counts no
    /// heal by itself).
    pub fn is_overrun_record(&self) -> bool {
        self.action.starts_with(OVERRUN_ACTION)
    }

    /// The row as one line of text, for the person a heal's end goes to.
    pub fn text(&self) -> String {
        let mut text = format!("{} ({}) in run {}", self.workflow, self.key, self.run);
        if !self.outcome.is_empty() {
            text.push_str(&format!(": {}", self.outcome));
        }
        if !self.cause.is_empty() {
            text.push_str(&format!("; cause: {}", self.cause));
        }
        if self.recurring {
            text.push_str(&format!("; {RECURRING_MARK}"));
        }
        if let Some(change_id) = &self.change_id {
            text.push_str(&format!("; change {change_id}"));
        }
        if let Some(commit) = &self.commit {
            text.push_str(&format!("; commit {commit}"));
        }
        text
    }
}

macro_rules! json_row {
    ($($row:ty),*) => {$(
        impl $row {
            pub fn to_json(&self) -> String {
                serde_json::to_string(self).unwrap_or_default()
            }

            pub fn from_json(text: &str) -> Result<Self, String> {
                serde_json::from_str(text).map_err(|error| error.to_string())
            }
        }
    )*};
}

json_row!(
    RunSwitch,
    HealLine,
    QueueItem,
    ActiveHeal,
    Streak,
    HealLogRow,
    KeptCopy,
    OverrunStop
);
