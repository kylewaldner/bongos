//! The ledger of unattended runs: one row per job, per step and per wait, rebuilt from a run's
//! records, plus rows for refusals, lanes and the dispatcher.
//!
//! The rows live in the `kv` namespace [`LEDGER_NAMESPACE`] of a project's state store and are
//! written only by the writer process. [`rows_for`] is pure over a run's record, its replayed
//! state and its events, so the writer recomputes a run's rows on every change and a restart or
//! a missed event cannot make them drift. A row carries numbers, names, reasons and short
//! details only: every detail and command passes [`secrets::redact_short`], and no stream text
//! or transcript is read into a row.
//!
//! [`export_files`] and [`import_rows`] are the snapshot's `ledger/*.tsv` files and back.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context as _, Result, bail};
use bongos_workflow_model::record::{
    EndState, Event, JudgeVerdict, NodeKey, ResumeWhy, Route, RunState, RunSubject, RunToml,
    Tokens, UnattendedChoice, VerifyOutcome, VerifyPhase, WaitAction,
};
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};

use crate::hook::LogLine;
use crate::secrets::{self, SecretPatterns};

/// The `kv` namespace of the ledger.
pub const LEDGER_NAMESPACE: &str = "ledger";
/// `job/<run id>`.
pub const JOB_PREFIX: &str = "job/";
/// `step/<run id>/<key>/<try>`.
pub const STEP_PREFIX: &str = "step/";
/// `wait/<run id>/<n>`.
pub const WAIT_PREFIX: &str = "wait/";
/// `refusal/<run id>/<key>/<n>`.
pub const REFUSAL_PREFIX: &str = "refusal/";
/// `refusal-month/<run id>/<month>/<rule>`: the refusals of a run past retention, counted.
pub const REFUSAL_MONTH_PREFIX: &str = "refusal-month/";
/// `lane/<lane id>/<at>`.
pub const LANE_PREFIX: &str = "lane/";
/// `dispatcher/<at>`.
pub const DISPATCHER_PREFIX: &str = "dispatcher/";
/// The key prefix of a machine sample.
pub const SAMPLE_PREFIX: &str = "sample/";
/// The key prefix of the mark that the throughput report was offered for a commit.
pub const OFFERED_PREFIX: &str = "offered/";

/// The system name of a job that ran under the local authority.
pub const LOCAL_SYSTEM: &str = "local";

/// The step key of a probe of a usage limit (its try is its number in the run).
pub const PROBE_KEY: &str = "probe";
/// The step key of the judge of the run's success end.
pub const JUDGE_KEY: &str = "judge";

/// Where a job stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobOutcome {
    Running,
    Succeeded,
    Failed,
    Cancelled,
    Halted,
    Waiting,
}

impl JobOutcome {
    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Halted => "halted",
            Self::Waiting => "waiting",
        }
    }
}

/// What a step is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    Agent,
    Program,
    /// The checks of a success end (`verify/pre`, `verify/post`).
    Check,
    Judge,
    /// A probe of whether a usage limit has reset.
    Probe,
    /// A report (the progress report) built from the ledger.
    Report,
}

/// How a step came out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepOutcome {
    Succeeded,
    Failed,
    /// The step stopped without failing: a usage limit, a question, a stop or a prerequisite.
    Waiting,
}

/// The kind of a wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitKind {
    Environment,
    Prerequisite,
}

/// Why a job failed, in words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobFailure {
    pub class: String,
    pub reason: String,
    pub key: String,
    pub detail: String,
}

/// How the run's checks came out, last.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Verified {
    Passed,
    PassedByPerson { by: String },
    Failed { reason: String },
}

/// One job: a lane run or a hand-started run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobRow {
    pub run: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    pub workflow: String,
    #[serde(default)]
    pub task: String,
    /// `task:<id>` or `project:<id>`.
    pub subject: String,
    /// The task's goal, set by the writer where it knows the task; empty otherwise.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub goal: String,
    /// The task's work kind, set by the writer where it knows the task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_kind: Option<String>,
    /// RFC 3339.
    pub started: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unattended: Option<UnattendedChoice>,
    pub outcome: JobOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<JobFailure>,
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default)]
    pub turns: u32,
    #[serde(default)]
    pub tokens: Tokens,
    #[serde(default)]
    pub minutes_active: f64,
    #[serde(default)]
    pub minutes_waiting: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prs: Vec<String>,
    /// How many times the healer fixed this job's definition; set by [`ledger writer`] only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heals: Option<u32>,
    /// The heaviest tier any step ran on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier_max: Option<String>,
    /// The model of the last routed step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified: Option<Verified>,
    /// Whether the run was a test-mode run; such rows stay out of the reports.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub test_mode: bool,
    /// The authority system the job ran under: `local`, or the name of the shared system. Empty in
    /// a row written before this field.
    #[serde(default)]
    pub system: String,
    /// Where the job ran (the lane's `runs_on`); empty when the lane has none or the job has no
    /// lane.
    #[serde(default)]
    pub runs_on: String,
    /// The app version the job's engine runs.
    #[serde(default)]
    pub bongos_version: String,
    /// The link to the hosted run that ran the job; empty off a hosting provider.
    #[serde(default)]
    pub run_url: String,
}

/// One try of one step of a job.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepRow {
    pub run: String,
    /// The node key (`node#pass`), or [`PROBE_KEY`], [`JUDGE_KEY`], `verify/pre`, `verify/post`.
    pub key: String,
    #[serde(rename = "try")]
    pub try_number: u32,
    pub node: String,
    pub kind: StepKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default)]
    pub turns: u32,
    #[serde(default)]
    pub tokens: Tokens,
    #[serde(default)]
    pub seconds: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed: Option<ResumeWhy>,
    #[serde(default)]
    pub session_lost: bool,
    pub outcome: StepOutcome,
    /// A short, redacted reason: a failure's detail, a judge's why.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// Whether the step's gate was never asked of a person (the run went on without asking).
    #[serde(default)]
    pub gate_not_asked: bool,
}

/// One wait of a job.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WaitRow {
    pub run: String,
    /// The wait's number in the run, from 1.
    pub n: u32,
    pub kind: WaitKind,
    /// The node key the wait is at; absent for a wait of the whole run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// The failure reason's label, or `prerequisite`.
    pub reason: String,
    pub class: String,
    pub action: String,
    #[serde(default)]
    pub waits_for: String,
    pub since: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_check: Option<String>,
    #[serde(default)]
    pub probes: u32,
    #[serde(default)]
    pub cleanup_tries: u32,
}

/// One call the tool policy refused or stopped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefusalRow {
    pub run: String,
    pub key: String,
    pub n: u32,
    pub at: String,
    pub tool: String,
    pub command_redacted: String,
    pub rule: String,
    pub decision: String,
}

/// The refusals of one run, month and rule that were past retention and are only counted now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefusalMonth {
    pub run: String,
    /// `YYYY-MM`.
    pub month: String,
    pub rule: String,
    pub count: u32,
}

/// A lane's state at `at`, for the idle gaps of the throughput report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneStateRow {
    pub lane: String,
    pub at: String,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DispatcherEvent {
    Started,
    Ended,
}

/// The dispatcher starting or ending in this process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatcherRow {
    pub at: String,
    pub event: DispatcherEvent,
    #[serde(default)]
    pub table_commit: String,
}

/// Free space of one named location.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FreeSpace {
    pub location: String,
    pub bytes: u64,
}

/// The value of a project's own sampler script.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtraSample {
    pub name: String,
    pub value: String,
}

/// One sample of the machine, written while a lane is live (`sample/<at>`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SampleRow {
    pub at: String,
    pub load1: f64,
    pub mem_available: u64,
    /// Percent of memory in use, `0` to `100`.
    pub mem_pressure: f64,
    pub swap_used: u64,
    #[serde(default)]
    pub free: Vec<FreeSpace>,
    pub io_read: u64,
    pub io_write: u64,
    #[serde(default)]
    pub extra: Vec<ExtraSample>,
}

/// Any row of the ledger.
#[derive(Debug, Clone, PartialEq)]
pub enum Row {
    Job(JobRow),
    Step(StepRow),
    Wait(WaitRow),
    Refusal(RefusalRow),
    RefusalMonth(RefusalMonth),
    Lane(LaneStateRow),
    Dispatcher(DispatcherRow),
    Sample(SampleRow),
}

pub fn job_key(run: &str) -> String {
    format!("{JOB_PREFIX}{run}")
}

pub fn step_key(run: &str, key: &str, try_number: u32) -> String {
    format!("{STEP_PREFIX}{run}/{key}/{try_number}")
}

pub fn wait_key(run: &str, n: u32) -> String {
    format!("{WAIT_PREFIX}{run}/{n}")
}

pub fn refusal_key(run: &str, key: &str, n: u32) -> String {
    format!("{REFUSAL_PREFIX}{run}/{key}/{n}")
}

pub fn refusal_month_key(run: &str, month: &str, rule: &str) -> String {
    format!("{REFUSAL_MONTH_PREFIX}{run}/{month}/{rule}")
}

pub fn lane_key(lane: &str, at: &str) -> String {
    format!("{LANE_PREFIX}{lane}/{at}")
}

pub fn dispatcher_key(at: &str) -> String {
    format!("{DISPATCHER_PREFIX}{at}")
}

pub fn sample_key(at: &str) -> String {
    format!("{SAMPLE_PREFIX}{at}")
}

pub fn offered_key(commit: &str) -> String {
    format!("{OFFERED_PREFIX}{commit}")
}

/// The key prefixes that hold every row of `run` but its job row's own: a prefix scan of each
/// lists a run's rows.
pub fn run_prefixes(run: &str) -> [String; 5] {
    [
        job_key(run),
        format!("{STEP_PREFIX}{run}/"),
        format!("{WAIT_PREFIX}{run}/"),
        format!("{REFUSAL_PREFIX}{run}/"),
        format!("{REFUSAL_MONTH_PREFIX}{run}/"),
    ]
}

impl Row {
    pub fn key(&self) -> String {
        match self {
            Self::Job(row) => job_key(&row.run),
            Self::Step(row) => step_key(&row.run, &row.key, row.try_number),
            Self::Wait(row) => wait_key(&row.run, row.n),
            Self::Refusal(row) => refusal_key(&row.run, &row.key, row.n),
            Self::RefusalMonth(row) => refusal_month_key(&row.run, &row.month, &row.rule),
            Self::Lane(row) => lane_key(&row.lane, &row.at),
            Self::Dispatcher(row) => dispatcher_key(&row.at),
            Self::Sample(row) => sample_key(&row.at),
        }
    }

    pub fn to_value(&self) -> Result<toml::Value> {
        let value = match self {
            Self::Job(row) => toml::Value::try_from(row),
            Self::Step(row) => toml::Value::try_from(row),
            Self::Wait(row) => toml::Value::try_from(row),
            Self::Refusal(row) => toml::Value::try_from(row),
            Self::RefusalMonth(row) => toml::Value::try_from(row),
            Self::Lane(row) => toml::Value::try_from(row),
            Self::Dispatcher(row) => toml::Value::try_from(row),
            Self::Sample(row) => toml::Value::try_from(row),
        };
        value.with_context(|| format!("serializing the ledger row {}", self.key()))
    }

    /// The row kept at `key`; `None` for a key of no ledger row.
    pub fn from_value(key: &str, value: toml::Value) -> Result<Option<Self>> {
        let read =
            |error: toml::de::Error| anyhow::anyhow!("reading the ledger row {key}: {error}");
        let row = if key.starts_with(JOB_PREFIX) {
            Self::Job(value.try_into().map_err(read)?)
        } else if key.starts_with(STEP_PREFIX) {
            Self::Step(value.try_into().map_err(read)?)
        } else if key.starts_with(WAIT_PREFIX) {
            Self::Wait(value.try_into().map_err(read)?)
        } else if key.starts_with(REFUSAL_MONTH_PREFIX) {
            Self::RefusalMonth(value.try_into().map_err(read)?)
        } else if key.starts_with(REFUSAL_PREFIX) {
            Self::Refusal(value.try_into().map_err(read)?)
        } else if key.starts_with(LANE_PREFIX) {
            Self::Lane(value.try_into().map_err(read)?)
        } else if key.starts_with(DISPATCHER_PREFIX) {
            Self::Dispatcher(value.try_into().map_err(read)?)
        } else if key.starts_with(SAMPLE_PREFIX) {
            Self::Sample(value.try_into().map_err(read)?)
        } else {
            return Ok(None);
        };
        Ok(Some(row))
    }
}

/// What [`rows_for`] reads besides the run's records.
pub struct RowsContext<'a> {
    /// The time now: the end of a wait still open and of a job that ended unseen.
    pub now: DateTime<Utc>,
    pub patterns: &'a SecretPatterns,
    /// The routing table's tiers, lightest first; empty when unknown.
    pub tier_order: &'a [String],
    /// The lines of each try's `policy.jsonl`, by node key text and try.
    pub policy_logs: &'a BTreeMap<(String, u32), Vec<LogLine>>,
    /// The rows of this run already kept: what holds a time the log does not (when a job
    /// ended, when a wait cleared) and the heals count.
    pub prior: &'a [Row],
    /// Days a refusal row is kept before it is only counted ([`fold_refusals`]).
    pub refusal_retention_days: u64,
    /// With the wait graph on: the keys of the prerequisite waits that cannot arrive, as the
    /// graph and the writer's last re-evaluation say. A latched `Other` verdict is then not read
    /// as truth (the graph's own past answer); 53's own variants still count. `None` with the
    /// graph off: the run's latch decides, as before.
    pub graph_cannot_arrive: Option<&'a BTreeSet<NodeKey>>,
}

fn text(value: &str, patterns: &SecretPatterns) -> String {
    secrets::redact_short(value, patterns)
}

fn parse_time(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

fn minutes_between(since: &str, until: Option<&str>, now: DateTime<Utc>) -> f64 {
    let Some(since) = parse_time(since) else {
        return 0.0;
    };
    let until = until.and_then(parse_time).unwrap_or(now);
    let seconds = (until - since).num_milliseconds().max(0);
    seconds as f64 / 60_000.0
}

/// The month of an RFC 3339 time, `YYYY-MM`.
pub fn month_of(time: &str) -> String {
    match time.get(..7) {
        Some(month) if month.as_bytes().get(4) == Some(&b'-') => month.to_string(),
        _ => "unknown".to_string(),
    }
}

#[derive(Default)]
struct TryFacts {
    route: Option<Route>,
    resumed: Option<ResumeWhy>,
}

struct OpenWait {
    key: Option<NodeKey>,
    wait: bongos_workflow_model::record::EnvWait,
    until: Option<String>,
    closed: bool,
    probes: u32,
    cleanups: u32,
}

struct PrereqRow {
    key: NodeKey,
    wait: bongos_workflow_model::PrereqWait,
    closed: bool,
}

/// The rows of one run, rebuilt from its record, its replayed state and its events: its job row,
/// a step row for each try (and each probe, check and judge), a wait row for each wait, and a
/// refusal row for each call the tool policy refused. Pure: the clock and everything else the
/// log does not hold is in `ctx`.
pub fn rows_for(
    run: &RunToml,
    state: &RunState,
    events: &[Event],
    ctx: &RowsContext<'_>,
) -> Vec<Row> {
    let mut steps: BTreeMap<String, Row> = BTreeMap::new();
    let mut facts: BTreeMap<(NodeKey, u32), TryFacts> = BTreeMap::new();
    let mut pending_route: BTreeMap<NodeKey, Route> = BTreeMap::new();
    let mut pending_resume: BTreeMap<NodeKey, ResumeWhy> = BTreeMap::new();
    let mut last_try: BTreeMap<NodeKey, u32> = BTreeMap::new();
    let mut lost: BTreeSet<(NodeKey, u32)> = BTreeSet::new();
    let mut waiting_tries: BTreeSet<(NodeKey, u32)> = BTreeSet::new();
    let mut tallies: BTreeMap<(String, u32), (u32, u32)> = BTreeMap::new();
    let mut probes: Vec<(bool, f64)> = Vec::new();
    let mut judges: Vec<(JudgeVerdict, String)> = Vec::new();
    let mut verifies: Vec<(VerifyPhase, VerifyOutcome)> = Vec::new();
    let mut waits: Vec<OpenWait> = Vec::new();
    let mut open_waits: BTreeMap<Option<NodeKey>, usize> = BTreeMap::new();
    let mut prereqs: Vec<PrereqRow> = Vec::new();
    let mut open_prereqs: BTreeMap<NodeKey, usize> = BTreeMap::new();
    // The keys whose gate a project rule closed without asking anyone.
    let mut not_asked: BTreeSet<NodeKey> = BTreeSet::new();

    for event in events {
        match event {
            Event::NodeRouted { key, route, .. } => {
                pending_route.insert(key.clone(), route.clone());
            }
            Event::SessionResumed { key, why, .. } => {
                pending_resume.insert(key.clone(), *why);
            }
            Event::NodeStarted {
                key, try_number, ..
            } => {
                facts.insert(
                    (key.clone(), *try_number),
                    TryFacts {
                        route: pending_route.remove(key),
                        resumed: pending_resume.remove(key),
                    },
                );
            }
            Event::NodeFinished {
                key, try_number, ..
            } => {
                last_try.insert(key.clone(), *try_number);
            }
            Event::SessionLost { key, .. } => {
                if let Some(try_number) = last_try.get(key) {
                    lost.insert((key.clone(), *try_number));
                }
            }
            Event::UsageLimited { key, .. }
            | Event::QuestionHeld { key, .. }
            | Event::Blocked { key, .. } => {
                if let Some(try_number) = last_try.get(key) {
                    waiting_tries.insert((key.clone(), *try_number));
                }
            }
            Event::PolicyTally {
                key,
                refused,
                stopped,
                ..
            } => {
                if let Some(try_number) = last_try.get(key) {
                    tallies.insert((key.to_string(), *try_number), (*refused, *stopped));
                }
            }
            Event::UsageProbe { ok, cost_usd } => probes.push((*ok, *cost_usd)),
            Event::Judged { verdict, why } => judges.push((*verdict, why.clone())),
            Event::Verified { phase, outcome } => verifies.push((*phase, outcome.clone())),
            Event::EnvWaitStarted { key, wait } => {
                open_waits.insert(key.clone(), waits.len());
                waits.push(OpenWait {
                    key: key.clone(),
                    wait: wait.clone(),
                    until: None,
                    closed: false,
                    probes: 0,
                    cleanups: 0,
                });
            }
            Event::EnvRechecked { key, .. } => {
                if let Some(index) = open_waits.get(key) {
                    waits[*index].probes += 1;
                }
            }
            Event::EnvCleanupRan { key, try_n, .. } => {
                if let Some(index) = open_waits.get(key) {
                    waits[*index].cleanups = waits[*index].cleanups.max(*try_n);
                }
            }
            Event::EnvWaitCleared { key, at, .. } => {
                if let Some(index) = open_waits.remove(key) {
                    waits[index].closed = true;
                    waits[index].until = at.clone();
                }
            }
            Event::PrereqWaitStarted { key, wait } => {
                open_prereqs.insert(key.clone(), prereqs.len());
                prereqs.push(PrereqRow {
                    key: key.clone(),
                    wait: wait.clone(),
                    closed: false,
                });
            }
            Event::PrereqWaitCleared { key, .. } => {
                if let Some(index) = open_prereqs.remove(key) {
                    prereqs[index].closed = true;
                }
            }
            Event::GateClosed { key, by, .. } if by == bongos_workflow_model::record::BY_POLICY => {
                not_asked.insert(key.clone());
            }
            _ => {}
        }
    }

    // A run's steps: one row for each finished try.
    let mut routes_seen: Vec<Route> = Vec::new();
    let mut tokens_total = Tokens::default();
    let mut turns_total = 0u32;
    let mut seconds_active = 0.0f64;
    for (index, finished) in state.finished.iter().enumerate() {
        let known = facts.get(&(finished.key.clone(), finished.try_number));
        let route = known.and_then(|known| known.route.clone());
        let agent = route.is_some() || finished.tokens.is_some() || finished.session_id.is_some();
        let kind = if finished.key.is_verify() {
            StepKind::Check
        } else if agent && run.workflow == crate::progress::WORKFLOW {
            StepKind::Report
        } else if agent {
            StepKind::Agent
        } else {
            StepKind::Program
        };
        let waiting = state.prereq_finishes.contains(&index)
            || waiting_tries.contains(&(finished.key.clone(), finished.try_number));
        let outcome = if finished.failure.is_some() && !waiting {
            StepOutcome::Failed
        } else if waiting {
            StepOutcome::Waiting
        } else {
            StepOutcome::Succeeded
        };
        let tokens = finished.tokens.unwrap_or_default();
        let turns = finished.turns.unwrap_or(0);
        let seconds = finished.elapsed_ms as f64 / 1000.0;
        tokens_total.input += tokens.input;
        tokens_total.output += tokens.output;
        tokens_total.cache_read += tokens.cache_read;
        tokens_total.cache_write += tokens.cache_write;
        turns_total += turns;
        seconds_active += seconds;
        if let Some(route) = &route {
            routes_seen.push(route.clone());
        }
        let tier = route
            .as_ref()
            .map(|route| route.tier.clone())
            .filter(|tier| !tier.is_empty());
        let row = StepRow {
            run: run.id.clone(),
            key: finished.key.to_string(),
            try_number: finished.try_number,
            node: finished.key.node.clone(),
            kind,
            runner: route.as_ref().map(|route| route.runner.clone()),
            tier,
            model: route.as_ref().and_then(|route| route.model.clone()),
            effort: route.as_ref().and_then(|route| route.effort.clone()),
            rule: route.as_ref().map(|route| route.rule.clone()),
            cost_usd: finished.cost_usd,
            turns,
            tokens,
            seconds,
            resumed: known.and_then(|known| known.resumed),
            session_lost: lost.contains(&(finished.key.clone(), finished.try_number)),
            outcome,
            detail: finished
                .failure
                .as_ref()
                .map(|failure| {
                    text(
                        &format!("{}: {}", failure.reason.label(), failure.detail),
                        ctx.patterns,
                    )
                })
                .unwrap_or_default(),
            gate_not_asked: not_asked.contains(&finished.key),
        };
        steps.insert(step_key(&run.id, &row.key, row.try_number), Row::Step(row));
    }
    let prior: BTreeMap<String, &Row> = ctx.prior.iter().map(|row| (row.key(), row)).collect();
    let now_text = ctx.now.to_rfc3339_opts(SecondsFormat::Secs, true);
    let settle = |at: Option<String>, closed: bool, kept: Option<String>| -> Option<String> {
        if at.is_some() {
            return at;
        }
        if !closed {
            return None;
        }
        kept.or_else(|| Some(now_text.clone()))
    };

    // Probes of a usage limit, the checks of a success end and the judge each have a step row;
    // none holds tokens (a probe is the smallest call the runner allows).
    let mut probe_cost = 0.0f64;
    for (index, (ok, cost_usd)) in probes.iter().enumerate() {
        probe_cost += cost_usd;
        let try_number = u32::try_from(index + 1).unwrap_or(u32::MAX);
        let row = StepRow {
            run: run.id.clone(),
            key: PROBE_KEY.to_string(),
            try_number,
            node: PROBE_KEY.to_string(),
            kind: StepKind::Probe,
            runner: None,
            tier: None,
            model: None,
            effort: None,
            rule: None,
            cost_usd: *cost_usd,
            turns: 0,
            tokens: Tokens::default(),
            seconds: 0.0,
            resumed: None,
            session_lost: false,
            outcome: if *ok {
                StepOutcome::Succeeded
            } else {
                StepOutcome::Failed
            },
            detail: String::new(),
            gate_not_asked: false,
        };
        steps.insert(step_key(&run.id, &row.key, try_number), Row::Step(row));
    }
    for (index, (verdict, why)) in judges.iter().enumerate() {
        let try_number = u32::try_from(index + 1).unwrap_or(u32::MAX);
        let row = bare_step(
            &run.id,
            JUDGE_KEY,
            try_number,
            StepKind::Judge,
            match verdict {
                JudgeVerdict::Pass => StepOutcome::Succeeded,
                JudgeVerdict::Halt => StepOutcome::Failed,
            },
            text(why, ctx.patterns),
        );
        steps.insert(step_key(&run.id, &row.key, try_number), Row::Step(row));
    }
    let mut phase_tries: BTreeMap<&'static str, u32> = BTreeMap::new();
    for (phase, outcome) in &verifies {
        let key = match phase {
            VerifyPhase::Pre => "verify/pre",
            VerifyPhase::Post => "verify/post",
        };
        let try_number = phase_tries.entry(key).or_default();
        *try_number += 1;
        let (step_outcome, detail) = match outcome {
            VerifyOutcome::Passed => (StepOutcome::Succeeded, String::new()),
            VerifyOutcome::PassedByPerson { by } => (
                StepOutcome::Succeeded,
                text(&format!("passed by {by}"), ctx.patterns),
            ),
            VerifyOutcome::Failed(failure) => (
                StepOutcome::Failed,
                text(
                    &format!("{}: {}", failure.reason.label(), failure.detail),
                    ctx.patterns,
                ),
            ),
        };
        let row = bare_step(
            &run.id,
            key,
            *try_number,
            StepKind::Check,
            step_outcome,
            detail,
        );
        steps.insert(step_key(&run.id, key, *try_number), Row::Step(row));
    }

    // Waits: the environment's, then the prerequisites'.
    let mut wait_rows: Vec<WaitRow> = Vec::new();
    for open in &waits {
        let n = u32::try_from(wait_rows.len() + 1).unwrap_or(u32::MAX);
        let current = state.env_waits.get(&open.key);
        let kept = match prior.get(&wait_key(&run.id, n)) {
            Some(Row::Wait(row)) => row.until.clone(),
            _ => None,
        };
        wait_rows.push(WaitRow {
            run: run.id.clone(),
            n,
            kind: WaitKind::Environment,
            key: open.key.as_ref().map(ToString::to_string),
            reason: open.wait.reason.label().to_string(),
            class: open.wait.class.label().to_string(),
            action: match open.wait.action {
                WaitAction::Wait => "wait",
                WaitAction::Cleanup { .. } => "cleanup",
                WaitAction::Ask => "ask",
            }
            .to_string(),
            waits_for: text(&open.wait.waits_for, ctx.patterns),
            since: open.wait.since.clone(),
            until: settle(open.until.clone(), open.closed, kept),
            next_check: current
                .and_then(|wait| wait.next_check.clone())
                .or_else(|| open.wait.next_check.clone()),
            probes: open.probes,
            cleanup_tries: open.cleanups,
        });
    }
    for open in &prereqs {
        let n = u32::try_from(wait_rows.len() + 1).unwrap_or(u32::MAX);
        let kept = match prior.get(&wait_key(&run.id, n)) {
            Some(Row::Wait(row)) => row.until.clone(),
            _ => None,
        };
        let latched = state.prereq_cannot_arrive.get(&open.key);
        let cannot_arrive = !open.closed
            && match ctx.graph_cannot_arrive {
                None => latched.is_some(),
                Some(graph) => {
                    graph.contains(&open.key)
                        || latched.is_some_and(|why| {
                            !matches!(why, bongos_workflow_model::CannotArrive::Other { .. })
                        })
                }
            };
        wait_rows.push(WaitRow {
            run: run.id.clone(),
            n,
            kind: WaitKind::Prerequisite,
            key: Some(open.key.to_string()),
            reason: "prerequisite".to_string(),
            class: "task".to_string(),
            action: if cannot_arrive { "ask" } else { "wait" }.to_string(),
            waits_for: text(
                &format!(
                    "{} at {}: {}",
                    open.wait.target,
                    open.wait.point.label(),
                    open.wait.needs
                ),
                ctx.patterns,
            ),
            since: open.wait.since.clone(),
            until: settle(None, open.closed, kept),
            next_check: None,
            probes: 0,
            cleanup_tries: 0,
        });
    }
    let minutes_waiting: f64 = wait_rows
        .iter()
        .map(|wait| minutes_between(&wait.since, wait.until.as_deref(), ctx.now))
        .sum();

    // Refusals: the lines the hook logged, else the counts of the tally.
    let mut tries: BTreeSet<(String, u32)> = tallies.keys().cloned().collect();
    tries.extend(ctx.policy_logs.keys().cloned());
    let mut refusals: Vec<RefusalRow> = Vec::new();
    let mut per_key: BTreeMap<String, u32> = BTreeMap::new();
    for (key, try_number) in tries {
        let mut refusal = |at: &str, tool: &str, command: &str, rule: &str, decision: &str| {
            let n = per_key.entry(key.clone()).or_default();
            *n += 1;
            refusals.push(RefusalRow {
                run: run.id.clone(),
                key: key.clone(),
                n: *n,
                at: at.to_string(),
                tool: text(tool, ctx.patterns),
                command_redacted: text(command, ctx.patterns),
                rule: text(rule, ctx.patterns),
                decision: decision.to_string(),
            });
        };
        match ctx.policy_logs.get(&(key.clone(), try_number)) {
            Some(lines) => {
                for line in lines
                    .iter()
                    .filter(|line| matches!(line.decision.as_str(), "refuse" | "ask_once" | "stop"))
                {
                    refusal(
                        &line.at,
                        &line.tool,
                        &line.command,
                        line.rule.as_deref().unwrap_or_default(),
                        &line.decision,
                    );
                }
            }
            None => {
                let (refused, stopped) = tallies
                    .get(&(key.clone(), try_number))
                    .copied()
                    .unwrap_or_default();
                for _ in 0..refused {
                    refusal(&run.created, "", "", "", "refuse");
                }
                for _ in 0..stopped {
                    refusal(&run.created, "", "", "", "stop");
                }
            }
        }
    }
    let (kept_refusals, folded) = fold_refusals(refusals, ctx.now, ctx.refusal_retention_days);

    // The job.
    let (outcome, failure) = match &state.ended {
        _ if state.cancelled => (JobOutcome::Cancelled, None),
        Some((EndState::Succeeded, _)) => (JobOutcome::Succeeded, None),
        Some((EndState::Failed, failure)) => (
            JobOutcome::Failed,
            failure.as_ref().map(|failure| JobFailure {
                class: failure.class.label().to_string(),
                reason: failure.reason.label().to_string(),
                key: text(&failure.key, ctx.patterns),
                detail: text(&failure.detail, ctx.patterns),
            }),
        ),
        None if state.halted => (JobOutcome::Halted, None),
        None if state.attention().is_some() => (JobOutcome::Waiting, None),
        None => (JobOutcome::Running, None),
    };
    let over = matches!(
        outcome,
        JobOutcome::Succeeded | JobOutcome::Failed | JobOutcome::Cancelled
    );
    let prior_job = match prior.get(&job_key(&run.id)) {
        Some(Row::Job(job)) => Some(job),
        _ => None,
    };
    let ended = over.then(|| {
        prior_job
            .and_then(|job| job.ended.clone())
            .unwrap_or_else(|| now_text.clone())
    });
    let tiers: Vec<&str> = routes_seen
        .iter()
        .chain(state.routed.values().flatten().map(|routed| &routed.route))
        .map(|route| route.tier.as_str())
        .filter(|tier| !tier.is_empty())
        .collect();
    let tier_max = if ctx.tier_order.is_empty() {
        routes_seen
            .iter()
            .rev()
            .map(|route| route.tier.as_str())
            .find(|tier| !tier.is_empty())
    } else {
        tiers
            .iter()
            .copied()
            .max_by_key(|tier| ctx.tier_order.iter().position(|name| name == tier))
    };
    let job = JobRow {
        run: run.id.clone(),
        lane: run.lane.as_ref().map(|lane| lane.id.clone()),
        workflow: run.workflow.clone(),
        task: run.task_id.clone(),
        subject: match &run.subject {
            RunSubject::Task { id } => format!("task:{id}"),
            RunSubject::Project { id } => format!("project:{id}"),
        },
        goal: String::new(),
        work_kind: None,
        started: run.created.clone(),
        ended,
        unattended: run.unattended,
        outcome,
        failure,
        cost_usd: state.cost_usd + probe_cost,
        turns: turns_total,
        tokens: tokens_total,
        minutes_active: seconds_active / 60.0,
        minutes_waiting,
        prs: Vec::new(),
        heals: prior_job.and_then(|job| job.heals),
        tier_max: tier_max.map(str::to_string),
        model: routes_seen
            .iter()
            .rev()
            .find_map(|route| route.model.clone()),
        verified: verifies.last().map(|(_, outcome)| match outcome {
            VerifyOutcome::Passed => Verified::Passed,
            VerifyOutcome::PassedByPerson { by } => Verified::PassedByPerson { by: by.clone() },
            VerifyOutcome::Failed(failure) => Verified::Failed {
                reason: failure.reason.label().to_string(),
            },
        }),
        test_mode: run.is_test_mode(),
        system: LOCAL_SYSTEM.to_string(),
        runs_on: String::new(),
        bongos_version: String::new(),
        run_url: String::new(),
    };

    let mut rows = vec![Row::Job(job)];
    rows.extend(steps.into_values());
    rows.extend(wait_rows.into_iter().map(Row::Wait));
    rows.extend(kept_refusals.into_iter().map(Row::Refusal));
    rows.extend(folded.into_iter().map(Row::RefusalMonth));
    rows
}

fn bare_step(
    run: &str,
    key: &str,
    try_number: u32,
    kind: StepKind,
    outcome: StepOutcome,
    detail: String,
) -> StepRow {
    StepRow {
        run: run.to_string(),
        key: key.to_string(),
        try_number,
        node: key.split('/').next().unwrap_or(key).to_string(),
        kind,
        runner: None,
        tier: None,
        model: None,
        effort: None,
        rule: None,
        cost_usd: 0.0,
        turns: 0,
        tokens: Tokens::default(),
        seconds: 0.0,
        resumed: None,
        session_lost: false,
        outcome,
        detail,
        gate_not_asked: false,
    }
}

/// Folds the refusal rows older than `retention_days` at `now` into monthly counts per run and
/// rule. Pure: the clock is `now`.
pub fn fold_refusals(
    rows: Vec<RefusalRow>,
    now: DateTime<Utc>,
    retention_days: u64,
) -> (Vec<RefusalRow>, Vec<RefusalMonth>) {
    let keep_from =
        now - Duration::days(i64::try_from(retention_days).unwrap_or(i64::MAX / 86_400_000));
    let mut kept = Vec::new();
    let mut counts: BTreeMap<(String, String, String), u32> = BTreeMap::new();
    for row in rows {
        let old = parse_time(&row.at).is_some_and(|at| at < keep_from);
        if old {
            *counts
                .entry((row.run.clone(), month_of(&row.at), row.rule.clone()))
                .or_default() += 1;
        } else {
            kept.push(row);
        }
    }
    let folded = counts
        .into_iter()
        .map(|((run, month, rule), count)| RefusalMonth {
            run,
            month,
            rule,
            count,
        })
        .collect();
    (kept, folded)
}

/// The snapshot's file of the jobs that started in `month`.
pub fn jobs_file(month: &str) -> String {
    format!("jobs-{month}.tsv")
}

/// The snapshot's file of the waits.
pub const WAITS_FILE: &str = "waits.tsv";
/// The snapshot's file of the refusal counts.
pub const REFUSALS_FILE: &str = "refusals-summary.tsv";
/// The snapshot's file of the daily sample summaries.
pub const SAMPLES_FILE: &str = "samples-summary.tsv";

fn cell(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out
}

fn line(cells: &[&str], row: &impl Serialize) -> Result<String> {
    let json = serde_json::to_string(row).context("serializing a ledger row")?;
    let mut line = cells
        .iter()
        .map(|text| cell(text))
        .collect::<Vec<_>>()
        .join("\t");
    line.push('\t');
    line.push_str(&json);
    line.push('\n');
    Ok(line)
}

/// The files of the ledger in a snapshot, as `(file name, text)`: `jobs-<YYYY-MM>.tsv` (a line
/// for each job that started in the month, then its steps indented by a tab), `waits.tsv` and
/// `refusals-summary.tsv` (counts per month and rule, live and folded refusals together). The
/// last cell of every job, step and wait line is the row itself as JSON, which an import reads
/// back; the cells before it are for a person reading the file.
pub fn export_files(rows: &[Row]) -> Result<Vec<(String, String)>> {
    let mut steps: BTreeMap<&str, Vec<&StepRow>> = BTreeMap::new();
    let mut jobs: BTreeMap<String, Vec<&JobRow>> = BTreeMap::new();
    let mut waits: Vec<&WaitRow> = Vec::new();
    for row in rows {
        match row {
            Row::Job(job) => jobs.entry(month_of(&job.started)).or_default().push(job),
            Row::Step(step) => steps.entry(step.run.as_str()).or_default().push(step),
            Row::Wait(wait) => waits.push(wait),
            Row::Refusal(_)
            | Row::RefusalMonth(_)
            | Row::Lane(_)
            | Row::Dispatcher(_)
            | Row::Sample(_) => {}
        }
    }
    let mut files = Vec::new();
    for (month, mut month_jobs) in jobs {
        month_jobs.sort_by(|a, b| (&a.started, &a.run).cmp(&(&b.started, &b.run)));
        let mut text = String::new();
        for job in month_jobs {
            text.push_str(&line(
                &[
                    "job",
                    &job.run,
                    &job.workflow,
                    &job.started,
                    job.ended.as_deref().unwrap_or(""),
                    job.outcome.label(),
                    &format!("{:.4}", job.cost_usd),
                    &job.turns.to_string(),
                    &format!("{:.2}", job.minutes_active),
                    &format!("{:.2}", job.minutes_waiting),
                    job.tier_max.as_deref().unwrap_or(""),
                    job.model.as_deref().unwrap_or(""),
                    &job.system,
                    &job.runs_on,
                    &job.bongos_version,
                    &job.run_url,
                ],
                job,
            )?);
            let mut job_steps = steps.get(job.run.as_str()).cloned().unwrap_or_default();
            job_steps.sort_by(|a, b| (&a.key, a.try_number).cmp(&(&b.key, b.try_number)));
            for step in job_steps {
                text.push('\t');
                text.push_str(&line(
                    &[
                        "step",
                        &step.key,
                        &step.try_number.to_string(),
                        &format!("{:?}", step.kind).to_lowercase(),
                        step.tier.as_deref().unwrap_or(""),
                        step.model.as_deref().unwrap_or(""),
                        &format!("{:?}", step.outcome).to_lowercase(),
                        &format!("{:.4}", step.cost_usd),
                        if step.gate_not_asked { "true" } else { "false" },
                    ],
                    step,
                )?);
            }
        }
        files.push((jobs_file(&month), text));
    }
    waits.sort_by(|a, b| (&a.run, a.n).cmp(&(&b.run, b.n)));
    let mut text = String::new();
    for wait in waits {
        text.push_str(&line(
            &[
                "wait",
                &wait.run,
                &wait.n.to_string(),
                &wait.reason,
                &wait.since,
                wait.until.as_deref().unwrap_or(""),
            ],
            wait,
        )?);
    }
    files.push((WAITS_FILE.to_string(), text));
    let mut text = String::new();
    for ((month, rule), count) in refusal_counts(rows) {
        text.push_str(&format!("{}\t{}\t{count}\n", cell(&month), cell(&rule)));
    }
    files.push((REFUSALS_FILE.to_string(), text));
    files.push((SAMPLES_FILE.to_string(), sample_summary(rows)));
    Ok(files)
}

/// The job, step and wait rows of the snapshot files `files` (`(file name, text)`), as
/// [`export_files`] wrote them. A file of another name is an error, and so is a line that does
/// not read; refusal counts are not restored.
pub fn import_rows(files: &[(String, String)]) -> Result<Vec<Row>> {
    let mut rows = Vec::new();
    for (name, text) in files {
        let is_jobs = name.starts_with("jobs-") && name.ends_with(".tsv");
        if name == REFUSALS_FILE || name == SAMPLES_FILE {
            continue;
        }
        if !is_jobs && name != WAITS_FILE {
            bail!("{name} is not a file of the ledger state");
        }
        for (number, raw) in text.lines().enumerate() {
            if raw.trim().is_empty() {
                continue;
            }
            let json = raw
                .rsplit_once('\t')
                .map(|(_, json)| json)
                .with_context(|| format!("{name} line {}: no row", number + 1))?;
            let place = || format!("{name} line {}", number + 1);
            let first = raw
                .trim_start_matches('\t')
                .split('\t')
                .next()
                .unwrap_or("");
            let row = match first {
                "job" => Row::Job(serde_json::from_str(json).with_context(place)?),
                "step" => Row::Step(serde_json::from_str(json).with_context(place)?),
                "wait" => Row::Wait(serde_json::from_str(json).with_context(place)?),
                other => bail!("{}: `{other}` is not a ledger line", place()),
            };
            rows.push(row);
        }
    }
    Ok(rows)
}

/// Counts of the refusals per month and rule, live rows and folded counts together.
pub fn refusal_counts(rows: &[Row]) -> BTreeMap<(String, String), u32> {
    let mut counts = BTreeMap::new();
    for row in rows {
        match row {
            Row::Refusal(refusal) => {
                *counts
                    .entry((month_of(&refusal.at), refusal.rule.clone()))
                    .or_default() += 1;
            }
            Row::RefusalMonth(month) => {
                *counts
                    .entry((month.month.clone(), month.rule.clone()))
                    .or_default() += month.count;
            }
            _ => {}
        }
    }
    counts
}

/// One line per day of samples: the day, how many samples, the mean and highest `load1`, the
/// lowest available memory, the highest swap in use, then the lowest free bytes of each
/// location (`name=bytes`). Samples themselves are run state and are not exported.
pub fn sample_summary(rows: &[Row]) -> String {
    let mut days: BTreeMap<&str, Vec<&SampleRow>> = BTreeMap::new();
    for row in rows {
        if let Row::Sample(sample) = row {
            days.entry(sample.at.get(..10).unwrap_or(&sample.at))
                .or_default()
                .push(sample);
        }
    }
    let mut text = String::new();
    for (day, samples) in days {
        let count = samples.len();
        let mean = samples.iter().map(|s| s.load1).sum::<f64>() / count as f64;
        let peak = samples.iter().map(|s| s.load1).fold(0.0, f64::max);
        let low_memory = samples.iter().map(|s| s.mem_available).min().unwrap_or(0);
        let swap = samples.iter().map(|s| s.swap_used).max().unwrap_or(0);
        let mut free: BTreeMap<&str, u64> = BTreeMap::new();
        for sample in &samples {
            for space in &sample.free {
                let lowest = free.entry(space.location.as_str()).or_insert(space.bytes);
                *lowest = (*lowest).min(space.bytes);
            }
        }
        let free: Vec<String> = free
            .into_iter()
            .map(|(name, bytes)| format!("{}={bytes}", cell(name)))
            .collect();
        text.push_str(&format!(
            "{day}\t{count}\t{mean:.2}\t{peak:.2}\t{low_memory}\t{swap}\t{}\n",
            free.join(" ")
        ));
    }
    text
}
