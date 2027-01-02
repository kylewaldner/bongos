//! The dispatcher pass of `github dispatch [--report]`: one pass of the engine `hosted-dispatcher`,
//! which starts the hosted lane jobs the project's work needs.
//!
//! A pass reads the shared state once (the task records of the graph's tasks, the lane records of
//! every slot of every hosted kind and the `hosted/` records the remote lists), lists the runs of
//! each generated workflow file, runs the four seams (health, [`crate::health`]; watchers,
//! triggers and merged pull requests, empty until they are built), reads the records again when
//! the health step gave a claim back, asks the picker's `explain` what each hosted kind would
//! take, plans with [`bongos_hosted_model::dispatch::plan`], writes the pass record (with what
//! the seams gave back and said) and then dispatches one workflow run per planned start, with
//! its `slot` input.
//!
//! The pass record (`hosted/pass`) is written once, by one swap, before any dispatch call: it
//! names the starts the pass intends, so a pass that dies after it over-counts pending starts
//! until `start_grace_minutes` ends, never under-counts. A dispatch that then fails is reported
//! and the rest go on; its slot stays pending until the grace ends. Nothing is locked: the
//! generated workflow's concurrency group runs one pass at a time, and a job's claim that races
//! the plan costs at most one idle job.
//!
//! A seam that gives [`PassSeams::warm`] profiles adds the warm step ([`crate::warm_pass`]): one
//! more run listing (of `bongos-warm.yml`), the live warm runs taken off the total the plan may
//! fill, and after the lane starts the warm runs the step dispatches into the jobs left free. A
//! pass without that seam makes no warm call. A failed warm call never fails the pass.
//!
//! A pass starts nothing on a guess: a failed fresh read or a failed run listing ends it before
//! any start. A rate limit of the provider before the record ends the pass with
//! [`HOSTING_RATE_LIMIT`] in the record; one met by a dispatch call stops the dispatch calls after
//! it. `--report` writes nothing and dispatches nothing.
//!
//! Under the job budget ([`PassOptions::budget`]) the caps come from
//! [`bongos_hosted_model::budget::derive`] and the plan is the fair one. The record then also keeps
//! each start's pick, the first sighting of each waiting unit, what waits and why, and the jobs
//! live or pending. The lane records read are those of slots `1..=max(cap, high-water)`, where
//! the high-water slot is the highest one a listed run that has not completed or a task claim
//! names, so a job above a lowered cap stays in sight; lowering a cap never cancels a job.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::fan_pass::{self, FanStarted, FanWaiting};
use crate::triggers::finished_firings;
use crate::warm_pass::{self, WARM_WORKFLOW, WarmPass, WarmSeam};
use bongos_forge::{CallOptions, Forge, ForgeError, RepoRef, RunInfo};
use bongos_hosted_model::alerts::ALERTS_RECORD;
use bongos_hosted_model::budget::{Derived, derive};
use bongos_hosted_model::changed::changed_key;
use bongos_hosted_model::dispatch::{
    FairInput, Firing, Hold, KindHold, KindHoldReason, KindInput, LaneRef, ListedRun, PauseInput,
    Plan, PlanInput, RecentStart, RunEnd, RunState, VerifyState, WaitReason, WorkClass, WorkItem,
    plan, workflow_file,
};
use bongos_hosted_model::fan::FAN_FILE;
use bongos_hosted_model::generate::{
    DISPATCH_FILE, TIMER_FILE, WARM_FILE, content_hash, fan_file, header_hash, lane_file,
};
use bongos_hosted_model::note::{CLAIMED_PREFIX, claimed_name};
use bongos_hosted_model::{HostedSettings, KindShare};
use bongos_project_repo_model::authority::{EngineId, RecordKey};
use serde::{Deserialize, Serialize};

/// The engine id of the dispatcher pass, the one the generated dispatcher workflow sets.
pub use bongos_hosted_model::generate::DISPATCHER_ENGINE;
/// The `hosted/` record a pass writes.
pub const PASS_RECORD: &str = "pass";
/// The `hosted/` record of the last verify job.
pub const VERIFY_RECORD: &str = "verify";
/// The `hosted/` record of a recorded pause.
pub const PAUSE_RECORD: &str = "pause";
/// The `hosted/` record of the last pause a person or job cleared before it ended.
pub const PAUSE_CLEARED_RECORD: &str = "pause-cleared";
/// The `hosted/` records every pass reads by name: the pass, verify and pause records and the
/// alert record ([`ALERTS_RECORD`]), which the alert sync after the pass swaps at the version read.
const KNOWN_RECORDS: [&str; 5] = [
    PASS_RECORD,
    VERIFY_RECORD,
    PAUSE_RECORD,
    PAUSE_CLEARED_RECORD,
    ALERTS_RECORD,
];
/// The prefix of a firing record's name.
pub const FIRING_PREFIX: &str = "firing-";
/// The timer workflow file the chain starts.
pub const TIMER_WORKFLOW: &str = "bongos-timer.yml";

/// How many times the pass asks for one run listing when the answer is a transient error.
const RUNS_LIST_ATTEMPTS: u32 = 3;
/// The failure reason a provider's rate limit gives.
pub const HOSTING_RATE_LIMIT: &str = "HostingRateLimit";
/// How many runs of one workflow file a pass lists.
pub const RUNS_LIMIT: u32 = 50;
/// How far before a start's recorded time a run may be created and still show that start, in
/// seconds: the provider's clock and ours differ a little.
pub const START_CLOCK_SKEW_SECONDS: u64 = 60;

/// One record as read: the version a write names, and its body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stored {
    pub version: String,
    pub body: String,
}

/// The records of one fresh read; an absent key has no record.
pub type Records = HashMap<RecordKey, Stored>;

/// One write of the pass's swap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PassWrite {
    pub key: RecordKey,
    /// The version the record must have, `None` meaning it must be absent.
    pub expected: Option<String>,
    pub body: String,
}

/// The shared state as the pass uses it. Every method blocks.
pub trait PassStore {
    /// Reads `keys` from the remote itself (a fetch), never from a cache.
    fn read_fresh(&self, keys: &[RecordKey]) -> Result<Records, String>;
    /// The names of the `hosted/` records the remote held at the last fetch.
    fn list_hosted(&self) -> Result<Vec<String>, String>;
    /// Applies all writes as one atomic change, or none.
    fn swap(&self, writes: Vec<PassWrite>) -> Result<(), String>;
    /// Deletes records, each at the version given, as one atomic change.
    fn delete(&self, _keys: Vec<(RecordKey, String)>) -> Result<(), String> {
        Err("this store cannot delete records".to_string())
    }
}

/// What a seam is shown.
pub struct SeamInput<'a> {
    pub records: &'a Records,
    pub settings: &'a HostedSettings,
    pub report_only: bool,
    pub now: u64,
    /// The pass's engine id.
    pub engine: &'a str,
    pub forge: &'a dyn Forge,
    /// The repository the workflows run in.
    pub repo: &'a RepoRef,
    pub call: &'a CallOptions,
    /// The runs of every lane workflow file the pass listed; `None` when a listing was cut short
    /// (a rate limit), so no seam judges a slot dead from it.
    pub runs: Option<&'a [RunInfo]>,
    /// The hosted kinds whose lane runs the pass listed.
    pub kinds: &'a [String],
}

/// What a seam did (or, with `health_actions` off or `--report`, would do).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SeamReport {
    /// Claims given back, one line each.
    pub gave_back: Vec<String>,
    /// Runs canceled, one line each.
    pub canceled: Vec<String>,
    /// What the seam has to say, for the pass's report (and the record's `skipped`).
    pub notes: Vec<String>,
    /// The ids of the firing records the triggers seam wrote: unclaimed, to be dispatched.
    pub firings: Vec<String>,
    /// The firings the triggers seam lost: their mark was claimed, but no record was written.
    pub firings_lost: Vec<String>,
    /// The runs whose stop could not be filed: their firing records are not deleted this pass, so
    /// the next pass files them again.
    pub keep_firings: BTreeSet<u64>,
    /// The first sightings of claims whose run could not be read, as the record keeps them;
    /// `None` keeps the previous record's.
    pub claims_seen: Option<Vec<ClaimSeen>>,
    /// The first sightings of the lane refs the watchers judged ([`crate::watch`]); `None` keeps
    /// the previous record's.
    pub lanes_seen: Option<Vec<LaneSeen>>,
    /// The first sightings of the locks the health step judged; `None` keeps the previous
    /// record's.
    pub locks_seen: Option<Vec<LockSeen>>,
    /// The ids of the fan requests the fans step removed ([`crate::fan_pass::clean_up`]).
    pub fans_deleted: Vec<String>,
    /// The pool holds of dead hosted jobs the health step released, one line each.
    pub holds_released: Vec<String>,
    /// Every line the watchers raised this pass ([`crate::watch`]).
    pub watch_alerts: Vec<WatchAlert>,
    /// The keys of the watcher lines whose stop the project's triggers have fired: those fired
    /// this pass and those fired by an earlier pass whose line is still raised. The pass record
    /// keeps them, so a line fires once while it lasts.
    pub stops_fired: Vec<String>,
    /// Whether the watchers step ended having judged nothing (its declarations could not be
    /// read): what it says of the lanes is then not the whole story. See
    /// [`SeamReport::watch_complete`].
    pub watch_incomplete: bool,
}

impl SeamReport {
    /// Whether the watchers judged every lane they should have this pass: true unless the step
    /// ended early on declarations it could not read. A pass whose watchers did not run at all is
    /// complete (there was nothing to judge).
    pub fn watch_complete(&self) -> bool {
        !self.watch_incomplete
    }
}

/// One line the watchers raised.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WatchAlert {
    /// The watcher that raised it (`stall`, `overrun`).
    pub watcher: String,
    /// The hosted run it is about.
    pub run: String,
    /// The task that run works, when its lane names one.
    pub task: Option<String>,
    /// The line's key: the same for every pass that raises it.
    pub key: String,
    pub text: String,
    /// Whether it is one of the overrun watcher's hard tests (the wait or the silence).
    pub hard: bool,
}

/// The steps of a pass before the plan. Each does nothing until it is built.
pub trait PassSeams {
    /// Health: giving back dead jobs' claims.
    fn health(&mut self, _input: &SeamInput) -> SeamReport {
        SeamReport::default()
    }
    /// Fans: removing the fan requests whose driver is gone ([`crate::fan_pass::clean_up`]).
    fn fans(&mut self, _input: &SeamInput) -> SeamReport {
        SeamReport::default()
    }
    /// Watchers over the hosted lanes' progress.
    fn watchers(&mut self, _input: &SeamInput) -> SeamReport {
        SeamReport::default()
    }
    /// The trigger sweep.
    fn triggers(&mut self, _input: &SeamInput) -> SeamReport {
        SeamReport::default()
    }
    /// Merged pull requests.
    fn merged(&mut self, _input: &SeamInput) -> SeamReport {
        SeamReport::default()
    }
    /// The warm step's view of the code repositories ([`crate::warm_pass`]); `None` when the
    /// plan has no warm profile, and the pass then makes no warm call.
    fn warm(&mut self) -> Option<&mut dyn WarmSeam> {
        None
    }
    /// What the plan's fix links leave for the pass to do after its report-only return.
    fn fix_pass(&mut self) -> FixPass {
        FixPass::default()
    }
    /// The pause before the pass asks again after a transient failed listing. It does nothing
    /// until a host that can block builds it (a test never sleeps).
    fn pause(&mut self, _duration: std::time::Duration) {}
}

/// What the fix links' plan leaves for the pass to write after its report-only return.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FixPass {
    /// The changed-file records to delete, (task, record version): those of tasks finished or
    /// gone from the graph. Each is deleted alone at its version, so one that a newer write
    /// replaced fails and keeps the newer record.
    pub stale_changed: Vec<(String, String)>,
    /// What each waiting fix waits on, one text per fix (`fixes#3 waits: ...`), for the pass
    /// record and the status.
    pub waits: Vec<String>,
}

/// The seams as they are until each is built: all empty.
pub struct EmptySeams;

impl PassSeams for EmptySeams {}

/// What the picker's `explain` assigns to each hosted kind, over the records of the pass's read.
pub type Explain<'a> = dyn Fn(&Records) -> BTreeMap<String, Vec<WorkItem>> + 'a;

/// Everything a pass needs besides its store, forge and seams.
pub struct PassOptions {
    /// This engine's id; only [`DISPATCHER_ENGINE`] runs a pass.
    pub engine: String,
    pub report_only: bool,
    /// The time now, in unix seconds.
    pub now: u64,
    pub settings: HostedSettings,
    /// The hosted kinds, in table order.
    pub kinds: Vec<String>,
    /// The ids of the graph's tasks.
    pub task_ids: Vec<String>,
    /// The repository the workflows run in.
    pub repo: RepoRef,
    /// The ref the workflows are dispatched on (the host's default branch).
    pub git_ref: String,
    pub call: CallOptions,
    /// Queue names whose records the pass's read also carries to `explain`.
    pub queues: Vec<String>,
    /// The job budget (`github_lanes.job_budget`): caps come from
    /// [`bongos_hosted_model::budget::derive`], the plan is the fair one and the record keeps what
    /// waits, what is live and each start's pick. Off, the pass is as it was.
    pub budget: bool,
}

/// A start the pass made, or meant to make.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartEntry {
    pub kind: String,
    pub slot: u32,
    /// When the pass recorded it, in unix seconds.
    pub at: u64,
    /// The firing it carries, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firing: Option<String>,
    /// The unit the fair plan picked for this start (a fix item, firing or task id), for the job
    /// to take first; cleared, as the firing is, when the dispatch fails.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pick: Option<String>,
}

/// When a pass first saw a unit of work waiting, by the pass's own clock.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitSeen {
    /// The fix item, task or fan request id.
    pub id: String,
    /// Unix seconds.
    pub at: u64,
}

/// A unit the fair plan left unstarted (or a fan it started only in part), and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    pub id: String,
    /// `fix`, `finish` or `step`.
    pub class: String,
    /// The lane kind; absent for a fan request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Unix seconds it has waited since, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<u64>,
    pub reason: String,
}

/// When a pass first saw a pause record (at its version).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PauseSeen {
    pub version: String,
    pub at: u64,
}

/// When a pass first saw a claim (at its version) whose run could not be read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimSeen {
    pub task: String,
    pub version: String,
    pub at: u64,
}

/// When a pass first saw a lane ref at one commit, and what its progress looked like then; the
/// watchers judge a record's age from this, never from the runner's clock.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneSeen {
    /// `<engine>/<lane>`.
    pub lane: String,
    /// The lane ref's commit.
    pub version: String,
    /// When this reader first saw that commit, in unix seconds.
    pub at: u64,
    /// The `progress_at` the record carried (the runner's clock), compared for change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress_at: Option<i64>,
    /// When this reader first saw that `progress_at`, in unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress_seen: Option<i64>,
}

/// When a pass first saw a lock (at one holder and `taken_at`); the health step judges a lock's
/// age from this, because the dispatcher's local store starts every pass empty.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockSeen {
    /// The lock's name.
    pub name: String,
    /// The holder the lock named.
    pub holder: String,
    /// The lock record's `taken_at`.
    pub taken_at: u64,
    /// When this reader first saw that lock, in unix seconds.
    pub at: u64,
}

/// The body of `hosted/pass`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PassRecord {
    /// When the pass ran, in unix seconds.
    pub at: u64,
    /// The starts this pass made.
    #[serde(default)]
    pub started: Vec<StartEntry>,
    /// Every start, of this pass or an earlier one, still within `start_grace_minutes`: each is
    /// pending until a listed run shows it.
    #[serde(default)]
    pub pending: Vec<StartEntry>,
    #[serde(default)]
    pub gave_back: Vec<String>,
    #[serde(default)]
    pub canceled: Vec<String>,
    /// What the pass did not do, and why.
    #[serde(default)]
    pub skipped: Vec<String>,
    /// When this pass started the timer, or an earlier one still within the grace did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timer_started_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_seen: Option<PauseSeen>,
    /// First sightings of hosted claims whose run could not be read, for the health step's
    /// `unknown_run_grace_minutes`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub claims_seen: Vec<ClaimSeen>,
    /// First sightings of the hosted lane refs the watchers judged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lanes_seen: Vec<LaneSeen>,
    /// First sightings of the locks the health step judged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locks_seen: Vec<LockSeen>,
    /// Why the pass ended early ([`HOSTING_RATE_LIMIT`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    /// The firing records this pass wrote.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub firings_written: Vec<String>,
    /// The firings whose mark this pass claimed and whose record it could not write: lost.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub firings_lost: Vec<String>,
    /// The claimed firing records whose run is not live, which this pass deleted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub firings_deleted: Vec<String>,
    /// The runs of branch jobs this pass marked, each with why its dispatch failed if it did.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fan_started: Vec<FanStarted>,
    /// The fan requests the plan held back, with the cap that held each.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fan_waiting: Vec<FanWaiting>,
    /// Job budget only: the first sighting of every unit seen waiting, kept across passes, so a
    /// unit's age never depends on another reader's clock.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting_seen: Vec<UnitSeen>,
    /// Job budget only: the units the plan left waiting, with why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting: Vec<Waiting>,
    /// Job budget only: the hosted jobs live or pending (lane and branch jobs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<u32>,
    /// Job budget only: the branch jobs live or pending.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fan_live: Option<u32>,
    /// Warm profile to the tip of its warm repository's default branch at the last pass that
    /// fully evaluated it ([`crate::warm_pass`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub warm_tips: BTreeMap<String, String>,
    /// The keys of the watcher lines whose stop the project's triggers fired, while the line is
    /// still raised ([`SeamReport::stops_fired`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stops_fired: Vec<String>,
    /// What each waiting fix waits on at this pass, one text per fix.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fix_waits: Vec<String>,
    /// The kinds held by their own runs' failures, and the kinds whose start the provider refused
    /// for authentication this pass.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kind_holds: Vec<KindHold>,
    /// The ids of the listed lane runs a pass saw named by a task claim: a claim is given back
    /// once its run ends, so it is kept here to tell a run that claimed work from one that failed
    /// before any claim.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub claimed_runs: Vec<String>,
    /// Each held kind's key (the content hash of its verified lane workflow file, which pins the
    /// release and holds the definitions) when it was first held or last probed: a key that
    /// differs now gives the kind a probe start.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub hold_keys: BTreeMap<String, String>,
}

impl PassRecord {
    pub fn parse(body: &str) -> Option<PassRecord> {
        toml::from_str(body).ok()
    }

    pub fn to_toml_string(&self) -> String {
        toml::to_string(self).unwrap_or_default()
    }
}

/// The body of `hosted/verify`, as the verify job writes it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyRecord {
    #[serde(default)]
    pub nonce: String,
    #[serde(default)]
    pub passed: bool,
    /// Each check the job ran, in order, with its result.
    #[serde(default)]
    pub checks: Vec<VerifyCheck>,
    /// The header hash of each verified file, by its path in the workflow host.
    #[serde(default)]
    pub hashes: BTreeMap<String, String>,
    /// The SHA-256 of each verified file's whole content as the job read it, by its path in the
    /// workflow host: an edit that keeps the header line still changes it. A record without it
    /// (written before it was kept) verifies no file.
    #[serde(default)]
    pub contents: BTreeMap<String, String>,
}

impl VerifyRecord {
    /// The record in `body` when it answers `nonce`; a record of another nonce (another window's
    /// verify, or an earlier one) is no answer.
    pub fn for_nonce(body: &str, nonce: &str) -> Option<VerifyRecord> {
        toml::from_str::<VerifyRecord>(body)
            .ok()
            .filter(|record| record.nonce == nonce)
    }
}

/// One check of a verify job.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyCheck {
    pub name: String,
    pub passed: bool,
    /// Why it passed or failed.
    pub reason: String,
}

/// The body of `hosted/pause`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PauseRecord {
    /// When the pause ends, in unix seconds.
    pub until: u64,
    /// Why the pause was set, when the writer said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// When the pause was set, in unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<u64>,
}

/// The text a default pause (a usage limit with no reset time) puts in its reason.
pub const DEFAULT_PAUSE_MARKER: &str = "no reset time: default pause";

/// The reason a logged-out agent puts in its pause record.
pub const AGENT_LOGGED_OUT_REASON: &str = "agent logged out (replace the agent token)";

impl PauseRecord {
    /// Whether a refused agent token caused the pause.
    pub fn is_agent_logged_out(&self) -> bool {
        self.reason
            .as_deref()
            .is_some_and(|reason| reason.starts_with(AGENT_LOGGED_OUT_REASON))
    }

    /// Whether the pause ends at a reset time the usage limit stated, not at a guessed default.
    pub fn is_stated_reset(&self) -> bool {
        !self
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains(DEFAULT_PAUSE_MARKER))
    }
}

/// The body of `hosted/pause-cleared`: the pause that was cleared and who cleared it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PauseCleared {
    /// When the cleared pause would have ended, in unix seconds.
    pub until: u64,
    /// Why the cleared pause was set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// When the cleared pause was set, in unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<u64>,
    /// Who cleared it, when, and why.
    pub cleared_by: bongos_hosted_model::acted::ActedBy,
}

/// What a pass did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PassReport {
    pub plan: Plan,
    /// The starts whose dispatch call succeeded.
    pub started: Vec<StartEntry>,
    /// The starts whose dispatch call failed, with why.
    pub failed: Vec<(StartEntry, String)>,
    /// The runs of branch jobs marked, each with why its dispatch failed if it did.
    pub fan_started: Vec<FanStarted>,
    pub timer: TimerOutcome,
    pub seams: SeamReport,
    /// The record written; `None` for `--report`.
    pub record: Option<PassRecord>,
    pub failure: Option<String>,
    /// Why the verify state is not passed, when it was checked and is not.
    pub verify_note: Option<String>,
    /// The records the plan was decided on.
    pub records: Records,
    /// The lane workflows' runs as listed; empty when a listing was cut short.
    pub lane_runs: Vec<RunInfo>,
}

/// What became of the timer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum TimerOutcome {
    /// Both switches are off.
    #[default]
    NotNeeded,
    /// A timer run is queued, waiting or running, or was started within the grace.
    AlreadyWaiting,
    /// `--report`: it would have been started.
    WouldStart,
    Started,
    Failed(String),
}

/// Why a pass ended with no plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PassError {
    /// This engine is not the dispatcher.
    NotDispatcher(String),
    /// The shared state could not be read or written.
    State(String),
    /// A run listing failed: nothing was started. `timer` is what became of the timer, which a
    /// failed pass re-arms so the next pass still runs.
    RunsList {
        workflow: String,
        error: String,
        timer: TimerOutcome,
    },
}

impl std::fmt::Display for PassError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PassError::NotDispatcher(engine) => write!(
                f,
                "github dispatch runs as engine {DISPATCHER_ENGINE}, not {engine}"
            ),
            PassError::State(error) => write!(f, "the shared state: {error}; nothing was started"),
            PassError::RunsList {
                workflow,
                error,
                timer,
            } => {
                write!(
                    f,
                    "listing the runs of {workflow} failed: {error}; nothing was started"
                )?;
                match timer {
                    TimerOutcome::Started => write!(f, "; timer: started {TIMER_WORKFLOW}"),
                    TimerOutcome::WouldStart => write!(f, "; timer: would start {TIMER_WORKFLOW}"),
                    TimerOutcome::Failed(why) => write!(f, "; timer: failed: {why}"),
                    TimerOutcome::NotNeeded | TimerOutcome::AlreadyWaiting => Ok(()),
                }
            }
        }
    }
}

/// The engine id of the job of `kind` in `slot`.
pub fn slot_engine(kind: &str, slot: u32) -> String {
    format!("hosted-{kind}-{slot}")
}

/// The kind and slot of a hosted engine id (`hosted-<kind>-<slot>`, [`slot_engine`]).
pub fn engine_kind_slot(engine: &str) -> Option<(String, u32)> {
    let rest = engine.strip_prefix("hosted-")?;
    let (kind, slot) = rest.rsplit_once('-')?;
    let slot: u32 = slot.parse().ok()?;
    (!kind.is_empty()).then(|| (kind.to_string(), slot))
}

/// The unit the plan picked for `kind`'s job in `slot`, from the starts of `record` still pending:
/// that of the latest start of the slot that carries one. `None` when the slot has no such start.
pub fn pick_for(record: &PassRecord, kind: &str, slot: u32) -> Option<String> {
    record
        .pending
        .iter()
        .filter(|start| start.kind == kind && start.slot == slot)
        .filter(|start| start.pick.is_some())
        .max_by_key(|start| start.at)
        .and_then(|start| start.pick.clone())
}

/// The unit the plan picked for the job of hosted engine `engine`, read fresh from the pass
/// record. A record that is missing or cannot be read or parsed, an engine that is no hosted slot
/// and a start with no pick all give `None`: the job then takes work as it does without a plan.
pub fn planned_pick_of(store: &dyn PassStore, engine: &str) -> Option<String> {
    let (kind, slot) = engine_kind_slot(engine)?;
    let key = hosted(PASS_RECORD);
    let records = store.read_fresh(std::slice::from_ref(&key)).ok()?;
    let record = PassRecord::parse(&records.get(&key)?.body)?;
    pick_for(&record, &kind, slot)
}

/// The run name a generated lane workflow gives a run of `kind` in `slot`.
pub fn run_name(kind: &str, slot: u32) -> String {
    format!("bongos {kind}-{slot}")
}

/// The lane record key of `kind`'s job in `slot` (its one lane, `<kind>-1`).
pub fn lane_key(kind: &str, slot: u32) -> Option<RecordKey> {
    Some(RecordKey::Lane {
        engine: EngineId::new(slot_engine(kind, slot)).ok()?,
        lane: format!("{kind}-1"),
    })
}

fn hosted(name: &str) -> RecordKey {
    RecordKey::Hosted(name.to_string())
}

/// The workflow files whose verify a pass checks: the dispatcher, the timer, each kind's lane and,
/// with a hosted kind and a `caps.fan_out` above 0, the fan file.
pub fn verify_paths(kinds: &[String], fan_out: u32) -> Vec<String> {
    verify_paths_for(kinds, fan_out, false)
}

/// [`verify_paths`], with the warm file too when `warm` (the plan has a `[warm]` run).
pub fn verify_paths_for(kinds: &[String], fan_out: u32, warm: bool) -> Vec<String> {
    let mut paths = vec![DISPATCH_FILE.to_string(), TIMER_FILE.to_string()];
    paths.extend(kinds.iter().map(|kind| lane_file(kind)));
    if !kinds.is_empty() && fan_out > 0 {
        paths.push(fan_file());
    }
    if warm {
        paths.push(WARM_FILE.to_string());
    }
    paths
}

/// The key of each kind now: the content hash of its lane workflow file as the verify record
/// holds it.
pub(crate) fn lane_keys(records: &Records, kinds: &[String]) -> BTreeMap<String, String> {
    let Some(record) = records
        .get(&hosted(VERIFY_RECORD))
        .and_then(|stored| toml::from_str::<VerifyRecord>(&stored.body).ok())
    else {
        return BTreeMap::new();
    };
    kinds
        .iter()
        .filter_map(|kind| Some((kind.clone(), record.contents.get(&lane_file(kind))?.clone())))
        .collect()
}

/// The held kinds whose key now differs from the one recorded when they were held or last probed.
pub(crate) fn changed_hold_keys(
    previous: &BTreeMap<String, String>,
    current: &BTreeMap<String, String>,
) -> Vec<String> {
    previous
        .iter()
        .filter(|(kind, key)| current.get(*kind).is_some_and(|now| now != *key))
        .map(|(kind, _)| kind.clone())
        .collect()
}

/// The keys to record: one for each kind held now, kept from `previous` unless the kind is newly
/// held or its probe starts this pass.
pub(crate) fn next_hold_keys(
    previous: &BTreeMap<String, String>,
    current: &BTreeMap<String, String>,
    holds: &[KindHold],
    starts: &[bongos_hosted_model::dispatch::Start],
) -> BTreeMap<String, String> {
    holds
        .iter()
        .filter_map(|hold| {
            let probed = hold.probe && starts.iter().any(|start| start.kind == hold.kind);
            let key = match previous.get(&hold.kind) {
                Some(key) if !probed => key.clone(),
                _ => current.get(&hold.kind)?.clone(),
            };
            Some((hold.kind.clone(), key))
        })
        .collect()
}

/// The slots the plan uses of each kind: its cap, from [`derive`] under the job budget.
fn kind_caps(options: &PassOptions, derived: Option<&Derived>) -> BTreeMap<String, u32> {
    match derived {
        Some(derived) => derived
            .shares
            .iter()
            .map(|(kind, _, cap)| (kind.clone(), *cap))
            .collect(),
        None => options
            .kinds
            .iter()
            .map(|kind| (kind.clone(), options.settings.caps.kind_cap(kind)))
            .collect(),
    }
}

/// The kind and slot `rest` (`<kind>-<slot>`) names, when its kind is one of `kinds`.
fn kind_slot<'a>(rest: &str, kinds: &'a [String]) -> Option<(&'a str, u32)> {
    let (kind, slot) = rest.rsplit_once('-')?;
    let slot: u32 = slot.parse().ok()?;
    let kind = kinds.iter().find(|name| *name == kind)?;
    Some((kind.as_str(), slot))
}

/// The highest slot of each kind named by a listed run that has not completed or by a task
/// claim's engine: a job above a lowered cap is still read, so nothing loses sight of it.
pub fn high_water(records: &Records, runs: &[RunInfo], kinds: &[String]) -> BTreeMap<String, u32> {
    let mut high: BTreeMap<String, u32> = BTreeMap::new();
    let mut note = |found: Option<(&str, u32)>| {
        if let Some((kind, slot)) = found {
            let entry = high.entry(kind.to_string()).or_default();
            *entry = (*entry).max(slot);
        }
    };
    for run in runs {
        if run_state(&run.status) != RunState::Completed {
            note(
                run.name
                    .strip_prefix("bongos ")
                    .and_then(|rest| kind_slot(rest, kinds)),
            );
        }
    }
    for (key, stored) in records {
        let (RecordKey::Task(_) | RecordKey::WorkAhead(_)) = key else {
            continue;
        };
        let Ok(table) = stored.body.parse::<toml::Table>() else {
            continue;
        };
        if table.get("lane").and_then(|v| v.as_str()).is_none() {
            continue;
        }
        note(
            table
                .get("engine")
                .and_then(|v| v.as_str())
                .and_then(|engine| engine.strip_prefix("hosted-"))
                .and_then(|rest| kind_slot(rest, kinds)),
        );
    }
    high
}

/// The slots read of each kind: `1..=max(cap, high-water)`.
fn read_slots(caps: &BTreeMap<String, u32>, high: &BTreeMap<String, u32>) -> BTreeMap<String, u32> {
    caps.iter()
        .map(|(kind, cap)| {
            let high = high.get(kind).copied().unwrap_or(0);
            (kind.clone(), (*cap).max(high))
        })
        .collect()
}

/// The keys of the pass's read, with the lane records of `slots` of each kind.
fn key_set(
    options: &PassOptions,
    listed: &[String],
    slots: &BTreeMap<String, u32>,
) -> Vec<RecordKey> {
    let mut keys: Vec<RecordKey> = options
        .task_ids
        .iter()
        .map(|id| RecordKey::Task(id.clone()))
        .collect();
    // The work-ahead records of the leaves, which the health step gives back as it does a task
    // claim of a dead job.
    keys.extend(
        options
            .task_ids
            .iter()
            .map(|id| RecordKey::WorkAhead(id.clone())),
    );
    for kind in &options.kinds {
        let last = slots.get(kind).copied().unwrap_or(0);
        keys.extend((1..=last).filter_map(|slot| lane_key(kind, slot)));
    }
    let mut names: BTreeSet<String> = KNOWN_RECORDS.iter().map(|name| name.to_string()).collect();
    names.extend(listed.iter().cloned());
    keys.extend(names.iter().map(|name| hosted(name)));
    keys.extend(
        options
            .queues
            .iter()
            .map(|name| RecordKey::Queue(name.clone())),
    );
    keys
}

fn minutes_between(earlier: u64, later: u64) -> u32 {
    u32::try_from(later.saturating_sub(earlier) / 60).unwrap_or(u32::MAX)
}

/// The state a listed run's `status` stands for; one not known is taken as in progress.
pub fn run_state(status: &str) -> RunState {
    match status {
        "queued" | "requested" | "pending" => RunState::Queued,
        "waiting" => RunState::Waiting,
        "completed" => RunState::Completed,
        // `in_progress` and anything not known: taken as live, so its slot is not reused.
        _ => RunState::InProgress,
    }
}

/// When a run was created, in unix seconds; `None` when its time cannot be read.
pub fn run_created(run: &RunInfo) -> Option<u64> {
    chrono::DateTime::parse_from_rfc3339(&run.created_at)
        .ok()
        .and_then(|time| u64::try_from(time.timestamp()).ok())
}

/// Whether the lane listing `runs` shows every run of `kind` that can still be live, so that a
/// slot of `kind` with no listed live run has none. A pass lists only the newest [`RUNS_LIMIT`]
/// runs of a workflow: when that many runs of `kind` are listed, the listing is whole only if its
/// oldest readable run was created at least `timing.provider_job_limit_minutes` plus
/// `timing.queued_grace_minutes` before `now`, the longest a live run can have existed.
pub fn listing_covers(runs: &[RunInfo], kind: &str, now: u64, settings: &HostedSettings) -> bool {
    let of_kind: Vec<&RunInfo> = runs
        .iter()
        .filter(|run| {
            run.name
                .strip_prefix("bongos ")
                .and_then(|rest| rest.rsplit_once('-'))
                .is_some_and(|(listed, slot)| listed == kind && slot.parse::<u32>().is_ok())
        })
        .collect();
    if of_kind.len() < RUNS_LIMIT as usize {
        return true;
    }
    let timing = &settings.timing;
    let window = u64::from(
        timing
            .provider_job_limit_minutes
            .saturating_add(timing.queued_grace_minutes),
    ) * 60;
    of_kind
        .iter()
        .filter_map(|run| run_created(run))
        .min()
        .is_some_and(|oldest| oldest.saturating_add(window) <= now)
}

/// The age of a run in minutes; 0 when its time cannot be read (never a ghost on a guess).
fn run_age(run: &RunInfo, now: u64) -> u32 {
    chrono::DateTime::parse_from_rfc3339(&run.created_at)
        .ok()
        .and_then(|time| u64::try_from(time.timestamp()).ok())
        .map_or(0, |created| minutes_between(created, now))
}

/// How a completed run ended: a failure is `failure`, `startup_failure` or `timed_out`; a
/// cancelled run is no failure.
fn run_end(run: &RunInfo) -> RunEnd {
    if run_state(&run.status) != RunState::Completed {
        return RunEnd::Other;
    }
    match run.conclusion.as_deref() {
        Some("success") => RunEnd::Success,
        Some("failure" | "startup_failure" | "timed_out") => RunEnd::Failed,
        _ => RunEnd::Other,
    }
}

/// The claim markers (`hosted/claimed-<run id>`) of `records`: each run id with the version read.
fn claimed_markers(records: &Records) -> Vec<(String, String)> {
    records
        .iter()
        .filter_map(|(key, stored)| match key {
            RecordKey::Hosted(name) => Some((
                name.strip_prefix(CLAIMED_PREFIX)?.to_string(),
                stored.version.clone(),
            )),
            _ => None,
        })
        .collect()
}

fn listed_run(run: &RunInfo, now: u64, claimed: &BTreeSet<String>) -> ListedRun {
    let state = run_state(&run.status);
    ListedRun {
        name: run.name.clone(),
        state,
        age_minutes: run_age(run, now),
        has_job: state != RunState::Queued,
        end: run_end(run),
        claimed: claimed.contains(&run.id.to_string()),
    }
}

fn hold_text(hold: Hold) -> String {
    match hold {
        Hold::DispatchOff => "dispatch is off (switches.dispatch)".to_string(),
        Hold::VerifyNotPassed => {
            "no passed verify for the workflow files on the host (run github: set up)".to_string()
        }
        Hold::Paused { until_minutes } => {
            format!("paused for {until_minutes} more minutes by a recorded pause")
        }
        Hold::ReportOnly => "--report: nothing is dispatched".to_string(),
    }
}

/// Whether `dispatch` may be turned on: only when the verify record passed and every file the pass
/// uses is on the host as it was verified. `Err` says why not; with no verify record it may not.
pub fn may_turn_on_dispatch(
    records: &Records,
    options: &PassOptions,
    forge: &dyn Forge,
) -> Result<(), String> {
    match verify_state(records, options, forge) {
        Ok((VerifyState::Passed, _)) => Ok(()),
        Ok((VerifyState::NotPassed, note)) => {
            Err(note.unwrap_or_else(|| "the verify did not pass".into()))
        }
        Err(error) => Err(format!("the files on the host could not be read: {error}")),
    }
}

/// The verify state of the files on the host: passed when the verify record passed and each file
/// the pass uses, read from the host, has the header hash and the whole-content hash it verified.
pub fn verify_state(
    records: &Records,
    options: &PassOptions,
    forge: &dyn Forge,
) -> Result<(VerifyState, Option<String>), ForgeError> {
    verify_state_for(records, options, forge, false)
}

/// [`verify_state`], with the warm file among the verified files when `warm`.
fn verify_state_for(
    records: &Records,
    options: &PassOptions,
    forge: &dyn Forge,
    warm: bool,
) -> Result<(VerifyState, Option<String>), ForgeError> {
    let Some(record) = records
        .get(&hosted(VERIFY_RECORD))
        .and_then(|stored| toml::from_str::<VerifyRecord>(&stored.body).ok())
    else {
        return Ok((VerifyState::NotPassed, Some("no verify record".into())));
    };
    if !record.passed {
        return Ok((
            VerifyState::NotPassed,
            Some("the last verify failed".into()),
        ));
    }
    // The plan's own fan cap: derived under the job budget.
    let fan_out = if options.budget {
        derive(&options.settings, &options.kinds).fan_out.number
    } else {
        options.settings.caps.fan_out
    };
    for path in verify_paths_for(&options.kinds, fan_out, warm) {
        let (Some(verified), Some(verified_content)) =
            (record.hashes.get(&path), record.contents.get(&path))
        else {
            return Ok((
                VerifyState::NotPassed,
                Some(format!("{path} was not verified")),
            ));
        };
        let file = match forge.file_view(&options.call, &options.repo, &path, &options.git_ref) {
            Ok(file) => file,
            Err(error @ ForgeError::RateLimited { .. }) => return Err(error),
            Err(error) => {
                return Ok((
                    VerifyState::NotPassed,
                    Some(format!("{path} could not be read: {error}")),
                ));
            }
        };
        if header_hash(&file.text) != Some(verified.as_str())
            || content_hash(&file.text) != *verified_content
        {
            return Ok((
                VerifyState::NotPassed,
                Some(format!("{path} changed since it was verified")),
            ));
        }
    }
    Ok((VerifyState::Passed, None))
}

/// The firings no job has claimed yet, by id.
fn unclaimed_firings(records: &Records) -> Vec<Firing> {
    let mut firings: Vec<Firing> = records
        .iter()
        .filter_map(|(key, stored)| {
            let RecordKey::Hosted(name) = key else {
                return None;
            };
            let id = name.strip_prefix(FIRING_PREFIX)?;
            let table: toml::Table = stored.body.parse().ok()?;
            (!table.contains_key("claimed")).then(|| Firing::new(id))
        })
        .collect();
    firings.sort_by(|a, b| a.id.cmp(&b.id));
    firings
}

fn holds_task(records: &Records, kind: &str, slot: u32) -> bool {
    lane_key(kind, slot)
        .and_then(|key| records.get(&key))
        .and_then(|stored| stored.body.parse::<toml::Table>().ok())
        .is_some_and(|table| table.get("task").and_then(|v| v.as_str()).is_some())
}

fn class_text(class: WorkClass) -> &'static str {
    match class {
        WorkClass::Fix => "fix",
        WorkClass::Finish => "finish",
        WorkClass::Step => "step",
    }
}

fn wait_text(reason: WaitReason, kind: Option<&str>) -> String {
    match (reason, kind) {
        (WaitReason::KindCapFull, Some(kind)) => format!("cap of {kind} is full"),
        (WaitReason::KindCapFull, None) => "its cap is full".to_string(),
        (WaitReason::FanOutFull, _) => "fan_out is full".to_string(),
        (WaitReason::LanesRoomFull, _) => "the lanes' room is full".to_string(),
        (WaitReason::KeptForMinimums, _) => {
            "the room left is kept for other kinds' minimums".to_string()
        }
        (WaitReason::FanRoomFull, _) => "total is full".to_string(),
        (WaitReason::KindHeld, Some(kind)) => {
            format!("kind {kind} is held: its runs keep failing before a claim")
        }
        (WaitReason::KindHeld, None) => "its kind is held".to_string(),
    }
}

/// The plan's waits as the record keeps them, each with its class and age.
fn waiting_of(input: &PlanInput, planned: &Plan) -> Vec<Waiting> {
    planned
        .waits
        .iter()
        .map(|wait| {
            let (class, since) = match &wait.kind {
                Some(kind) => input
                    .kinds
                    .iter()
                    .find(|k| &k.name == kind)
                    .and_then(|k| k.explain.iter().find(|item| item.id == wait.id))
                    // A unit of the kind that is no work item is its pending firing.
                    .map_or((WorkClass::Finish, None), |item| (item.class, item.since)),
                None => input
                    .fans
                    .iter()
                    .find(|demand| demand.id == wait.id)
                    .map_or((WorkClass::Step, None), |demand| {
                        (demand.class, demand.since)
                    }),
            };
            Waiting {
                id: wait.id.clone(),
                class: class_text(class).to_string(),
                kind: wait.kind.clone(),
                since,
                reason: wait_text(wait.reason, wait.kind.as_deref()),
            }
        })
        .collect()
}

/// The lane jobs live or pending: every slot a listed run that has not completed names (a ghost
/// run excepted), above a lowered cap too, and every pending start no run shows yet.
fn live_lane_jobs(
    input: &PlanInput,
    planned: &Plan,
    pending: &[StartEntry],
    kinds: &[String],
) -> u32 {
    let mut live: BTreeSet<(String, u32)> = BTreeSet::new();
    for run in &input.runs {
        if run.state == RunState::Completed
            || planned
                .ghosts
                .iter()
                .any(|ghost| ghost.run_name == run.name)
        {
            continue;
        }
        if let Some((kind, slot)) = run
            .name
            .strip_prefix("bongos ")
            .and_then(|rest| kind_slot(rest, kinds))
        {
            live.insert((kind.to_string(), slot));
        }
    }
    live.extend(pending.iter().map(|start| (start.kind.clone(), start.slot)));
    u32::try_from(live.len()).unwrap_or(u32::MAX)
}

/// The lane jobs the plan counts as holding a job before it starts any: the listed runs not
/// completed (a ghost excepted) and the pending starts no listed run shows yet.
fn occupied_lane_jobs(
    options: &PassOptions,
    runs: &[ListedRun],
    carried: &[StartEntry],
    ghosts: &[bongos_hosted_model::dispatch::Ghost],
) -> u32 {
    let slot_of = |name: &str| -> Option<(String, u32)> {
        let (kind, slot) = name.strip_prefix("bongos ")?.rsplit_once('-')?;
        let slot = slot.parse().ok()?;
        options
            .kinds
            .iter()
            .any(|known| known == kind)
            .then(|| (kind.to_string(), slot))
    };
    let mut occupied: BTreeSet<(String, u32)> = BTreeSet::new();
    let mut listed: BTreeSet<(String, u32)> = BTreeSet::new();
    for run in runs.iter().filter(|run| run.state != RunState::Completed) {
        let Some(slot) = slot_of(&run.name) else {
            continue;
        };
        listed.insert(slot.clone());
        if !ghosts
            .iter()
            .any(|ghost| ghost.kind == slot.0 && ghost.slot == slot.1)
        {
            occupied.insert(slot);
        }
    }
    for start in carried {
        let slot = (start.kind.clone(), start.slot);
        if !listed.contains(&slot) && options.kinds.contains(&start.kind) {
            occupied.insert(slot);
        }
    }
    u32::try_from(occupied.len()).unwrap_or(u32::MAX)
}

/// The recorded pause as the plan sees it: the pause record of `records`, first seen as `seen`
/// says (the pass record's `pause_seen`); `None` with no pause record, or one that does not parse.
pub fn pause_input(records: &Records, seen: Option<&PauseSeen>, now: u64) -> Option<PauseInput> {
    records
        .get(&hosted(PAUSE_RECORD))
        .and_then(|stored| toml::from_str::<PauseRecord>(&stored.body).ok())
        .zip(seen)
        .map(|(record, seen)| PauseInput {
            ends_in_minutes: (record.until as i64 - now as i64 + 59).div_euclid(60),
            first_seen_age_minutes: minutes_between(seen.at, now),
            stated_reset: record.is_stated_reset(),
            agent_logged_out: record.is_agent_logged_out(),
        })
}

/// Runs one pass.
pub fn run_pass(
    store: &dyn PassStore,
    forge: &dyn Forge,
    seams: &mut dyn PassSeams,
    explain: &Explain,
    options: &PassOptions,
) -> Result<PassReport, PassError> {
    if options.engine != DISPATCHER_ENGINE {
        return Err(PassError::NotDispatcher(options.engine.clone()));
    }
    let now = options.now;
    let settings = &options.settings;
    let timing = &settings.timing;
    // Under the job budget every cap comes from the derivation.
    let derived = options.budget.then(|| derive(settings, &options.kinds));
    let caps = kind_caps(options, derived.as_ref());
    let mut slots = caps.clone();

    // A fresh read fetches; the list then sees the records that fetch mirrored, and the read of
    // the whole key set is the one the pass decides on.
    let first = store
        .read_fresh(&key_set(options, &[], &slots))
        .map_err(PassError::State)?;
    let listed = store.list_hosted().map_err(PassError::State)?;
    let mut records = if listed
        .iter()
        .all(|name| KNOWN_RECORDS.contains(&name.as_str()))
    {
        first
    } else {
        store
            .read_fresh(&key_set(options, &listed, &slots))
            .map_err(PassError::State)?
    };

    // The lane workflows' runs as listed, for the seams.
    let mut lane_runs: Vec<RunInfo> = Vec::new();
    // Name and creation time (unix seconds) of every listed run whose time can be read.
    let mut created: Vec<(String, u64)> = Vec::new();
    let mut timer_live = false;
    // The ids of the runs listed as not completed, for the claimed firings' liveness.
    let mut live_run_ids: Vec<String> = Vec::new();
    let mut workflows: Vec<String> = options.kinds.iter().map(|k| workflow_file(k)).collect();
    workflows.push(TIMER_WORKFLOW.to_string());
    let mut rate_limited = false;
    // The timer is re-armed when a listing fails for good, on the normal path's condition.
    let early_timer_stamp = records
        .get(&hosted(PASS_RECORD))
        .and_then(|stored| PassRecord::parse(&stored.body))
        .and_then(|record| record.timer_started_at);
    // A timer armed less than the environment's wait ago still waits; after that it has fired, so
    // the pass it started (10 minutes plus startup later) must arm the next one.
    let early_timer_pending =
        early_timer_stamp.filter(|at| minutes_between(*at, now) < timing.timer_minutes);
    for workflow in &workflows {
        let mut attempt = 1;
        let listing = loop {
            match forge.runs_list(&options.call, &options.repo, workflow, RUNS_LIMIT) {
                Err(ForgeError::Offline) if attempt < RUNS_LIST_ATTEMPTS => {
                    seams.pause(crate::retry::BACKOFF * attempt);
                    attempt += 1;
                }
                other => break other,
            }
        };
        match listing {
            Ok(list) => {
                if workflow == TIMER_WORKFLOW {
                    // Queued or waiting is armed. An in-progress run is past its wait: it is the
                    // one dispatching this pass once its stamp is old, so it is not armed then.
                    timer_live = list.iter().any(|run| match run_state(&run.status) {
                        RunState::Completed => false,
                        RunState::InProgress => {
                            early_timer_stamp.is_none() || early_timer_pending.is_some()
                        }
                        _ => true,
                    });
                } else {
                    live_run_ids.extend(
                        list.iter()
                            .filter(|run| run_state(&run.status) != RunState::Completed)
                            .map(|run| run.id.to_string()),
                    );
                    lane_runs.extend(list.iter().cloned());
                    created.extend(
                        list.iter()
                            .filter_map(|run| Some((run.name.clone(), run_created(run)?))),
                    );
                }
            }
            Err(ForgeError::RateLimited { .. }) => {
                rate_limited = true;
                break;
            }
            Err(error) => {
                let switch_on = settings.switches.dispatch || settings.switches.health_actions;
                let timer = match (
                    switch_on && early_timer_pending.is_none(),
                    options.report_only,
                ) {
                    (false, _) => TimerOutcome::NotNeeded,
                    (true, true) => TimerOutcome::WouldStart,
                    (true, false) => match forge.workflow_dispatch(
                        &options.call,
                        &options.repo,
                        TIMER_WORKFLOW,
                        &options.git_ref,
                        &[],
                    ) {
                        Ok(()) => TimerOutcome::Started,
                        Err(timer_error) => TimerOutcome::Failed(timer_error.to_string()),
                    },
                };
                return Err(PassError::RunsList {
                    workflow: workflow.clone(),
                    error: error.to_string(),
                    timer,
                });
            }
        }
    }
    // Under the job budget a job above a lowered cap is still read: its lane record joins the
    // read, so the plan and the health step see it.
    if options.budget {
        let wanted = read_slots(&caps, &high_water(&records, &lane_runs, &options.kinds));
        if wanted != slots {
            slots = wanted;
            records = store
                .read_fresh(&key_set(options, &listed, &slots))
                .map_err(PassError::State)?;
        }
    }
    let records = records;
    let previous_stored = records.get(&hosted(PASS_RECORD));
    let previous = previous_stored
        .and_then(|stored| PassRecord::parse(&stored.body))
        .unwrap_or_default();
    // The lane runs that claimed work: those a claim names now, those whose claim left its
    // marker (a claim given back between two passes), and those an earlier pass saw named, kept
    // while listed.
    let markers = claimed_markers(&records);
    let mut claimed: BTreeSet<String> = previous.claimed_runs.iter().cloned().collect();
    claimed.extend(crate::health::claimed_run_ids(&records));
    claimed.extend(markers.iter().map(|(run_id, _)| run_id.clone()));
    if !rate_limited {
        claimed.retain(|id| lane_runs.iter().any(|run| run.id.to_string() == *id));
    }
    // The runs of every generated workflow file the pass starts.
    let runs: Vec<ListedRun> = lane_runs
        .iter()
        .map(|run| listed_run(run, now, &claimed))
        .collect();

    // The warm runs, listed once beside the lane lists when the plan has a warm profile. A failed
    // or rate-limited listing means no warm decision and the unmodified total cap.
    let warm_on = seams.warm().is_some_and(|warm| !warm.profiles().is_empty());
    let mut warm_runs: Option<Vec<RunInfo>> = None;
    let mut warm_problems: Vec<String> = Vec::new();
    if warm_on && !rate_limited {
        match forge.runs_list(&options.call, &options.repo, WARM_WORKFLOW, RUNS_LIMIT) {
            Ok(list) => warm_runs = Some(list),
            Err(error) => warm_problems.push(format!(
                "warm: listing the runs of {WARM_WORKFLOW} failed: {error}; no warm start this pass"
            )),
        }
    }

    let seam_input = SeamInput {
        records: &records,
        settings,
        report_only: options.report_only,
        now,
        engine: &options.engine,
        forge,
        repo: &options.repo,
        call: &options.call,
        runs: (!rate_limited).then_some(lane_runs.as_slice()),
        kinds: &options.kinds,
    };
    let mut seam = SeamReport::default();
    for report in [
        seams.health(&seam_input),
        seams.fans(&seam_input),
        seams.watchers(&seam_input),
        seams.triggers(&seam_input),
        seams.merged(&seam_input),
    ] {
        seam.gave_back.extend(report.gave_back);
        seam.canceled.extend(report.canceled);
        seam.notes.extend(report.notes);
        seam.firings.extend(report.firings);
        seam.firings_lost.extend(report.firings_lost);
        seam.keep_firings.extend(report.keep_firings);
        if report.claims_seen.is_some() {
            seam.claims_seen = report.claims_seen;
        }
        if report.lanes_seen.is_some() {
            seam.lanes_seen = report.lanes_seen;
        }
        if report.locks_seen.is_some() {
            seam.locks_seen = report.locks_seen;
        }
        seam.fans_deleted.extend(report.fans_deleted);
        seam.holds_released.extend(report.holds_released);
        seam.watch_alerts.extend(report.watch_alerts);
        seam.stops_fired.extend(report.stops_fired);
        seam.watch_incomplete |= report.watch_incomplete;
    }

    // A claim the health step gave back is free now: the plan reads the records again.
    let reread;
    let records = if seam.gave_back.is_empty() {
        &records
    } else {
        reread = store
            .read_fresh(&key_set(options, &listed, &slots))
            .map_err(PassError::State)?;
        &reread
    };
    let mut explained = explain(records);
    // The fan requests still standing, oldest first: what the fans step removed asks for nothing.
    let (mut fans, fan_notes) = fan_pass::listed_fans(records);
    fans.retain(|fan| !seam.fans_deleted.contains(&fan.id));
    let mut report = PassReport {
        records: records.clone(),
        lane_runs: if rate_limited { Vec::new() } else { lane_runs },
        seams: seam,
        ..PassReport::default()
    };

    let verify = if !rate_limited && settings.switches.dispatch {
        match verify_state_for(&records, options, forge, warm_on) {
            Ok((state, note)) => {
                report.verify_note = note;
                state
            }
            Err(_) => {
                rate_limited = true;
                VerifyState::NotPassed
            }
        }
    } else {
        VerifyState::NotPassed
    };

    // Pending starts of earlier passes: within the grace and not yet listed.
    let carried: Vec<StartEntry> = previous
        .pending
        .iter()
        .filter(|start| minutes_between(start.at, now) <= timing.start_grace_minutes)
        .filter(|start| {
            // Every job of a slot has the same name, so only a run created at or after the
            // start (within the clock skew) shows it; an older run of the slot does not.
            let name = run_name(&start.kind, start.slot);
            let earliest = start.at.saturating_sub(START_CLOCK_SKEW_SECONDS);
            !created
                .iter()
                .any(|(listed, at)| *listed == name && *at >= earliest)
        })
        .cloned()
        .collect();
    let timer_pending = previous
        .timer_started_at
        .filter(|at| minutes_between(*at, now) < timing.timer_minutes);

    let pause_stored = records.get(&hosted(PAUSE_RECORD));
    let pause_seen = pause_stored.map(|stored| match &previous.pause_seen {
        Some(seen) if seen.version == stored.version => seen.clone(),
        _ => PauseSeen {
            version: stored.version.clone(),
            at: now,
        },
    });
    let pause = pause_input(&records, pause_seen.as_ref(), now);

    // Under the job budget each unit's age is its first sighting by a pass, kept in the record.
    let mut waiting_seen: Vec<UnitSeen> = Vec::new();
    let mut seen_at = |id: &str| -> u64 {
        if let Some(seen) = waiting_seen.iter().find(|seen| seen.id == id) {
            return seen.at;
        }
        let at = previous
            .waiting_seen
            .iter()
            .find(|seen| seen.id == id)
            .map_or(now, |seen| seen.at);
        waiting_seen.push(UnitSeen {
            id: id.to_string(),
            at,
        });
        at
    };
    let kinds: Vec<KindInput> = options
        .kinds
        .iter()
        .map(|kind| {
            let cap = caps.get(kind).copied().unwrap_or(0);
            let mut explain = explained.remove(kind).unwrap_or_default();
            if options.budget {
                for item in explain
                    .iter_mut()
                    .filter(|item| item.ready() && !item.id.is_empty())
                {
                    let at = seen_at(&item.id);
                    item.since = item.since.or(Some(at));
                }
            }
            KindInput {
                name: kind.clone(),
                cap,
                explain,
                lanes: (1..=slots.get(kind).copied().unwrap_or(cap))
                    .map(|slot| LaneRef {
                        slot,
                        holds_task: holds_task(&records, kind, slot),
                    })
                    .collect(),
            }
        })
        .collect();
    let mut fan_demands = fan_pass::demands(&fans);
    if options.budget {
        for demand in &mut fan_demands {
            let at = seen_at(&demand.id);
            demand.since = demand.since.or(Some(at));
        }
    }
    let warm_live = warm_runs.as_deref().map_or(0, warm_pass::live_runs);
    // A live warm run holds a job of the budget too: off the lanes' room first, then the fans'.
    let fair = derived.as_ref().map(|derived| FairInput {
        now,
        aging_minutes: settings.caps.aging_minutes,
        lanes_room: derived.lanes_room.saturating_sub(warm_live),
        fan_room: derived
            .fan_room
            .number
            .saturating_sub(warm_live.saturating_sub(derived.lanes_room)),
        minimums: derived
            .shares
            .iter()
            .filter_map(|(kind, share, _)| match share {
                KindShare::Min(count) => Some((kind.clone(), *count)),
                _ => None,
            })
            .collect(),
    });
    let current_keys = lane_keys(&records, &options.kinds);
    let input = PlanInput {
        kinds,
        runs,
        recent_starts: carried
            .iter()
            .map(|start| RecentStart {
                kind: start.kind.clone(),
                slot: start.slot,
                age_minutes: minutes_between(start.at, now),
            })
            .collect(),
        firings: {
            let mut firings = unclaimed_firings(&records);
            for id in &report.seams.firings {
                if !firings.iter().any(|firing| firing.id == *id) {
                    firings.push(Firing::new(id.clone()));
                }
            }
            // A firing a still-pending start carries is already dispatched; its job will claim it.
            firings.retain(|firing| {
                !carried
                    .iter()
                    .any(|start| start.firing.as_deref() == Some(firing.id.as_str()))
            });
            firings.sort_by(|a, b| a.id.cmp(&b.id));
            firings
        },
        // A live warm run holds a job: lanes never take its slot.
        total_cap: derived
            .as_ref()
            .map_or(settings.caps.total, |derived| derived.total.number)
            .saturating_sub(warm_live),
        trigger_kind: settings.trigger_kind.clone(),
        switches: settings.switches,
        start_grace_minutes: timing.start_grace_minutes,
        queued_grace_minutes: timing.queued_grace_minutes,
        max_pause_minutes: timing.max_pause_minutes,
        verify,
        pause,
        // `--report` plans as a pass would, to say what it would start; nothing is dispatched.
        report_only: rate_limited,
        fans: fan_demands,
        fan_live: fan_pass::live(&fans),
        fan_cap: derived
            .as_ref()
            .map_or(settings.caps.fan_out, |derived| derived.fan_out.number),
        fair,
        max_failed_starts: timing.max_failed_starts,
        hold_cool_down_minutes: bongos_hosted_model::dispatch::HOLD_COOL_DOWN_MINUTES,
        changed_kinds: changed_hold_keys(&previous.hold_keys, &current_keys),
    };
    let mut planned = if rate_limited {
        Plan::default()
    } else {
        plan(&input)
    };
    if rate_limited {
        report.failure = Some(HOSTING_RATE_LIMIT.to_string());
    }

    // The starts, each with the firing the plan consumed for it (the first start of the trigger
    // kind when the plan fired one).
    // Under the fair plan a firing goes with the start its pick names.
    let mut fired = planned.fired.iter().peekable();
    let starts: Vec<StartEntry> = planned
        .starts
        .iter()
        .map(|start| {
            let pick = planned
                .picks
                .iter()
                .find(|pick| pick.kind == start.kind && pick.slot == start.slot)
                .map(|pick| pick.id.clone());
            let firing = if input.fair.is_some() {
                pick.as_ref().and_then(|id| {
                    planned
                        .fired
                        .iter()
                        .find(|firing| &firing.id == id)
                        .map(|firing| firing.id.clone())
                })
            } else if let Some(trigger) = settings.trigger_kind.as_deref() {
                fired
                    .next_if(|firing| firing.kind_or(trigger) == start.kind)
                    .map(|firing| firing.id.clone())
            } else {
                None
            };
            StartEntry {
                kind: start.kind.clone(),
                slot: start.slot,
                at: now,
                firing,
                pick,
            }
        })
        .collect();

    let switch_on = settings.switches.dispatch || settings.switches.health_actions;
    let timer_wanted = switch_on && !timer_live && timer_pending.is_none() && !rate_limited;
    report.timer = match (switch_on, timer_wanted, options.report_only) {
        (true, _, _) if rate_limited => {
            TimerOutcome::Failed("not started: the provider's rate limit".into())
        }
        (false, _, _) => TimerOutcome::NotNeeded,
        (true, false, _) => TimerOutcome::AlreadyWaiting,
        (true, true, true) => TimerOutcome::WouldStart,
        (true, true, false) => TimerOutcome::Started,
    };

    let mut skipped = Vec::new();
    if let Some(hold) = planned.held {
        skipped.push(hold_text(hold));
    }
    skipped.extend(planned.kind_holds.iter().map(KindHold::text));
    if let Some(note) = &report.verify_note
        && planned.held == Some(Hold::VerifyNotPassed)
    {
        skipped.push(format!("verify: {note}"));
    }
    for ghost in &planned.ghosts {
        skipped.push(format!(
            "ghost run {}: queued with no job past queued_grace_minutes",
            ghost.run_name
        ));
    }
    if rate_limited {
        skipped.push("the provider's rate limit ended the pass".to_string());
    }
    skipped.extend(report.seams.notes.iter().cloned());
    skipped.extend(fan_notes.iter().cloned());
    report.seams.notes.extend(fan_notes);
    let fan_waiting: Vec<FanWaiting> = planned
        .fan_waits
        .iter()
        .map(|(request, cap)| FanWaiting {
            request: request.clone(),
            cap: cap.clone(),
        })
        .collect();

    // The warm step, after the lane starts: it takes a job only when one is left free. It
    // dispatches before the record (which keeps its tips), so a crash in between costs one extra
    // warm run, which hits exactly and stops. Nothing is held back on a held pass.
    skipped.extend(warm_problems.iter().cloned());
    report.seams.notes.extend(warm_problems);
    let mut warm_tips = previous.warm_tips.clone();
    if let Some(runs) = &warm_runs
        && planned.held.is_none()
        && !rate_limited
        && let Some(seam) = seams.warm()
    {
        let fan_jobs = input.fan_live
            + input
                .fans
                .iter()
                .filter(|demand| planned.fan_starts.contains(&demand.id))
                .map(|demand| demand.wanted)
                .sum::<u32>();
        let used = occupied_lane_jobs(options, &input.runs, &carried, &planned.ghosts)
            + u32::try_from(planned.starts.len()).unwrap_or(u32::MAX)
            + fan_jobs;
        let outcome = warm_pass::run(
            seam,
            &WarmPass {
                forge,
                repo: &options.repo,
                call: &options.call,
                git_ref: &options.git_ref,
                now,
                runs,
                recorded_tips: &previous.warm_tips,
                free_jobs: derived
                    .as_ref()
                    .map_or(settings.caps.total, |derived| derived.total.number)
                    .saturating_sub(warm_pass::live_runs(runs))
                    .saturating_sub(used),
                report_only: options.report_only,
            },
        );
        skipped.extend(outcome.problems);
        report.seams.notes.extend(outcome.notes);
        warm_tips = outcome.tips;
    }

    if options.report_only {
        if planned.held.is_none() {
            planned.held = Some(Hold::ReportOnly);
        }
        report.plan = planned;
        return Ok(report);
    }

    // The claimed firing records whose run is not live. A listing that stopped at a rate limit is
    // incomplete: nothing is judged finished on it.
    let finished = if rate_limited {
        Vec::new()
    } else {
        finished_firings(&records, &live_run_ids, &report.seams.keep_firings)
    };
    // The deletion comes first so the pass record names only the records that are gone; a failed
    // one is noted and tried again by the next pass.
    let mut deleted = Vec::new();
    if !finished.is_empty() {
        let names: Vec<String> = finished.iter().map(|(name, _)| name.clone()).collect();
        let keys = finished
            .into_iter()
            .map(|(name, version)| (hosted(&name), version))
            .collect();
        match store.delete(keys) {
            Ok(()) => deleted = names,
            Err(error) => {
                let note = format!("claimed firing records were not deleted: {error}");
                skipped.push(note.clone());
                report.seams.notes.push(note);
            }
        }
    }
    // The stale changed-file records, each deleted alone at the version the plan read; a failed
    // delete is noted and the next pass, which still sees the record, tries again.
    let fix_pass = seams.fix_pass();
    for (task, version) in fix_pass.stale_changed {
        if let Err(error) = store.delete(vec![(changed_key(&task), version)]) {
            let note = format!("the changed-file record of {task} was not deleted: {error}");
            skipped.push(note.clone());
            report.seams.notes.push(note);
        }
    }
    // Each fan the plan started is marked by a swap before the record and before its dispatch:
    // a pass that dies after the mark leaves the indexes `dispatched`, which the driver's grace
    // rule recovers.
    let (mut fan_started, mark_notes) = fan_pass::mark_parts(
        store,
        forge,
        options,
        &fans,
        &planned.fan_starts,
        &planned.fan_counts,
    );
    skipped.extend(mark_notes.iter().cloned());
    report.seams.notes.extend(mark_notes);
    let mut pending = carried;
    pending.extend(starts.iter().cloned());
    let (waiting, live, fan_live) = if options.budget {
        let lane_live = live_lane_jobs(&input, &planned, &pending, &options.kinds);
        let fan_live = input.fan_live.saturating_add(
            fan_started
                .iter()
                .map(|fan| u32::try_from(fan.indexes.len()).unwrap_or(u32::MAX))
                .fold(0u32, u32::saturating_add),
        );
        (
            waiting_of(&input, &planned),
            Some(lane_live.saturating_add(fan_live)),
            Some(fan_live),
        )
    } else {
        (Vec::new(), None, None)
    };
    let record = PassRecord {
        at: now,
        started: starts.clone(),
        pending,
        gave_back: report.seams.gave_back.clone(),
        canceled: report.seams.canceled.clone(),
        skipped,
        timer_started_at: if timer_wanted {
            Some(now)
        } else {
            // A timer still waiting keeps the previous stamp, even a stale one, so its own
            // pass later sees a stamp and does not count itself as waiting.
            timer_pending.or(if timer_live {
                previous.timer_started_at
            } else {
                None
            })
        },
        pause_seen,
        claims_seen: report
            .seams
            .claims_seen
            .clone()
            .unwrap_or_else(|| previous.claims_seen.clone()),
        lanes_seen: report
            .seams
            .lanes_seen
            .clone()
            .unwrap_or_else(|| previous.lanes_seen.clone()),
        locks_seen: report
            .seams
            .locks_seen
            .clone()
            .unwrap_or_else(|| previous.locks_seen.clone()),
        failure: report.failure.clone(),
        firings_written: report.seams.firings.clone(),
        firings_lost: report.seams.firings_lost.clone(),
        firings_deleted: deleted,
        fan_started: fan_started.clone(),
        fan_waiting,
        waiting_seen,
        waiting,
        live,
        fan_live,
        warm_tips,
        stops_fired: report.seams.stops_fired.clone(),
        fix_waits: fix_pass.waits,
        kind_holds: planned.kind_holds.clone(),
        claimed_runs: claimed.into_iter().collect(),
        hold_keys: next_hold_keys(
            &previous.hold_keys,
            &current_keys,
            &planned.kind_holds,
            &planned.starts,
        ),
    };
    store
        .swap(vec![PassWrite {
            key: hosted(PASS_RECORD),
            expected: previous_stored.map(|stored| stored.version.clone()),
            body: record.to_toml_string(),
        }])
        .map_err(PassError::State)?;
    // The record now names every marked run that is still listed (the rest no pass needs): the
    // markers go. A failed delete is noted and the next pass, which reads them again, retries.
    if !markers.is_empty() {
        let keys = markers
            .into_iter()
            .map(|(run_id, version)| (hosted(&claimed_name(&run_id)), version))
            .collect();
        if let Err(error) = store.delete(keys) {
            report
                .seams
                .notes
                .push(format!("claim markers were not deleted: {error}"));
        }
    }
    report.record = Some(record);
    report.plan = planned;

    // The dispatch calls, after the record of what they start: the fans first, as the plan
    // served them first.
    let mut limited = false;
    // The kinds whose start the provider refused for authentication.
    let mut refused: Vec<String> = Vec::new();
    if let Some(failure) = fan_pass::dispatch(forge, options, &fans, &mut fan_started, &mut limited)
    {
        report.failure = Some(failure);
    }
    report.fan_started = fan_started;
    for start in starts {
        if limited {
            report
                .failed
                .push((start, "not dispatched: the provider's rate limit".into()));
            continue;
        }
        let mut inputs = vec![("slot".to_string(), start.slot.to_string())];
        if let Some(firing) = &start.firing {
            inputs.push(("firing".to_string(), firing.clone()));
        }
        match forge.workflow_dispatch(
            &options.call,
            &options.repo,
            &workflow_file(&start.kind),
            &options.git_ref,
            &inputs,
        ) {
            Ok(()) => report.started.push(start),
            Err(error) => {
                if matches!(error, ForgeError::RateLimited { .. }) {
                    limited = true;
                    report.failure = Some(HOSTING_RATE_LIMIT.to_string());
                }
                if matches!(error, ForgeError::Denied | ForgeError::Forbidden)
                    && !refused.contains(&start.kind)
                {
                    refused.push(start.kind.clone());
                }
                report.failed.push((start, error.to_string()));
            }
        }
    }
    release_failed_firings(store, &mut report, &refused);
    if report.timer == TimerOutcome::Started {
        if limited {
            report.timer = TimerOutcome::Failed("not dispatched: the provider's rate limit".into());
        } else if let Err(error) = forge.workflow_dispatch(
            &options.call,
            &options.repo,
            TIMER_WORKFLOW,
            &options.git_ref,
            &[],
        ) {
            if matches!(error, ForgeError::RateLimited { .. }) {
                report.failure = Some(HOSTING_RATE_LIMIT.to_string());
            }
            report.timer = TimerOutcome::Failed(error.to_string());
        }
    }
    Ok(report)
}

/// A start whose dispatch failed stays pending (its slot counts until the grace ends), but its
/// firing was never handed to a job: the record is rewritten without the firing, so the next pass
/// dispatches it again. A failed rewrite leaves the firing held until the grace ends. A fan whose
/// dispatch failed is noted in the same rewrite, so the record says why its round has no run. So is
/// each kind of `refused`, whose start the provider refused for authentication.
fn release_failed_firings(store: &dyn PassStore, report: &mut PassReport, refused: &[String]) {
    let Some(mut record) = report.record.clone() else {
        return;
    };
    let mut changed = false;
    for kind in refused {
        record.kind_holds.push(KindHold {
            kind: kind.clone(),
            failed: 0,
            reason: KindHoldReason::AuthRefused,
            newest_failed_age_minutes: 0,
            probe: false,
        });
        record.skipped.push(
            record
                .kind_holds
                .last()
                .map(KindHold::text)
                .unwrap_or_default(),
        );
        changed = true;
    }
    for failed in report.fan_started.iter().filter(|fan| fan.failed.is_some()) {
        for entry in record
            .fan_started
            .iter_mut()
            .filter(|entry| entry.request == failed.request && entry.round == failed.round)
        {
            entry.failed = failed.failed.clone();
            changed = true;
        }
    }
    for (failed, _) in &report.failed {
        if failed.firing.is_none() && failed.pick.is_none() {
            continue;
        }
        for pending in record.pending.iter_mut().filter(|pending| {
            pending.kind == failed.kind && pending.slot == failed.slot && pending.at == failed.at
        }) {
            pending.firing = None;
            pending.pick = None;
            changed = true;
        }
    }
    if !changed {
        return;
    }
    let key = hosted(PASS_RECORD);
    let version = match store.read_fresh(std::slice::from_ref(&key)) {
        Ok(mut read) => read.remove(&key).map(|stored| stored.version),
        Err(_) => None,
    };
    let written = match version {
        Some(version) => store
            .swap(vec![PassWrite {
                key,
                expected: Some(version),
                body: record.to_toml_string(),
            }])
            .map_err(Some),
        None => Err(None),
    };
    match written {
        Ok(()) => report.record = Some(record),
        Err(error) => {
            if let Some(error) = error {
                report.seams.notes.push(format!(
                    "a failed start's firing (or a failed fan dispatch) was not recorded: {error}"
                ));
            }
            // The report still states the refusals, so the status and the alerts carry them.
            if let Some(kept) = report.record.as_mut() {
                for hold in record
                    .kind_holds
                    .into_iter()
                    .filter(|hold| hold.reason == KindHoldReason::AuthRefused)
                {
                    kept.skipped.push(hold.text());
                    kept.kind_holds.push(hold);
                }
            }
        }
    }
}

impl PassReport {
    /// The kinds held by their own runs' failures, with those whose start the provider refused
    /// for authentication: the record's when one was written, else the plan's.
    pub fn kind_holds(&self) -> &[KindHold] {
        self.record
            .as_ref()
            .map_or(&self.plan.kind_holds, |record| &record.kind_holds)
    }

    /// The pass's answer, one line each.
    pub fn text(&self) -> String {
        let mut out = String::new();
        let mut line = |text: String| {
            out.push_str("github dispatch: ");
            out.push_str(&text);
            out.push('\n');
        };
        if let Some(hold) = self.plan.held {
            line(format!("nothing is started: {}", hold_text(hold)));
            if let Some(note) = &self.verify_note
                && hold == Hold::VerifyNotPassed
            {
                line(format!("verify: {note}"));
            }
        }
        if let Some(failure) = &self.failure {
            line(format!("the pass ended early: {failure}"));
        }
        for start in &self.plan.starts {
            if self.plan.held.is_some_and(|hold| hold != Hold::ReportOnly) {
                break;
            }
            let state = if self
                .started
                .iter()
                .any(|s| s.kind == start.kind && s.slot == start.slot)
            {
                "started".to_string()
            } else if let Some((_, error)) = self
                .failed
                .iter()
                .find(|(s, _)| s.kind == start.kind && s.slot == start.slot)
            {
                format!("failed: {error}")
            } else {
                "would start".to_string()
            };
            line(format!(
                "{} slot {} ({}): {state}",
                start.kind,
                start.slot,
                workflow_file(&start.kind)
            ));
        }
        for id in &self.plan.fan_starts {
            if self.plan.held.is_some_and(|hold| hold != Hold::ReportOnly) {
                break;
            }
            let state = match self.fan_started.iter().find(|fan| &fan.request == id) {
                Some(FanStarted {
                    round,
                    failed: None,
                    ..
                }) => format!("round {round} started"),
                Some(FanStarted {
                    round,
                    failed: Some(error),
                    ..
                }) => format!("round {round} failed: {error}"),
                None if self.record.is_some() => "not started".to_string(),
                None => "would start".to_string(),
            };
            line(format!("fan request {id} ({FAN_FILE}): {state}"));
        }
        for (id, cap) in &self.plan.fan_waits {
            line(format!("fan request {id} waits: cap {cap} is full"));
        }
        for hold in self.kind_holds() {
            line(hold.text());
        }
        if self.plan.starts.is_empty()
            && self.plan.fan_starts.is_empty()
            && self.plan.held.is_none()
            && self.failure.is_none()
        {
            line("no job to start".to_string());
        }
        for ghost in &self.plan.ghosts {
            line(format!("ghost run: {}", ghost.run_name));
        }
        for given in &self.seams.gave_back {
            line(format!("gave back: {given}"));
        }
        for canceled in &self.seams.canceled {
            line(format!("canceled: {canceled}"));
        }
        for released in &self.seams.holds_released {
            line(format!("released hold: {released}"));
        }
        for note in &self.seams.notes {
            line(note.clone());
        }
        line(match &self.timer {
            TimerOutcome::NotNeeded => {
                "timer: not needed (dispatch and health_actions are off)".into()
            }
            TimerOutcome::AlreadyWaiting => "timer: a run is already waiting".into(),
            TimerOutcome::WouldStart => format!("timer: would start {TIMER_WORKFLOW}"),
            TimerOutcome::Started => format!("timer: started {TIMER_WORKFLOW}"),
            TimerOutcome::Failed(error) => format!("timer: failed: {error}"),
        });
        out
    }
}
