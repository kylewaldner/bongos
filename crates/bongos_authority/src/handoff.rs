//! The handoff of a project's authority from this machine (`local`) to `github`.
//!
//! A person hands a project over from a window. [`plan`] says what will happen and changes
//! nothing; [`hand_over_to_github`] does it, in this order:
//!
//! 1. refuses while the project is not under the `local` authority, or while any lane runs a
//!    job ([`ActivityProbe`]); the refusal names each lane and where it runs;
//! 2. holds new work in every activity source ([`hold_new_work`]), counted with the holds of the
//!    connection controllers, and takes the `handoff` lock on the remote. A leftover `handoff`
//!    lock of this engine is taken again; another engine's is refused naming it and its age,
//!    expired or not: as with every shared lock, only breaking it removes another engine's lock
//!    (its age in the refusal tells the person whether it ran out);
//! 3. reads the local state again, now that no new work starts and no other handoff runs, and
//!    writes every record of it at handoff N+1 (queues, triggers, the ledger, the meta record)
//!    in one atomic push. A record not on the remote is leased absent, one found there (a
//!    leftover of an earlier attempt at N+1, or a record of an older handoff) is leased at what
//!    it holds and replaced, and a leftover N+1 record the local state no longer has is deleted
//!    under its lease, so a rerun replaces what a failed attempt wrote. Claims are ceded: no
//!    task owner or lane record is exported and every queue item goes without its claim (a
//!    claimed item is open again), so no lane owner is carried over and every task is free to
//!    claim under the new authority. [`ExporterState`] says where the state of each exporter
//!    goes; one it does not know fails the handoff, naming it;
//! 4. lands the definitions change `[authority] system = "github", handoff = N+1, remote = ...`
//!    through the local landing path, as the person, from a working copy whose own commit
//!    carries `Bongos-Handoff: N+1` (the `protected-changes` check reads the trailer from the
//!    working copy's commits, not from the landed commit, whose message is stripped of
//!    trailers); pushes main to the remote; records the handoff ref `state/v1/handoff/<N+1>`
//!    pointing at the landed commit; then reopens this machine as a participant of the new
//!    authority;
//! 5. releases the lock and the hold on every path, an error included.
//!
//! A remote that cannot be reached during the export ends the handoff with the local authority
//! in force: nothing was written, and the hold and the lock are released. A crash between the
//! export and the landing leaves the local authority in force too, with the N+1 records on the
//! remote, which no engine reads (the definitions still name N); the next attempt takes its own
//! leftover lock again and replaces them. Two handoffs at once: the `handoff` lock lets one
//! through, and one that runs after it finds the handoff ref of N+1 on the remote (or a remote
//! main that moved past its own) and is refused.
//!
//! A failure after the landing (main not pushed, or the handoff ref not recorded) leaves this
//! machine's definitions naming github at N+1 while the remote does not confirm it yet. A rerun
//! sees the landed handoff commit at the tip of main and resumes: it takes the lock, pushes main,
//! records the handoff ref and reopens. It exports nothing again when the remote holds this
//! engine's meta record at N+1 (written with the export, in the same atomic push); otherwise (a
//! remote emptied since the export, or a handoff commit landed by hand) it reads the local state
//! again under the lock and exports it first, so the authority never moves to github without the
//! N+1 records on the remote.
//!
//! One bongos process runs one handoff of a project to a remote at a time: a second call while
//! one runs is refused ([`HandoffRefused::InProgress`]).
//!
//! The reverse, from github back to this machine, is [`hand_over_to_local`] (see [`to_local`]).

mod to_local;

pub use to_local::{
    LocalHandoffOutcome, LocalHandoffPlan, TO_LOCAL_SUBJECT, hand_over_to_local, plan_to_local,
};

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use bongos_project_repo::{
    ActivitySource, AuthoritySettings, Git, Identity, LandMode, LandRequest, LandingResult,
    LandingRoute, MAIN_BRANCH, ProjectRepo, PushFailure, RefSwap, RetryWaiter, StateError,
    StateWriter,
};
use bongos_project_repo_model::ChangeMeta;
use bongos_project_repo_model::authority::{
    AuthorityRecord, EngineId, GITHUB, HANDOFF_TRAILER, LOCAL, LandingPath, RecordKey, RetryPolicy,
};
use bongos_work_model::commands::Context as WorkContext;
use chrono::{DateTime, Utc};
use gpui::BackgroundExecutor;
use util::rel_path::{RelPath, RelPathBuf};

use crate::connection::hold_new_work;
use crate::flip::record_handoff_ref;
use crate::github::{DEFAULT_LOCK_EXPIRY_SECONDS, ExecutorRetryWaiter};
use crate::locks::RemoteLocks;
use crate::store::{DEFAULT_NETWORK_TIMEOUT, RemoteConfig, RemoteRefs, RemoteStore};
use bongos_core::time::{Clock, SystemClock};

/// The name of the lock a handoff holds on the remote.
pub const HANDOFF_LOCK: &str = "handoff";

/// The subject of the definitions change a handoff lands.
pub const HANDOFF_SUBJECT: &str = "hand the authority over to github";

/// What runs in the project now: one line per lane (or run) with a job, naming it and where it
/// runs. Injected so tests use fakes; [`RepoActivity`] asks the project's activity sources.
pub trait ActivityProbe: Send + Sync + 'static {
    fn running(&self) -> Vec<String>;
}

/// The activity of a project, as its activity sources report it ([`ProjectRepo::activity`]).
pub struct RepoActivity(pub ProjectRepo);

impl ActivityProbe for RepoActivity {
    fn running(&self) -> Vec<String> {
        self.0.activity()
    }
}

/// The local state a handoff exports: each record and its body, the entries of this engine's
/// ledger, oldest first, and a line for each part of the local state that is not exported,
/// saying why.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalState {
    pub records: Vec<(RecordKey, String)>,
    pub ledger: Vec<String>,
    pub not_exported: Vec<String>,
}

/// Reads the local state a handoff exports. Injected so tests use fakes; [`ExporterState`]
/// reads it through the project's state exporters.
pub trait LocalStateSource: Send + Sync + 'static {
    fn read(&self) -> Result<LocalState>;
}

/// The namespace of the queues exporter: `queues/<queue>.toml`, one queue record each.
pub const QUEUES_EXPORTER: &str = "queues";
/// The namespace of the triggers exporter: `triggers.toml`, one trigger record per entry of its
/// `trigger` table.
pub const TRIGGERS_EXPORTER: &str = "triggers.toml";
/// The namespace of the lanes exporter: `lanes.toml`, its `owners` (task claims) and its
/// `lanes` (this engine's lane records), all ceded.
pub const LANES_EXPORTER: &str = "lanes.toml";
/// The namespace of the ledger exporter: `ledger/<file>`, one ledger entry each.
pub const LEDGER_EXPORTER: &str = "ledger";
/// The namespace of the group run records' exporter: `groups/<group id>.toml`, one group record
/// each, its body as the remote keeps it.
pub const GROUPS_EXPORTER: &str = "groups";

/// The exporters of state that no record kind of the shared state holds, and why each stays on
/// this machine.
pub const KEPT_EXPORTERS: &[(&str, &str)] = &[
    ("checks", "check results of this machine's runs"),
    ("decisions", "unattended decisions of this machine's lanes"),
    ("heal", "supervision heal notes of this machine"),
    (
        "inbox",
        "this machine's copy of the remote inbox records a refresh fetched",
    ),
    ("project-profile.toml", "this machine's project profile"),
    ("repos.toml", "the repositories this machine's graph knows"),
];

/// The record kinds of the shared state that this bongos has no local state to export for.
pub const UNSOURCED_KINDS: &[(&str, &str)] = &[
    (
        "pool",
        "pool holds belong to live processes of this machine and are ceded like claims",
    ),
    (
        "inbox",
        "the local inbox exporter only mirrors remote inbox records, it writes no notes of its own",
    ),
];

/// The local state as the project's state exporters write it. Every exporter of the project is
/// accounted for: the queues, triggers and ledger are exported as records, the lanes' owners
/// and lane records are read only to be ceded, the [`KEPT_EXPORTERS`] stay on this machine, and
/// an exporter of any other namespace fails the read, naming it.
pub struct ExporterState {
    pub repo: ProjectRepo,
    /// This engine: the lane records of the local state are its lanes.
    pub engine: EngineId,
}

impl ExporterState {
    pub fn new(repo: ProjectRepo, engine: EngineId) -> Self {
        ExporterState { repo, engine }
    }
}

impl LocalStateSource for ExporterState {
    fn read(&self) -> Result<LocalState> {
        let state = self
            .repo
            .state()
            .ok_or_else(|| anyhow!("the project has no state store"))?;
        let mut local = LocalState::default();
        for (kind, why) in UNSOURCED_KINDS {
            local.not_exported.push(format!("{kind} records: {why}"));
        }
        for exporter in self.repo.exporters() {
            let namespace = exporter.namespace().to_string();
            if let Some((_, why)) = KEPT_EXPORTERS.iter().find(|(name, _)| *name == namespace) {
                local
                    .not_exported
                    .push(format!("{namespace}: kept on this machine ({why})"));
                continue;
            }
            if ![
                QUEUES_EXPORTER,
                TRIGGERS_EXPORTER,
                LANES_EXPORTER,
                LEDGER_EXPORTER,
                GROUPS_EXPORTER,
            ]
            .contains(&namespace.as_str())
            {
                bail!(
                    "the state exporter `{namespace}` holds state the handoff has no place for, \
                     so nothing was handed over; the handoff must learn whether its state is \
                     exported, ceded or kept on this machine first"
                );
            }
            let files = state
                .read(|read| exporter.export(read))
                .with_context(|| format!("reading the local state of `{namespace}`"))?;
            for (path, text) in files {
                let path = path.as_unix_str();
                let read = match namespace.as_str() {
                    QUEUES_EXPORTER => queue_record(path, &text).map(|record| vec![record]),
                    TRIGGERS_EXPORTER => trigger_records(path, &text, &self.engine),
                    LANES_EXPORTER => lane_records(path, &text, &self.engine),
                    GROUPS_EXPORTER => group_record(path, &text).map(|record| vec![record]),
                    _ => ledger_entry(path, &text).map(|entry| {
                        local.ledger.push(entry);
                        Vec::new()
                    }),
                };
                local
                    .records
                    .extend(read.with_context(|| format!("reading {path} of the local state"))?);
            }
        }
        Ok(local)
    }
}

/// `key` checked as a record of the shared state.
fn checked(key: RecordKey) -> Result<RecordKey> {
    let shown = key.ref_name();
    key.validated()
        .map_err(|error| anyhow!("{shown} is not a record of the shared state: {error}"))
}

/// The text of `table` as a record body.
fn body_of(table: &toml::Table) -> Result<String> {
    toml::to_string(table).context("writing a record")
}

/// The entries of `table`'s table `name`, none when it has none.
fn entries(table: &mut toml::Table, name: &str) -> Result<toml::Table> {
    match table.remove(name) {
        None => Ok(toml::Table::new()),
        Some(toml::Value::Table(found)) => Ok(found),
        Some(_) => bail!("`{name}` is not a table"),
    }
}

/// The value `value` of an entry as a table: a table as it is, anything else under `value`.
fn entry_table(value: toml::Value) -> toml::Table {
    match value {
        toml::Value::Table(table) => table,
        value => toml::Table::from_iter([("value".to_string(), value)]),
    }
}

/// The queue record of the queues file `path`: the file with the claim of each item ceded (its
/// `claim` removed, and a claimed item open again).
pub(crate) fn queue_record(path: &str, text: &str) -> Result<(RecordKey, String)> {
    let name = path
        .strip_prefix(&format!("{QUEUES_EXPORTER}/"))
        .and_then(|rest| rest.strip_suffix(".toml"))
        .ok_or_else(|| anyhow!("{path} is not a file of the queues state"))?;
    let mut table: toml::Table = text.parse().context("reading a queue")?;
    if let Some(toml::Value::Array(items)) = table.get_mut("item") {
        for item in items {
            if let toml::Value::Table(item) = item {
                item.remove("claim");
                if item.get("state").and_then(toml::Value::as_str) == Some("claimed") {
                    item.insert("state".to_string(), toml::Value::from("open"));
                }
            }
        }
    }
    Ok((
        checked(RecordKey::Queue(name.to_string()))?,
        body_of(&table)?,
    ))
}

/// The group run record of the groups file `path` (`groups/<group id>.toml`), its body as is:
/// a group's phases go with it to the remote, so a design that ran is not run again there.
pub(crate) fn group_record(path: &str, text: &str) -> Result<(RecordKey, String)> {
    let group = path
        .strip_prefix(&format!("{GROUPS_EXPORTER}/"))
        .and_then(|rest| rest.strip_suffix(".toml"))
        .filter(|group| !group.is_empty() && !group.contains('/'))
        .ok_or_else(|| anyhow!("{path} is not a file of the groups state"))?;
    text.parse::<toml::Table>()
        .context("reading a group run record")?;
    Ok((
        checked(RecordKey::Group(group.to_string()))?,
        text.to_string(),
    ))
}

/// The groups file of the group run record of `group`, for an import.
pub(crate) fn group_file(group: &str) -> Result<RelPathBuf> {
    Ok(RelPath::unix(&format!("{GROUPS_EXPORTER}/{group}.toml"))?.to_rel_path_buf())
}

/// The trigger records of the triggers file: a mark (the hosted record's layout, never the local
/// record) for each entry of its `trigger` table that has a last slot or tip to carry over;
/// the other triggers get no record, so the first sighting on the remote creates it.
fn trigger_records(path: &str, text: &str, engine: &EngineId) -> Result<Vec<(RecordKey, String)>> {
    if path != TRIGGERS_EXPORTER {
        bail!("{path} is not a file of the triggers state");
    }
    let mut table: toml::Table = text.parse().context("reading the triggers")?;
    let mut records = Vec::new();
    for (name, value) in entries(&mut table, "trigger")? {
        let record = entry_table(value);
        let parses = |field: &str| {
            record
                .get(field)
                .and_then(toml::Value::as_str)
                .filter(|text| DateTime::parse_from_rfc3339(text).is_ok())
        };
        let tip = record.get("last_tip").and_then(toml::Value::as_str);
        let slot = parses("last_slot");
        if slot.is_none() && tip.is_none() {
            continue;
        }
        let slot = slot
            .or_else(|| parses("last_fired"))
            .or_else(|| parses("first_evaluated"))
            .unwrap_or("1970-01-01T00:00:00Z");
        let mut mark = toml::Table::new();
        mark.insert("sequence".to_string(), toml::Value::Integer(1));
        mark.insert("last_slot".to_string(), toml::Value::from(slot));
        mark.insert("engine".to_string(), toml::Value::try_from(engine)?);
        mark.insert("marked_at".to_string(), toml::Value::Integer(0));
        if let Some(tip) = tip {
            mark.insert("tip".to_string(), toml::Value::from(tip));
        }
        records.push((checked(RecordKey::Trigger(name))?, body_of(&mark)?));
    }
    Ok(records)
}

/// The records of the lanes file: a task record for each owner and a lane record of `engine`
/// for each lane. All are claims, which the handoff cedes.
fn lane_records(path: &str, text: &str, engine: &EngineId) -> Result<Vec<(RecordKey, String)>> {
    if path != LANES_EXPORTER {
        bail!("{path} is not a file of the lanes state");
    }
    let mut table: toml::Table = text.parse().context("reading the lanes")?;
    let mut records = Vec::new();
    for (task, value) in entries(&mut table, "owners")? {
        records.push((
            checked(RecordKey::Task(task))?,
            body_of(&entry_table(value))?,
        ));
    }
    for (lane, value) in entries(&mut table, "lanes")? {
        let key = RecordKey::Lane {
            engine: engine.clone(),
            lane,
        };
        records.push((checked(key)?, body_of(&entry_table(value))?));
    }
    Ok(records)
}

/// The ledger entry of the ledger file `path`: its name and its text.
fn ledger_entry(path: &str, text: &str) -> Result<String> {
    if !path.starts_with(&format!("{LEDGER_EXPORTER}/")) {
        bail!("{path} is not a file of the ledger");
    }
    body_of(&toml::Table::from_iter([
        ("file".to_string(), toml::Value::from(path)),
        ("text".to_string(), toml::Value::from(text)),
    ]))
}

/// One step of a handoff, in the order they run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandoffStep {
    /// Refuse while a lane runs a job.
    RefuseWhileWorkRuns,
    /// Hold new work in every activity source.
    HoldNewWork,
    /// Take the `handoff` lock on the remote.
    TakeLock,
    /// Write every record at the target handoff in one atomic push.
    Export {
        records: usize,
        ledger_entries: usize,
    },
    /// Land the definitions change naming the github authority at the target handoff.
    LandDefinitions,
    /// Push main to the remote.
    PushMain,
    /// Record the handoff ref of the target handoff at the landed commit.
    RecordHandoff,
    /// Fetch every record of the remote state at the current handoff.
    Fetch,
    /// Import the fetched records into `state.db`, the task claims adopted by this machine's
    /// lanes.
    Import { records: usize, claims: usize },
    /// Close the remote state at the target handoff (`meta.closed`), so an engine still
    /// writing at the old number is refused.
    Close,
    /// Reopen this machine under the new authority.
    Reopen,
    /// Release the lock and the hold.
    Release,
}

/// What a handoff will do.
#[derive(Clone, Debug, PartialEq)]
pub struct HandoffPlan {
    /// The steps, in order.
    pub steps: Vec<HandoffStep>,
    /// The handoff number the definitions name now.
    pub current: u64,
    /// The handoff number after the handoff: `current + 1`.
    pub target: u64,
    /// The remote the authority is handed to.
    pub remote: String,
    /// This engine.
    pub engine: EngineId,
    /// The records exported, in the order they are written.
    pub records: Vec<(RecordKey, String)>,
    /// The entries of this engine's ledger exported, oldest first.
    pub ledger: Vec<String>,
    /// The claims left behind: each task and lane claim of the local state, which is ceded.
    pub ceded: Vec<RecordKey>,
    /// Each part of the local state that is not exported, saying why.
    pub not_exported: Vec<String>,
    /// The `[authority]` table the definitions change lands.
    pub authority: AuthorityRecord,
    /// A resumed handoff: the main commit that landed the definitions change already, which
    /// the handoff pushes and confirms without exporting again.
    pub resume: Option<String>,
}

/// Why a handoff was refused before it changed anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandoffRefused {
    /// The project is not under the `local` authority.
    NotLocal { system: String },
    /// The project is not under the `github` authority.
    NotGithub { system: String },
    /// No remote was named.
    NoRemote,
    /// Lanes run jobs (here, or under github on any engine): one line for each, naming it and
    /// where it runs.
    WorkRunning { activity: Vec<String> },
    /// Another engine holds the `handoff` lock.
    LockHeld { holder: EngineId, age_seconds: u64 },
    /// The remote already records a handoff to `target`, or holds a newer state.
    AlreadyHandedOver { target: u64 },
    /// The remote main is not this machine's main.
    MainDiverged { local: String, remote: String },
    /// This bongos process is handing the project over to the remote already.
    InProgress,
    /// The definitions change of the handoff to the local authority at `target` landed as main
    /// commit `commit` from engine `engine`, which imported the remote state and adopted its
    /// claims: only that engine finishes it.
    LandedByAnotherEngine {
        engine: EngineId,
        target: u64,
        commit: String,
    },
}

impl fmt::Display for HandoffRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HandoffRefused::NotLocal { system } => write!(
                f,
                "this project's authority is `{system}`; only a project under the local \
                 authority can be handed over to github"
            ),
            HandoffRefused::NotGithub { system } => write!(
                f,
                "this project's authority is `{system}`; only a project under the github \
                 authority can be handed over to this machine"
            ),
            HandoffRefused::NoRemote => write!(f, "name the remote to hand the authority to"),
            HandoffRefused::WorkRunning { activity } => write!(
                f,
                "lanes are in the middle of a job; let them finish or stop them first: {}",
                activity.join("; ")
            ),
            HandoffRefused::LockHeld {
                holder,
                age_seconds,
            } => write!(
                f,
                "engine {holder} is handing this project over (its handoff lock is \
                 {age_seconds} s old)"
            ),
            HandoffRefused::AlreadyHandedOver { target } => write!(
                f,
                "the remote already holds the handoff to {target}; update this checkout"
            ),
            HandoffRefused::MainDiverged { local, remote } => write!(
                f,
                "the remote main ({remote}) is not this machine's main ({local}); bring them \
                 together first"
            ),
            HandoffRefused::InProgress => write!(
                f,
                "this project is being handed over to that remote already; wait for it to finish"
            ),
            HandoffRefused::LandedByAnotherEngine {
                engine,
                target,
                commit,
            } => write!(
                f,
                "engine {engine} handed this project over to the local authority (handoff \
                 {target}, main commit {commit}) and has not finished it; it holds the imported \
                 state and the adopted claims, so run the handoff to the local authority again \
                 on engine {engine}'s machine to finish it. If that engine is lost for good, what \
                 it imported is lost with it: once this machine's main has that commit, hand the \
                 project over to github from here (then back to local if wanted)"
            ),
        }
    }
}

impl std::error::Error for HandoffRefused {}

/// What a handoff works with.
#[derive(Clone)]
pub struct HandoffConfig {
    pub repo: ProjectRepo,
    /// This engine.
    pub engine: EngineId,
    /// The remote the authority is handed to (a remote name or URL).
    pub remote: String,
    pub executor: BackgroundExecutor,
    pub retry: RetryPolicy,
    pub retry_waiter: Arc<dyn RetryWaiter>,
    pub lock_clock: Arc<dyn Clock>,
    /// How long the `handoff` lock lasts without a renewal.
    pub lock_expiry_seconds: u64,
    /// How long one push or fetch of the definitions or the handoff ref may take.
    pub network_timeout: Duration,
    /// What runs in the project.
    pub activity: Arc<dyn ActivityProbe>,
    /// The local state exported.
    pub source: Arc<dyn LocalStateSource>,
    /// The sources whose new work is held during the handoff.
    pub hold_sources: Vec<Arc<dyn ActivitySource>>,
    /// Opens the project's authority again once the definitions name github.
    pub reopen: Arc<dyn Fn(&ProjectRepo) -> Result<()> + Send + Sync>,
    #[cfg(test)]
    pub(crate) faults: HandoffFaults,
}

/// Failures a test injects into a handoff.
#[cfg(test)]
#[derive(Clone, Default)]
pub(crate) struct HandoffFaults {
    /// The export's push fails so, without reaching the remote.
    pub(crate) export: Option<PushFailure>,
    /// The process dies right after the export: nothing more runs and nothing is released.
    pub(crate) crash_after_export: bool,
    /// The push of main after the landing fails so, without reaching the remote.
    pub(crate) push_main: Option<PushFailure>,
    /// Recording the handoff ref fails, without reaching the remote.
    pub(crate) record_handoff: bool,
    /// Runs once the first plan of a handoff to the local authority is made, before the hold.
    pub(crate) after_plan: Option<Arc<dyn Fn() + Send + Sync>>,
    /// The process dies right after the import into `state.db` of a handoff to the local
    /// authority: nothing more runs and nothing is released.
    pub(crate) crash_after_import: bool,
    /// Runs once a handoff to the local authority imported the remote state, before its last
    /// checks of the lanes.
    pub(crate) after_import: Option<Arc<dyn Fn() + Send + Sync>>,
    /// The process dies right before a handoff to the local authority closes the remote state.
    pub(crate) crash_before_close: bool,
    /// The landing of a handoff to the local authority reaches the remote main and then reports
    /// a failure (its push timed out).
    pub(crate) fail_after_landing: bool,
}

impl HandoffConfig {
    /// A handoff of `repo` by `engine` to `remote`, with the project's activity sources and
    /// state exporters, the wall clock, the executor's timers, and a reopen through the systems
    /// this bongos registered under `settings`.
    pub fn new(
        repo: ProjectRepo,
        engine: EngineId,
        remote: impl Into<String>,
        executor: BackgroundExecutor,
        settings: AuthoritySettings,
    ) -> Self {
        let reopen_engine = engine.clone();
        HandoffConfig {
            activity: Arc::new(RepoActivity(repo.clone())),
            source: Arc::new(ExporterState::new(repo.clone(), engine.clone())),
            hold_sources: repo.activity_sources(),
            retry: repo.retry_policy(&settings.retry_default),
            reopen: Arc::new(move |repo: &ProjectRepo| {
                repo.authority_with(
                    reopen_engine.clone(),
                    &settings,
                    &repo.hooks().authority_systems,
                )
                .map(|_| ())
            }),
            retry_waiter: Arc::new(ExecutorRetryWaiter(executor.clone())),
            lock_clock: Arc::new(SystemClock),
            lock_expiry_seconds: DEFAULT_LOCK_EXPIRY_SECONDS,
            network_timeout: DEFAULT_NETWORK_TIMEOUT,
            repo,
            engine,
            remote: remote.into(),
            executor,
            #[cfg(test)]
            faults: HandoffFaults::default(),
        }
    }
}

/// What a person asks for.
pub struct HandoffRequest {
    /// The person at the keyboard, who lands the definitions change.
    pub ctx: WorkContext,
    pub now: DateTime<Utc>,
    /// Only plan: write nothing, take no lock, hold nothing.
    pub dry_run: bool,
    /// The verified hand-over proof line that proves the person when they signed it elsewhere
    /// (the engine host's `run`); the definitions change then lands with it instead of an
    /// approval signed here.
    pub proof_line: Option<String>,
}

/// What a handoff came to.
#[derive(Clone, Debug, PartialEq)]
pub enum HandoffOutcome {
    /// A dry run: the plan, nothing done.
    Planned(HandoffPlan),
    /// The authority is github now, at `plan.target`, from main commit `landed`.
    HandedOver { plan: HandoffPlan, landed: String },
}

/// The claims of `records` (task and lane claims), which a handoff cedes, split from the rest.
/// The engine's own records (meta, handoff, locks, ledgers) are dropped too: the handoff writes
/// those itself.
pub(crate) fn cede_claims(
    records: Vec<(RecordKey, String)>,
) -> (Vec<(RecordKey, String)>, Vec<RecordKey>) {
    let mut kept = Vec::new();
    let mut ceded = Vec::new();
    let mut seen = HashSet::new();
    for (key, body) in records {
        match key {
            RecordKey::Task(_) | RecordKey::Lane { .. } => ceded.push(key),
            RecordKey::Meta | RecordKey::Handoff(_) | RecordKey::Lock(_) | RecordKey::Ledger(_) => {
            }
            key => {
                let Ok(key) = key.validated() else {
                    continue;
                };
                if seen.insert(key.ref_name()) {
                    kept.push((key, body));
                }
            }
        }
    }
    (kept, ceded)
}

/// The plan of a handoff of `config`'s project, read from the local definitions, repository and
/// state only: it reaches no remote and changes nothing. A project whose main ends with the
/// landed definitions change of a handoff to `config.remote` gets the plan of resuming it.
pub async fn plan(config: &HandoffConfig) -> Result<HandoffPlan> {
    if config.remote.trim().is_empty() {
        return Err(HandoffRefused::NoRemote.into());
    }
    let record = config.repo.authority_record()?;
    if record.system != LOCAL {
        if let Some(landed) = landed_handoff(config, &record).await {
            return Ok(resume_plan(config, record, landed));
        }
        return Err(HandoffRefused::NotLocal {
            system: record.system,
        }
        .into());
    }
    if let Some(opened) = config.repo.opened_authority()
        && !matches!(opened.landing(), LandingRoute::LocalQueue)
    {
        return Err(HandoffRefused::NotLocal {
            system: opened.record().system.clone(),
        }
        .into());
    }
    let target = record
        .handoff
        .checked_add(1)
        .ok_or_else(|| anyhow!("the handoff number cannot grow past {}", record.handoff))?;
    let state = config.source.read()?;
    let (records, ceded) = cede_claims(state.records);
    let authority = AuthorityRecord {
        system: GITHUB.to_string(),
        handoff: target,
        remote: Some(config.remote.clone()),
        landing: LandingPath::Lock,
        extra: record.extra.clone(),
    };
    let steps = vec![
        HandoffStep::RefuseWhileWorkRuns,
        HandoffStep::HoldNewWork,
        HandoffStep::TakeLock,
        HandoffStep::Export {
            records: records.len(),
            ledger_entries: state.ledger.len(),
        },
        HandoffStep::LandDefinitions,
        HandoffStep::PushMain,
        HandoffStep::RecordHandoff,
        HandoffStep::Reopen,
        HandoffStep::Release,
    ];
    Ok(HandoffPlan {
        steps,
        current: record.handoff,
        target,
        remote: config.remote.clone(),
        engine: config.engine.clone(),
        records,
        ledger: state.ledger,
        ceded,
        not_exported: state.not_exported,
        authority,
        resume: None,
    })
}

/// The main commit that landed the definitions change of a handoff to `config.remote` at
/// `record`'s handoff, when it is the tip of local main: its subject is the handoff's, it names
/// `record` (github, at that remote), and its parent named the local authority one handoff
/// before. `None` otherwise.
async fn landed_handoff(config: &HandoffConfig, record: &AuthorityRecord) -> Option<String> {
    if record.system != GITHUB
        || record.remote.as_deref() != Some(config.remote.as_str())
        || record.handoff == 0
    {
        return None;
    }
    let git = config.repo.git();
    let repository = &config.repo.location().repository;
    let tip = git.rev_parse(repository, MAIN_BRANCH).await.ok()?;
    let subject = git
        .run(repository, &["log", "-1", "--format=%s", &tip])
        .await
        .ok()?;
    if subject.trim() != HANDOFF_SUBJECT {
        return None;
    }
    let at = |commit: String| async move {
        let text = git
            .run(
                repository,
                &["show", &format!("{commit}:definitions/project.toml")],
            )
            .await
            .ok()?;
        AuthorityRecord::parse_project_toml(&text).ok()
    };
    let landed = at(tip.clone()).await?;
    let before = at(format!("{tip}^1")).await?;
    (landed == *record && before.system == LOCAL && before.handoff + 1 == record.handoff)
        .then_some(tip)
}

/// The plan of resuming the handoff that landed as main commit `landed`: push main, record the
/// handoff ref and reopen. It exports only when the remote turns out not to hold the export
/// ([`resume`]).
fn resume_plan(config: &HandoffConfig, record: AuthorityRecord, landed: String) -> HandoffPlan {
    HandoffPlan {
        steps: vec![
            HandoffStep::RefuseWhileWorkRuns,
            HandoffStep::HoldNewWork,
            HandoffStep::TakeLock,
            HandoffStep::PushMain,
            HandoffStep::RecordHandoff,
            HandoffStep::Reopen,
            HandoffStep::Release,
        ],
        current: record.handoff - 1,
        target: record.handoff,
        remote: config.remote.clone(),
        engine: config.engine.clone(),
        records: Vec::new(),
        ledger: Vec::new(),
        ceded: Vec::new(),
        not_exported: Vec::new(),
        authority: record,
        resume: Some(landed),
    }
}

/// The remote store of the target handoff, on the project's own repository.
pub(crate) fn target_store(config: &HandoffConfig, target: u64) -> RemoteStore {
    RemoteStore::new(
        RemoteConfig {
            git: config.repo.git().clone(),
            directory: config.repo.location().repository.clone(),
            remote: config.remote.clone(),
            engine: config.engine.clone(),
            handoff: target,
            retry: config.retry,
        },
        config.retry_waiter.clone(),
        config.executor.clone(),
    )
}

pub(crate) fn writer(repo: &ProjectRepo) -> Result<Arc<StateWriter>> {
    repo.state()
        .and_then(|state| state.writer())
        .cloned()
        .ok_or_else(|| {
            anyhow!("this project is open in another bongos process; hand it over from there")
        })
}

/// Takes the `handoff` lock of `locks` for this engine (its own leftover one again); another
/// engine's lock is refused, naming it and its age as this engine sees it. An expired lock of
/// another engine is refused too: as for every shared lock ([`crate::locks`]), only breaking it
/// removes it, since the engine may still be handing over with a slow clock or network.
pub(crate) async fn take_handoff_lock(
    locks: &RemoteLocks,
    engine: &EngineId,
    purpose: &str,
) -> Result<()> {
    let record = locks.take_unleased(HANDOFF_LOCK, purpose).await?;
    if record.holder == *engine {
        return Ok(());
    }
    let age_seconds = locks
        .view(HANDOFF_LOCK)
        .await
        .ok()
        .flatten()
        .filter(|view| view.record == record)
        .map(|view| view.age_seconds)
        .unwrap_or(0);
    Err(HandoffRefused::LockHeld {
        holder: record.holder,
        age_seconds,
    }
    .into())
}

/// The handoffs running in this process, by repository and remote.
static IN_FLIGHT: Mutex<BTreeSet<(PathBuf, String)>> = Mutex::new(BTreeSet::new());

/// A handoff of one project to one remote running in this process; dropping it ends it.
pub(crate) struct InFlight((PathBuf, String));

impl InFlight {
    /// Marks the handoff of `config`'s project to its remote as running; refused while one is.
    pub(crate) fn start(config: &HandoffConfig) -> Result<InFlight, HandoffRefused> {
        let key = (
            config.repo.location().repository.clone(),
            config.remote.clone(),
        );
        let mut running = IN_FLIGHT.lock().unwrap_or_else(PoisonError::into_inner);
        if !running.insert(key.clone()) {
            return Err(HandoffRefused::InProgress);
        }
        Ok(InFlight(key))
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        IN_FLIGHT
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.0);
    }
}

/// Hands `config`'s project over from the local authority to github (see the module docs). A
/// dry run answers the plan and does nothing else.
pub async fn hand_over_to_github(
    config: HandoffConfig,
    request: HandoffRequest,
) -> Result<HandoffOutcome> {
    let first = plan(&config).await?;
    if request.dry_run {
        return Ok(HandoffOutcome::Planned(first));
    }
    let _in_flight = InFlight::start(&config)?;
    let project_id = config.repo.location().id.clone();
    // Held before the activity is read, so no job starts between the check and the export.
    let _hold = hold_new_work(&project_id, config.hold_sources.clone());
    let activity = config.activity.running();
    if !activity.is_empty() {
        return Err(HandoffRefused::WorkRunning { activity }.into());
    }
    let store = target_store(&config, first.target);
    let locks = RemoteLocks::new(
        &store,
        writer(&config.repo)?,
        config.lock_clock.clone(),
        config.lock_expiry_seconds,
    );
    take_handoff_lock(&locks, &config.engine, HANDOFF_SUBJECT).await?;
    let result = match under_lock(&config, &store, first.target, request).await {
        #[cfg(test)]
        Err(error) if error.is::<Crashed>() => return Err(error),
        result => result,
    };
    if let Err(error) = locks.release_unleased(HANDOFF_LOCK).await {
        log::error!("releasing the handoff lock of project {project_id}: {error}");
    }
    let (plan, landed) = result?;
    Ok(HandoffOutcome::HandedOver { plan, landed })
}

/// The handoff under the hold and the lock: the plan read again (the first read came before
/// them, and the local state may have changed since), then a fresh handoff or a resumed one.
async fn under_lock(
    config: &HandoffConfig,
    store: &RemoteStore,
    target: u64,
    request: HandoffRequest,
) -> Result<(HandoffPlan, String)> {
    let plan = plan(config).await?;
    if plan.target != target {
        bail!(
            "the project's definitions changed during the handoff (handoff {} instead of {target}); \
             try again",
            plan.target
        );
    }
    match plan.resume.clone() {
        Some(landed) => Ok((resume(config, store, plan, &landed).await?, landed)),
        None => {
            let landed = run(config, store, &plan, request).await?;
            Ok((plan, landed))
        }
    }
}

/// Finishes the handoff whose definitions change landed as main commit `landed`: exports the
/// local state first unless the remote holds this engine's export at the target handoff, then
/// pushes main (unless the remote has it), records the handoff ref and reopens. Answers the
/// plan carried out.
async fn resume(
    config: &HandoffConfig,
    store: &RemoteStore,
    mut plan: HandoffPlan,
    landed: &str,
) -> Result<HandoffPlan> {
    let repository = &config.repo.location().repository;
    let remote_main = remote_main_now(config).await?;
    if let Some(remote) = &remote_main
        && remote != landed
        && !config
            .repo
            .git()
            .is_ancestor(repository, remote, landed)
            .await
    {
        return Err(HandoffRefused::MainDiverged {
            local: landed.to_string(),
            remote: remote.clone(),
        }
        .into());
    }
    if !exported(store, &plan).await? {
        plan = with_local_state(config, plan)?;
        export(config, store, &plan).await?;
    }
    confirm(config, store, &plan, landed, remote_main.as_deref()).await?;
    Ok(plan)
}

/// Whether the remote holds the export of `plan`: this engine's meta record at the target
/// handoff, which the export writes in the same atomic push as every other record.
async fn exported(store: &RemoteStore, plan: &HandoffPlan) -> Result<bool> {
    let inner = &store.inner;
    let remote = inner.fetch().await?;
    let Some(meta) = remote.get(&RecordKey::Meta.ref_name()) else {
        return Ok(false);
    };
    let record = inner
        .load(std::slice::from_ref(meta))
        .await?
        .pop()
        .flatten();
    Ok(record.is_some_and(|record| {
        record.handoff == plan.target && record.body == meta_body(&plan.engine)
    }))
}

/// `plan` exporting the local state as it reads now: its records, ledger, ceded claims and the
/// export step.
fn with_local_state(config: &HandoffConfig, mut plan: HandoffPlan) -> Result<HandoffPlan> {
    let state = config.source.read()?;
    let (records, ceded) = cede_claims(state.records);
    let export = HandoffStep::Export {
        records: records.len(),
        ledger_entries: state.ledger.len(),
    };
    let at = plan
        .steps
        .iter()
        .position(|step| *step == HandoffStep::TakeLock)
        .map_or(0, |at| at + 1);
    plan.steps.insert(at, export);
    plan.records = records;
    plan.ledger = state.ledger;
    plan.ceded = ceded;
    plan.not_exported = state.not_exported;
    Ok(plan)
}

/// The body of the meta record `engine`'s export writes.
fn meta_body(engine: &EngineId) -> String {
    format!("handed over from {LOCAL} to {GITHUB} by engine {engine}")
}

/// A test's crash right after the export: nothing more runs and nothing is released.
#[cfg(test)]
#[derive(Debug)]
pub(crate) struct Crashed;

#[cfg(test)]
impl fmt::Display for Crashed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the handoff stopped after the export")
    }
}

#[cfg(test)]
impl std::error::Error for Crashed {}

/// The steps under the lock: export, land, push main, record the handoff ref, reopen. Answers
/// the landed commit.
async fn run(
    config: &HandoffConfig,
    store: &RemoteStore,
    plan: &HandoffPlan,
    request: HandoffRequest,
) -> Result<String> {
    let git = config.repo.git().clone();
    let repository = config.repo.location().repository.clone();
    let remote_main = remote_main_now(config).await?;
    let local_main = git.rev_parse(&repository, MAIN_BRANCH).await?;
    if let Some(remote) = &remote_main
        && *remote != local_main
    {
        return Err(HandoffRefused::MainDiverged {
            local: local_main,
            remote: remote.clone(),
        }
        .into());
    }

    export(config, store, plan).await?;
    #[cfg(test)]
    if config.faults.crash_after_export {
        return Err(Crashed.into());
    }

    let change = DefinitionsChange {
        authority: &plan.authority,
        target: plan.target,
        subject: HANDOFF_SUBJECT,
    };
    let landed = land_definitions(config, change, request).await?;
    confirm(config, store, plan, &landed, remote_main.as_deref()).await?;
    Ok(landed)
}

/// Pushes main commit `landed` over `remote_main` (unless the remote has it already), records
/// the handoff ref of the plan's target at it and reopens the project. A failure leaves the
/// landing in place; running the handoff again resumes here.
async fn confirm(
    config: &HandoffConfig,
    store: &RemoteStore,
    plan: &HandoffPlan,
    landed: &str,
    remote_main: Option<&str>,
) -> Result<()> {
    if remote_main != Some(landed) {
        #[cfg(test)]
        let fault = config.faults.push_main.clone();
        #[cfg(not(test))]
        let fault: Option<PushFailure> = None;
        let pushed = match fault {
            Some(failure) => Err(failure),
            None => {
                config
                    .repo
                    .git()
                    .push_branch_cas(
                        &config.repo.location().repository,
                        &config.remote,
                        MAIN_BRANCH,
                        landed,
                        remote_main,
                        config.executor.timer(config.network_timeout),
                    )
                    .await
            }
        };
        if let Err(failure) = pushed {
            // A project whose landing pushes master to this remote already did. Whether it did
            // is best effort: the push's own failure is the one to explain.
            let now = remote_main_now(config).await.ok().flatten();
            if now.as_deref() != Some(landed) {
                return Err(anyhow!(
                    "the handoff landed as main commit {landed} here but pushing it to {} \
                     failed ({failure}); run the handoff again to push main and confirm it",
                    config.remote
                ));
            }
        }
    }
    let recorded = async {
        #[cfg(test)]
        if config.faults.record_handoff {
            bail!("the remote refused the handoff ref");
        }
        record_handoff_ref(
            store,
            &config.executor,
            config.network_timeout,
            plan.target,
            landed,
        )
        .await
    };
    recorded.await.with_context(|| {
        format!(
            "the handoff landed as main commit {landed} and the remote has it, but recording \
             the handoff ref failed; run the handoff again to confirm it"
        )
    })?;
    if let Err(error) = (config.reopen)(&config.repo) {
        log::error!(
            "the authority of project {} is github now, but reopening it here failed: {error:#}",
            config.repo.location().id
        );
    }
    Ok(())
}

/// The remote main, `None` when the remote has none.
pub(crate) async fn remote_main_now(config: &HandoffConfig) -> Result<Option<String>> {
    let reference = format!("refs/heads/{MAIN_BRANCH}");
    let listed = config
        .repo
        .git()
        .list_remote_refs(
            &config.repo.location().repository,
            &config.remote,
            &[reference.as_str()],
            config.executor.timer(config.network_timeout),
        )
        .await
        .map_err(|failure| StateError::RemoteUnreachable(failure.to_string()))?;
    Ok(listed
        .into_iter()
        .find(|(name, _)| *name == reference)
        .map(|(_, commit)| commit))
}

/// The swaps of the export: every record of `plan` at the target handoff, the ledger chain, the
/// meta record, and the deletion of leftover target records the plan no longer has, each leased
/// at what `remote` holds.
async fn export_swaps(
    store: &RemoteStore,
    plan: &HandoffPlan,
    remote: &RemoteRefs,
) -> Result<Vec<RefSwap>, StateError> {
    let inner = &store.inner;
    let mut swaps = Vec::new();
    let mut written = HashSet::new();
    for (key, body) in &plan.records {
        let reference = key.ref_name();
        let expected = remote.get(&reference).cloned();
        let commit = inner.commit(key, body, &[], expected.as_deref()).await?;
        written.insert(reference.clone());
        swaps.push(RefSwap {
            reference,
            new: Some(commit),
            expected,
        });
    }
    if !plan.ledger.is_empty() {
        let key = RecordKey::Ledger(plan.engine.clone());
        let reference = key.ref_name();
        let expected = remote.get(&reference).cloned();
        let mut tip: Option<String> = None;
        for entry in &plan.ledger {
            let parents: Vec<&str> = tip.as_deref().into_iter().collect();
            tip = Some(inner.commit(&key, entry, &parents, tip.as_deref()).await?);
        }
        written.insert(reference.clone());
        swaps.push(RefSwap {
            reference,
            new: tip,
            expected,
        });
    }
    let meta = RecordKey::Meta.ref_name();
    let expected = remote.get(&meta).cloned();
    let body = meta_body(&plan.engine);
    let commit = inner
        .commit(&RecordKey::Meta, &body, &[], expected.as_deref())
        .await?;
    written.insert(meta.clone());
    swaps.push(RefSwap {
        reference: meta,
        new: Some(commit),
        expected,
    });

    // Leftovers of an earlier attempt at the target handoff that the local state no longer has.
    let mut leftovers: BTreeMap<String, String> = BTreeMap::new();
    for (reference, commit) in remote {
        let Some(key) = RecordKey::parse_ref(reference) else {
            continue;
        };
        if matches!(key, RecordKey::Lock(_) | RecordKey::Handoff(_)) || written.contains(reference)
        {
            continue;
        }
        leftovers.insert(reference.clone(), commit.clone());
    }
    let commits: Vec<String> = leftovers.values().cloned().collect();
    let records = inner.load(&commits).await?;
    for ((reference, commit), record) in leftovers.into_iter().zip(records) {
        if record.is_some_and(|record| record.handoff == plan.target) {
            swaps.push(RefSwap {
                reference,
                new: None,
                expected: Some(commit),
            });
        }
    }
    Ok(swaps)
}

/// Writes every record of `plan` at the target handoff in one atomic push. Refused when the
/// remote already records the handoff to the target or holds a newer state.
async fn export(config: &HandoffConfig, store: &RemoteStore, plan: &HandoffPlan) -> Result<()> {
    let inner = &store.inner;
    let remote = inner.fetch().await?;
    if remote.contains_key(&RecordKey::Handoff(plan.target).ref_name()) {
        return Err(HandoffRefused::AlreadyHandedOver {
            target: plan.target,
        }
        .into());
    }
    if let Some(meta) = remote.get(&RecordKey::Meta.ref_name())
        && let Some(Some(record)) = inner.load(std::slice::from_ref(meta)).await?.pop()
        && record.handoff > plan.target
    {
        return Err(HandoffRefused::AlreadyHandedOver {
            target: record.handoff,
        }
        .into());
    }
    let swaps = export_swaps(store, plan, &remote).await?;
    #[cfg(test)]
    if let Some(failure) = config.faults.export.clone() {
        return Err(crate::store::remote_error(failure).into());
    }
    push_swaps(config, store, &swaps).await
}

async fn push_swaps(config: &HandoffConfig, store: &RemoteStore, swaps: &[RefSwap]) -> Result<()> {
    let inner = &store.inner;
    let git: &Git = &inner.config.git;
    git.push_cas(
        &inner.config.directory,
        &inner.config.remote,
        swaps,
        config.executor.timer(config.network_timeout),
    )
    .await
    .map_err(|failure| match failure {
        PushFailure::Stale => anyhow!(
            "another engine changed the remote state during the handoff; nothing was written, \
             try again"
        ),
        failure => crate::store::remote_error(failure).into(),
    })
}

/// The text of `project.toml` with its `[authority]` table replaced by `authority`.
pub(crate) fn with_authority(project: &str, authority: &AuthorityRecord) -> Result<String> {
    let mut root: toml::Table = project
        .parse()
        .context("the project file is not valid TOML")?;
    root.insert(
        "authority".to_string(),
        toml::Value::Table(authority.to_table()),
    );
    toml::to_string(&root).context("writing the project file")
}

/// The commit message of the working copy's own commit, which carries the trailer the
/// `protected-changes` check reads.
#[cfg(test)]
pub(crate) fn handoff_message(target: u64) -> String {
    format!("{HANDOFF_SUBJECT}\n\n{HANDOFF_TRAILER}: {target}\n")
}

/// The start of the line of a handoff's definitions change that names the engine that made it,
/// in the body (not a `Bongos-` trailer, which a squashed landing drops).
const HANDED_OVER_BY: &str = "Handed over by engine ";

/// The body line naming `engine` as the one that made a handoff's definitions change.
fn handed_over_by(engine: &EngineId) -> String {
    format!("{HANDED_OVER_BY}{engine}")
}

/// The engine that made the handoff's definitions change `commit`, from its message; `None`
/// when the message names none (a change made before engines were named there) or cannot be
/// read.
pub(crate) async fn landed_by(config: &HandoffConfig, commit: &str) -> Option<EngineId> {
    let message = config
        .repo
        .git()
        .run(
            &config.repo.location().repository,
            &["log", "-1", "--format=%B", commit],
        )
        .await
        .ok()?;
    message.lines().find_map(|line| {
        let engine = line.trim().strip_prefix(HANDED_OVER_BY)?;
        EngineId::new(engine.trim()).ok()
    })
}

/// The definitions change a handoff lands: `authority` at handoff `target`, under `subject`.
struct DefinitionsChange<'a> {
    authority: &'a AuthorityRecord,
    target: u64,
    subject: &'a str,
}

/// Lands `change` through the project's landing path (the local queue, or the remote main
/// under the shared `landing` lock while the project's opened authority lands there), as the
/// person of `request`; answers the landed commit. The person's land approval is recorded even
/// while the authority gives approvals elsewhere, since this change brings them back.
async fn land_definitions(
    config: &HandoffConfig,
    change: DefinitionsChange<'_>,
    request: HandoffRequest,
) -> Result<String> {
    let repo = &config.repo;
    let author = request.ctx.author.clone();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let name = format!("handoff-{}-{}", change.target, &suffix[..8]);
    let now = request.now;
    let copy = repo
        .create_working_copy(&name, "work/", &author, now)
        .await?;
    let landed = async {
        let project_file = copy.path.join("definitions").join("project.toml");
        let text = std::fs::read_to_string(&project_file)
            .with_context(|| format!("reading {}", project_file.display()))?;
        std::fs::write(&project_file, with_authority(&text, change.authority)?)
            .with_context(|| format!("writing {}", project_file.display()))?;
        let by = handed_over_by(&config.engine);
        repo.git()
            .commit_all(
                &copy.path,
                &format!(
                    "{}\n\n{by}\n\n{HANDOFF_TRAILER}: {}\n",
                    change.subject, change.target
                ),
                &Identity::default(),
            )
            .await?;
        let mut meta = ChangeMeta::new(change.subject, author);
        meta.body = by;
        let land = LandRequest {
            meta,
            mode: LandMode::Land,
        };
        let result = match request.proof_line {
            Some(line) => {
                repo.land_handoff_with_proof(&copy.change_id, land, request.ctx, line, now)
                    .await?
            }
            None => {
                repo.land_handoff_as_person(&copy.change_id, land, request.ctx, now)
                    .await?
            }
        };
        match result {
            LandingResult::Landed { commit } => Ok(commit),
            other => bail!("the definitions change of the handoff did not land: {other:?}"),
        }
    }
    .await;
    if landed.is_err()
        && let Err(error) = repo.abandon_now(&copy.change_id, now).await
    {
        log::error!(
            "removing the working copy {} of a handoff that did not land: {error:?}",
            copy.change_id
        );
    }
    landed
}
