//! The `WorkflowEngine` global: the definition layers, the live runs and the commands that work
//! on them. It exists only once workflows are on: [`init`](crate::init) creates it when
//! `workflows.enabled` is already true, and a command creates it on first use. While
//! `workflows.enabled` is false nothing creates it, so nothing is read, written or materialized.
//!
//! The run commands are methods here that features 27, 19 and 31 can call too. Each reads
//! what the app knows first (the work tree, the live-modes registry, the agent health), then locks
//! the [`Lifecycle`], then hands the status changes on: the live-modes registry is told and every
//! observer gets a [`WorkflowEvent::Changed`].
//!
//! Once [`WorkflowEngine::ensure`] made it, one loop per engine ticks the runs every
//! [`TICK_INTERVAL`]: it loads the runs on disk at the first work tree it sees, refreshes what the
//! runner reads from the app, ticks the [`Lifecycle`] and hands the changes on. Every command
//! ticks once too, so a start's first nodes begin at once. The lifecycle lock is never held
//! across [`WorkflowEngine::publish`] or an await. A quit stops every run's processes before the
//! app goes; turning `workflows.enabled` off interrupts the live runs and ends the loop.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use bongos_chat::model::Agent;
use bongos_chat::{AgentCommand, ChatHealth, Health, HealthState};
use bongos_project_repo::{
    CommitId, LiveSources, PeerIdentity, PinGuard, ProjectRepo, SnapshotReason,
};
use bongos_work::registry_engine::{ActiveRun, LiveModesRegistry, NeedsYouRegistry};
use bongos_work_model::commands::Context as WorkContext;
use bongos_work_model::layout::WORKFLOWS_DIR;
use bongos_work_model::now;
use bongos_work_model::store::{Task, WorkTree};
use bongos_work_model::{Author, AuthorKind};
use bongos_workflow_model::definition::{AgentKind, Outcome};
use bongos_workflow_model::layers::DEFINITION_FILE;
use bongos_workflow_model::record::{Attempt, RunSubject, RunToml, StartedBy, TodoRef};
use bongos_workflow_model::{
    Definition, Event, Failure, FailureReason, Layer, LayerDirs, NodeKey, RunState, StopOptions,
    ValidationContext,
};
use futures::StreamExt as _;
use gpui::{App, AppContext as _, AsyncApp, Global};
use serde_json::Value;
use settings::Settings as _;

use crate::WorkflowsSettings;
use crate::builtin_merge::{self, MergeRefusal, MergeRequest, MergeStyle, Merged};
use crate::builtin_nodes::BuiltinNodes;
use crate::completion::CompletionHooks;
use crate::definitions::{
    self, DefinitionError, NewDefinition, ProjectLayer, Report, SHIPPED_FILES, materialize,
    profile_layer_dir, project_layer_dir, project_layer_in, shipped_dir,
};
use crate::dispatch::{AppRunner, RunnerInputs, RunnerSnapshot};
use crate::extensions::EngineExtensions;
use crate::graph_edits::{GRAPH_EDITS_OFF, GraphEditReceipt, GraphEditRequest, GraphEditSinks};
use crate::landing::{ChangeRun, LandingRunEnd, LandingRunReport, LandingRuns};
use crate::lifecycle::{
    ClearOutcome, ClearedRun, GateField, GitWorktrees, HaltWorktrees, Lifecycle, Refusal,
    RefusalKind, RunId, RunStatus, RunTree, StartChecks, StartContext, StartRequest, StartSubject,
    WorkflowEvent, find_cleared, group_run_of,
};
use crate::mcp::{self, McpCache};
use crate::outcomes::{self, Delivered, Reported, RunOutcome};
use crate::project_sources::{self, RunProjects, WorkHolds, WorkflowActivity, WorkflowLiveSource};
use crate::runner_claude::ClaudeCli;
use crate::runner_program::Interpreter;
use crate::runtime::{GraphEditSubmission, Runner, Settlement};
use crate::sandbox_switch;
use crate::shipped::Template;
use crate::start_preflight::StartPreflights;
use crate::start_refusal::{OnRefusal, StartRefusalPolicy};
use crate::task_link::{self, Completed, Finale, Next, StoreWrites, TaskWrites, WriteCommand};
use crate::worktrees::{Git, RunWorktree, TaskCheckout};

/// The runner the engine's runs use.
pub type EngineRunner = Box<dyn Runner + Send>;

/// The lifecycle the engine shares with its live-modes source.
pub type SharedLifecycle = Arc<Mutex<Lifecycle<EngineRunner>>>;

/// Merges a run branch into its task branch (the final merge of a definition with no merge
/// node): the shipped merge with `git` in the app; tests script it. The task branch's new head.
pub type Merger = Arc<dyn Fn(&MergeRequest) -> Result<String, MergeRefusal> + Send + Sync>;

/// What `workflow: edit definition` opens.
pub enum EditTarget {
    /// The `workflow.toml` of a definition of the profile or old-format project layer.
    File(PathBuf),
    /// A definition of a project repository: its folder under `definitions/` (`workflows/<dir>`),
    /// opened in a new working copy of the repository.
    WorkingCopy { repo: ProjectRepo, folder: PathBuf },
}

/// How the engine finds the project repository of a run's task and reads its
/// `runs.unsandboxed`: [`bongos_work::project_repo_of`] and the project's value in the app; tests
/// script both.
#[derive(Clone)]
pub(crate) struct ProjectLookup {
    pub(crate) repo_of: Arc<dyn Fn(&Task, &App) -> Option<ProjectRepo> + Send + Sync>,
    pub(crate) switch_of: Arc<dyn Fn(&ProjectRepo) -> Option<toml::Value> + Send + Sync>,
}

impl Default for ProjectLookup {
    fn default() -> Self {
        Self {
            repo_of: Arc::new(|task, cx| bongos_work::project_repo_of(task, cx)),
            switch_of: Arc::new(|repo| repo.project_value(sandbox_switch::RUNS_UNSANDBOXED).value),
        }
    }
}

/// The layers one command reads, with the commit its project layer came from and the guard
/// that keeps that layer on disk.
pub struct TaskDirs {
    pub dirs: LayerDirs,
    /// The commit of the project repository the project layer was read from; `None` when the
    /// project layer is not a repository's.
    pub commit: Option<String>,
    /// The project repository of the task, for a task of a new-format project.
    pub repo: Option<ProjectRepo>,
    _layer: Option<ProjectLayer>,
}

/// The layers of definitions, resolved fresh by every command, and the live runs. Cheap to clone
/// (the runs are shared), so a command takes a copy to its background task.
#[derive(Clone)]
pub struct WorkflowEngine {
    dirs: LayerDirs,
    runs: SharedLifecycle,
    /// Where the runs' task changes are written (03's work store in the app).
    writes: Arc<dyn TaskWrites>,
    merger: Merger,
    /// The project repository of each run started in a new-format project.
    projects: RunProjects,
    /// The work-ahead hook of each run a lane works ahead of its parent, by run id.
    work_ahead: Arc<Mutex<BTreeMap<RunId, crate::runner_claude::WorkAheadHook>>>,
    /// Whether a node's gate reads the project's `[[gates]]` rules (`github_lanes.enabled`), set
    /// at every tick ([`crate::gate_policy`]).
    gate_policy_on: Arc<AtomicBool>,
    /// Whether a step reads the project's token grants (`workflows.scoped_tokens`), set at every
    /// tick ([`crate::token_policy`]).
    token_policy_on: Arc<AtomicBool>,
    /// Project id to the master commit its unattended approvals are on at.
    unattended: crate::gate_policy::UnattendedProjects,
    /// Project id to why every run start in it is refused, whatever started it
    /// ([`Self::refuse_starts`]).
    start_refusals: Arc<Mutex<BTreeMap<String, String>>>,
    /// The runs loaded from disk whose project is not known yet ([`Self::place_runs`]).
    unplaced: Arc<Mutex<BTreeSet<RunId>>>,
    /// The runs whose `runs.unsandboxed` was warned about as misread.
    misread: Arc<Mutex<BTreeSet<RunId>>>,
    /// How a loaded run's project and its `runs.unsandboxed` are read.
    lookup: ProjectLookup,
    /// The snapshots the engine gave runs that named none, held until the run succeeds or is
    /// cancelled (a failed run may be retried on it).
    pinned: Arc<Mutex<BTreeMap<RunId, PinGuard>>>,
    /// The projects a restore holds new work back in.
    holds: WorkHolds,
    /// The runs a landing check started and waits for.
    landing_waiters: LandingWaiters,
    /// Who waits for a gated run's start preflight to answer ([`Self::started`]).
    gate_waiters: GateWaiters,
    /// The MCP servers each agent CLI has, discovered in the background for the start checks.
    mcp: McpState,
    /// What the runner reads from the app, refreshed before every tick.
    inputs: RunnerInputs,
    snapshots: Arc<Mutex<SnapshotBuilder>>,
    /// The state of the engine's tick loop.
    ticker: Arc<Ticker>,
    /// The values the runners read off the main thread, shared with [`EngineExtensions`].
    wiring: Arc<crate::extensions::EngineWiring>,
    /// The attempts of runs being settled now: an attempt is settled by one task at a time, so its
    /// run-end graph edits are never landed by two, and a new attempt is never held up by the
    /// settlement of an earlier one.
    settling: Arc<Mutex<BTreeSet<(RunId, u32)>>>,
    /// The attempts offered for settling again while a settlement of theirs ran (a verification
    /// process stopped by an interrupt, say): settled again once that settlement is over.
    resettle: Arc<Mutex<BTreeSet<(RunId, u32)>>>,
    /// The attempts cancelled while their run-end graph edits land: the cancel waits for the
    /// landing's end, since a change holding the landing lock cannot be abandoned. A change that
    /// lands ends the run Succeeded with [`crate::graph_edits::RUN_END_CANCEL_NOTE`]; any other end
    /// ends it Cancelled.
    cancelling: Arc<Mutex<BTreeSet<(RunId, u32)>>>,
    /// The attempts whose run-end landing (the sink's `before_end`) is in flight here.
    landing_ends: Arc<Mutex<BTreeSet<(RunId, u32)>>>,
    /// Why a run was cancelled, for the cancels that name one ([`Self::cancel_ending`]). Memory
    /// only: no record carries it.
    cancel_reasons: Arc<Mutex<BTreeMap<RunId, FailureReason>>>,
}

/// How often the engine's loop ticks the runs.
pub const TICK_INTERVAL: Duration = Duration::from_millis(250);

/// The state of an engine's tick loop, shared by its clones.
#[derive(Default)]
pub(crate) struct Ticker {
    /// Whether a loop runs: there is at most one per engine.
    looping: AtomicBool,
    /// Whether the runs on disk are still to be loaded at the first work tree the engine sees
    /// (set when the app's engine is made).
    load_pending: AtomicBool,
    /// `workflows.enabled` was turned off: the live runs were interrupted and nothing ticks.
    off: AtomicBool,
    /// The app quit: nothing ticks again.
    quit: AtomicBool,
    /// The passes the loop made, for tests.
    pub(crate) passes: AtomicUsize,
    /// The lifecycle ticks (each with its snapshot refresh), for tests.
    pub(crate) ticks: AtomicUsize,
}

impl Ticker {
    fn stopped(&self) -> bool {
        self.off.load(Ordering::SeqCst) || self.quit.load(Ordering::SeqCst)
    }
}

/// The discoveries the start checks answer from. A discovery older than twice the refresh
/// interval is dropped, so a CLI that stopped answering goes back to skipping the check.
#[derive(Clone)]
struct McpState {
    cache: Arc<Mutex<McpCache>>,
    /// Whether the refresh loop of live runs is running.
    polling: Arc<AtomicBool>,
}

impl Default for McpState {
    fn default() -> Self {
        Self {
            cache: Arc::new(Mutex::new(McpCache::new(mcp::CACHE_TTL * 2))),
            polling: Arc::default(),
        }
    }
}

type LandingWaiters = Arc<Mutex<BTreeMap<RunId, LandingWaiter>>>;

/// A landing check waiting on a run: who hears its end, and the output field whose text a failure
/// end's detail carries ([`ChangeRun::failure_text`]).
pub(crate) struct LandingWaiter {
    pub(crate) reply: LandingReply,
    pub(crate) failure_text: Option<String>,
    /// The node whose last result a report carries ([`ChangeRun::result_of`]).
    pub(crate) result_of: Option<String>,
}

/// Who hears how a landing check's run ended: the end alone, or a report with the run's id and
/// a node's last result.
pub(crate) enum LandingReply {
    End(futures::channel::oneshot::Sender<LandingRunEnd>),
    Report(futures::channel::oneshot::Sender<LandingRunReport>),
}

impl From<futures::channel::oneshot::Sender<LandingRunEnd>> for LandingReply {
    fn from(sender: futures::channel::oneshot::Sender<LandingRunEnd>) -> Self {
        Self::End(sender)
    }
}

impl LandingWaiter {
    /// Tells the check `end` of a run that never started.
    fn send(self, end: LandingRunEnd) {
        self.send_report(LandingRunReport::of_end(end));
    }

    fn send_report(self, report: LandingRunReport) {
        match self.reply {
            LandingReply::End(reply) => {
                reply.send(report.end).ok();
            }
            LandingReply::Report(reply) => {
                reply.send(report).ok();
            }
        }
    }
}

fn git_merger() -> Merger {
    Arc::new(|request| {
        futures::executor::block_on(builtin_merge::merge(&Git::new("git"), request)).map(|merged| {
            match merged {
                Merged::FastForward { head } | Merged::MergeCommit { head } => head,
            }
        })
    })
}

impl fmt::Debug for WorkflowEngine {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WorkflowEngine")
            .field("dirs", &self.dirs)
            .finish_non_exhaustive()
    }
}

/// The senders waiting on the start preflight of each gated run.
type GateWaiters = Arc<
    Mutex<
        std::collections::HashMap<
            RunId,
            Vec<futures::channel::oneshot::Sender<Result<StartOutcome, String>>>,
        >,
    >,
>;

/// How the start of a run settled ([`WorkflowEngine::started`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartOutcome {
    /// The run started: it was not held for a start preflight, or the preflight passed.
    Started,
    /// The preflight refused it and the run waits on the environment instead of ending
    /// ([`crate::OnRefusal::Wait`]), with the text to show: "run <id> is waiting on the
    /// environment: <first problem>".
    Waiting(String),
}

impl Global for WorkflowEngine {}

/// The directories the engine of the running app is rooted at. Unset, it uses the real data and
/// home directories; tests set it to temporary directories before the engine is created.
#[derive(Clone, Debug)]
pub struct EngineRoots {
    pub data_dir: PathBuf,
    pub home: PathBuf,
}

impl Global for EngineRoots {}

/// Where the runner snapshot gets the texts that explain the engine-owned result fields; the app
/// sets it, and with none set the texts stay empty.
pub struct UnattendedTextsSource {
    pub(crate) shipped: Rc<dyn Fn(&App) -> crate::dispatch::UnattendedTexts>,
    /// The texts of a project that replaces the shipped ones; `None` keeps them.
    pub(crate) project: Option<ProjectTexts>,
}

type ProjectTexts = Rc<dyn Fn(&ProjectRepo, &App) -> Option<crate::dispatch::UnattendedTexts>>;

impl UnattendedTextsSource {
    pub fn set(source: impl Fn(&App) -> crate::dispatch::UnattendedTexts + 'static, cx: &mut App) {
        EngineExtensions::update(cx, |extensions| {
            let project = extensions
                .unattended_texts
                .get()
                .and_then(|source| source.project.clone());
            extensions.unattended_texts.set(Rc::new(Self {
                shipped: Rc::new(source),
                project,
            }));
        });
    }

    /// Reads the texts of a run's project where its run starts: `Some` for a project that
    /// replaces the shipped texts. Needs [`Self::set`] first.
    pub fn set_for_project(
        read: impl Fn(&ProjectRepo, &App) -> Option<crate::dispatch::UnattendedTexts> + 'static,
        cx: &mut App,
    ) {
        EngineExtensions::update(cx, |extensions| {
            if let Some(source) = extensions.unattended_texts.get() {
                extensions.unattended_texts.set(Rc::new(Self {
                    shipped: source.shipped.clone(),
                    project: Some(Rc::new(read)),
                }));
            }
        });
    }
}

/// What the app knows now that the runner snapshot is built from, read on the main thread. A
/// part that could not be read leaves the snapshot's last value in place.
pub(crate) struct AppReading {
    pub(crate) settings: WorkflowsSettings,
    /// The Claude command, its health and the base environment; `None` while there is no agent
    /// health to read.
    pub(crate) health: Option<HealthReading>,
    /// The MCP servers of each CLI with a fresh discovery; a CLI without one is absent.
    pub(crate) mcp: BTreeMap<AgentKind, BTreeSet<String>>,
}

/// The Claude CLI check (`ClaudeCli::check`) as a start in this process would make it now: `Ok`
/// with the CLI's command, `Err` with why none may start. `None` while the agent's health has not
/// been read yet (no health in this process, or its first check has not answered), so a caller
/// may wait for it.
pub fn claude_check_now(cx: &App) -> Option<Result<String, String>> {
    let health = ChatHealth::global(cx)?;
    let health = health.read(cx);
    let claude = health.health(Agent::Claude);
    if matches!(claude.state, HealthState::Unchecked | HealthState::Waiting)
        && claude.caps.is_none()
    {
        return None;
    }
    let command = bongos_chat::ChatsSettings::get_global(cx).claude.clone();
    Some(
        crate::runner_claude::ClaudeCli::check(&command, claude, health.env())
            .map(|cli| format!("{} ({})", cli.command, cli.program.display()))
            .map_err(|failure| failure.to_string()),
    )
}

/// Probes the agent's health again now and resolves once it is read, so a following
/// [`claude_check_now`] sees a CLI installed since the last round (a hosted job's install steps).
/// Resolves at once when there is no agent health in this process.
pub fn refresh_claude_check(cx: &mut App) -> gpui::Task<()> {
    let Some(health) = ChatHealth::global(cx) else {
        return gpui::Task::ready(());
    };
    health.update(cx, |health, cx| health.refresh_now(cx));
    bongos_chat::health::wait_for_probe(&health, cx)
}

/// As [`refresh_claude_check`], with `timeout` for each probe of this round, bypassing the spacing
/// of interactive refreshes. For a caller that probes again when the CLI did not answer.
pub fn refresh_claude_check_with_timeout(
    timeout: std::time::Duration,
    cx: &mut App,
) -> gpui::Task<()> {
    let Some(health) = ChatHealth::global(cx) else {
        return gpui::Task::ready(());
    };
    health.update(cx, |health, cx| {
        health.refresh_now_with_timeout(timeout, cx)
    });
    bongos_chat::health::wait_until_settled(&health, timeout, cx)
}

/// The agent health part of an [`AppReading`].
pub(crate) struct HealthReading {
    pub(crate) command: AgentCommand,
    pub(crate) health: Health,
    pub(crate) env: BTreeMap<String, String>,
}

impl AppReading {
    fn read(cache: &Mutex<McpCache>, cx: &App) -> Self {
        let settings = WorkflowsSettings::get_global(cx).clone();
        let health = ChatHealth::global(cx).map(|health| {
            let health = health.read(cx);
            HealthReading {
                command: bongos_chat::ChatsSettings::get_global(cx).claude.clone(),
                health: health.health(Agent::Claude).clone(),
                env: health.env().clone(),
            }
        });
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
        let now = Instant::now();
        let cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
        let mcp = [AgentKind::Claude]
            .into_iter()
            .filter_map(|kind| Some((kind, cache.get(kind, &cwd, now)?.servers.clone())))
            .collect();
        Self {
            settings,
            health,
            mcp,
        }
    }
}

/// Builds the runner's snapshots, running the Claude CLI and interpreter checks again only when
/// what they read changed, so a tick does no IO for them otherwise.
#[derive(Default)]
pub(crate) struct SnapshotBuilder {
    claude: Option<(AgentCommand, Health, BTreeMap<String, String>)>,
    interpreter: Option<(Option<String>, BTreeMap<String, String>)>,
}

impl SnapshotBuilder {
    /// The snapshot after `previous` with what `reading` holds. A failed health refresh (no
    /// health, or a CLI that did not answer its check) keeps the last Claude check and
    /// environment, and a CLI with no fresh MCP discovery keeps its last servers: nothing is
    /// cleared.
    pub(crate) fn refresh(
        &mut self,
        previous: &RunnerSnapshot,
        reading: AppReading,
    ) -> RunnerSnapshot {
        let mut next = previous.clone();
        next.agents = reading.settings.agents.clone();
        next.mcp_exclude = reading.settings.mcp_exclude.clone();
        next.programs = reading.settings.programs.clone();
        next.agent_confinement = reading.settings.agent_confinement.clone();
        next.usage_limit_patterns = reading.settings.usage_limit_patterns.clone();
        match reading.health {
            Some(found) => {
                let failed = found.health.state == HealthState::Unchecked;
                if !(failed && previous.claude.is_some()) {
                    let key = (found.command, found.health, found.env);
                    if self.claude.as_ref() != Some(&key) {
                        next.claude = Some(ClaudeCli::check(&key.0, &key.1, &key.2));
                        self.claude = Some(key.clone());
                    }
                    next.base_env = key.2;
                }
            }
            None if next.base_env.is_empty() => next.base_env = std::env::vars().collect(),
            None => {}
        }
        for (kind, servers) in reading.mcp {
            next.mcp_installed.insert(kind, servers);
        }
        let key = (
            reading.settings.programs.python.clone(),
            next.base_env.clone(),
        );
        if self.interpreter.as_ref() != Some(&key) {
            next.interpreter = Some(Interpreter::find(key.0.as_deref(), &key.1));
            self.interpreter = Some(key);
        }
        next
    }
}

/// `work.repositories` with their expanded checkout paths, as the lifecycle binds a run with no
/// task to its declared repository ([`Lifecycle::set_checkouts`]).
fn checkouts_of(cx: &App) -> Vec<(String, PathBuf)> {
    crate::builtin_run::work_checkouts(cx).into_iter().collect()
}

/// The files folders of the open project repositories whose state this process reads as a
/// client: another process holds their writer, and their runs.
fn files_held_elsewhere(cx: &App) -> Vec<PathBuf> {
    bongos_work::project_repos::OpenProjectRepos::listed(cx)
        .iter()
        .map(|loaded| loaded.repo())
        .filter(|repo| {
            repo.state()
                .is_some_and(|state| state.opened_writer().is_none())
        })
        .map(|repo| repo.location().files.clone())
        .collect()
}

impl WorkflowEngine {
    /// An engine over `dirs` with no runs, running nodes through the app's [`AppRunner`]; nothing
    /// is read or written.
    pub fn new(dirs: LayerDirs) -> Self {
        Self::with_wiring(dirs, Arc::default())
    }

    /// [`Self::new`] whose runners read `wiring`.
    pub fn with_wiring(dirs: LayerDirs, wiring: Arc<crate::extensions::EngineWiring>) -> Self {
        let inputs = RunnerInputs::default();
        let mut lifecycle = Lifecycle::new(
            Box::new(AppRunner::with_wiring(inputs.clone(), wiring.clone())) as EngineRunner,
            Box::new(GitWorktrees::system()),
            WorkflowsSettings::default(),
        );
        if let Some(store) = wiring.consents() {
            lifecycle.runtime_mut().set_consents(store);
        }
        lifecycle.set_wiring(wiring.clone());
        let mut engine = Self::with_lifecycle(dirs, lifecycle);
        engine.inputs = inputs;
        engine.wiring = wiring;
        engine
    }

    /// The values the engine's runners and landing checks read off the main thread.
    pub fn wiring(&self) -> &Arc<crate::extensions::EngineWiring> {
        &self.wiring
    }

    /// An engine over `dirs` driving `lifecycle` (tests give it a scripted runner).
    /// The engine holds a succeeded end for its task work (outcomes, the final merge, the todo:
    /// [`crate::task_link`]), so the lifecycle's runtime is set to hold it.
    pub fn with_lifecycle(dirs: LayerDirs, mut lifecycle: Lifecycle<EngineRunner>) -> Self {
        lifecycle.runtime_mut().hold_success(true);
        let projects = RunProjects::default();
        let gate_rules = crate::gate_policy::VerifiedGateRules::new(projects.clone());
        let gate_policy_on = gate_rules.enabled();
        let unattended = gate_rules.unattended_projects();
        lifecycle.runtime_mut().set_gate_rules(Box::new(gate_rules));
        let token_grants = crate::token_policy::VerifiedTokenGrants::new(projects.clone());
        let token_policy_on = token_grants.enabled();
        lifecycle
            .runtime_mut()
            .set_token_grants(Box::new(token_grants));
        Self {
            dirs,
            runs: Arc::new(Mutex::new(lifecycle)),
            writes: Arc::new(StoreWrites),
            merger: git_merger(),
            projects,
            work_ahead: Arc::default(),
            gate_policy_on,
            token_policy_on,
            unattended,
            start_refusals: Arc::default(),
            unplaced: Arc::default(),
            misread: Arc::default(),
            lookup: ProjectLookup::default(),
            pinned: Arc::default(),
            holds: WorkHolds::default(),
            landing_waiters: Arc::default(),
            gate_waiters: Arc::default(),
            mcp: McpState::default(),
            inputs: RunnerInputs::default(),
            snapshots: Arc::default(),
            ticker: Arc::default(),
            wiring: Arc::default(),
            settling: Arc::default(),
            resettle: Arc::default(),
            cancelling: Arc::default(),
            landing_ends: Arc::default(),
            cancel_reasons: Arc::default(),
        }
    }

    /// Switches the unattended approvals of project `project_id` on at master commit `commit`
    /// (`Some`) or off (`None`). Read at each gate that opens, so a change applies at the next one.
    pub fn set_unattended_approvals(&self, project_id: &str, commit: Option<String>) {
        let mut projects = self
            .unattended
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match commit {
            Some(commit) => {
                projects.insert(project_id.to_string(), commit);
            }
            None => {
                projects.remove(project_id);
            }
        }
    }

    /// Refuses every run start in project `project_id`, whoever starts it (a hand start, a lane, a
    /// trigger, the dispatcher, a landing check), with `reason`; `None` lifts the refusal.
    pub fn refuse_starts(&self, project_id: &str, reason: Option<String>) {
        let mut refusals = self
            .start_refusals
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match reason {
            Some(reason) => {
                refusals.insert(project_id.to_string(), reason);
            }
            None => {
                refusals.remove(project_id);
            }
        }
    }

    /// The master commit project `project_id` has unattended approvals switched on at; `None`
    /// while they are off.
    pub fn unattended_approvals(&self, project_id: &str) -> Option<String> {
        self.unattended
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(project_id)
            .cloned()
    }

    /// What the runner reads from the app (the [`AppRunner`]'s inputs for an engine made by
    /// [`WorkflowEngine::new`]).
    pub fn runner_inputs(&self) -> &RunnerInputs {
        &self.inputs
    }

    /// Reads the runner's inputs from the app now. An engine refreshes them on each tick of its
    /// runs, so one with no run (a branch job that runs a node detached) reads them here before
    /// [`Self::run_detached_node`], or its agent node finds Claude Code not checked.
    pub fn refresh_inputs(&self, cx: &App) {
        self.refresh_runner_inputs(cx);
    }

    /// Runs one node detached ([`crate::detached`]) through the shipped runners, blocking until it
    /// ends: call it off the main thread.
    pub fn run_detached_node(
        &self,
        request: crate::detached::DetachedNode,
    ) -> crate::detached::DetachedOutcome {
        let mut runner = AppRunner::with_wiring(self.inputs.clone(), self.wiring.clone());
        crate::detached::run_detached(&mut runner, request)
    }

    /// A bench for workflow test cases ([`crate::workflow_tests::CaseBench`]) started by
    /// `started_by`, whose agent nodes are `agent_nodes`: the app's runner over a copy of this
    /// engine's runner inputs, the settings, built-ins and test-mode rules of now, the app's start
    /// checks and work tree, and this engine's runs for the cap. `None` while the work tree is not
    /// loaded.
    pub fn case_bench(
        &self,
        started_by: StartedBy,
        agent_nodes: &[String],
        cx: &mut App,
    ) -> Option<crate::workflow_tests::CaseBench> {
        let tree = self.writes.tree(cx)?;
        self.refresh_runner_inputs(cx);
        let extra = crate::tool_policy::ExtraPolicyRules::of_run(
            &crate::tool_policy::PolicyRun {
                id: String::new(),
                started_by: Some(started_by),
                working_copy: None,
                test_mode: true,
            },
            agent_nodes,
            cx,
        );
        let inputs = RunnerInputs::new(self.inputs.snapshot());
        let runner = crate::workflow_tests::BenchRunner {
            inner: Box::new(AppRunner::with_wiring(inputs.clone(), self.wiring.clone())),
            inputs,
            extra,
        };
        let mut lifecycle = Lifecycle::new(
            Box::new(runner) as EngineRunner,
            Box::new(GitWorktrees::system()),
            WorkflowsSettings::get_global(cx).clone(),
        );
        lifecycle.set_wiring(self.wiring.clone());
        let builtins = BuiltinNodes::global(cx);
        lifecycle.runtime_mut().set_builtins(builtins);
        lifecycle
            .runtime_mut()
            .set_test_mode_rules(crate::tool_policy::TestModeRules::rules(cx));
        Some(crate::workflow_tests::CaseBench {
            lifecycle,
            checks: Box::new(AppChecks::read(&self.mcp.cache, &self.wiring, cx)),
            tree,
            engine_runs: Some(self.runs.clone()),
        })
    }

    #[cfg(test)]
    pub(crate) fn ticker(&self) -> &Ticker {
        &self.ticker
    }

    /// Refreshes the runner's snapshot from the app; a part that cannot be read keeps its last
    /// value ([`SnapshotBuilder::refresh`]). No lock is held while another is taken.
    fn refresh_runner_inputs(&self, cx: &App) {
        let reading = AppReading::read(&self.mcp.cache, cx);
        let prerequisite = reading.settings.env_waits;
        let previous = self.inputs.snapshot();
        let mut next = self
            .snapshots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .refresh(&previous, reading);
        next.refusing_runs = self.refusing_runs(cx);
        next.prerequisite = prerequisite;
        if let Some(source) =
            EngineExtensions::try_read(cx).and_then(|extensions| extensions.unattended_texts.get())
        {
            next.unattended_texts = (source.shipped)(cx);
            next.run_texts = match &source.project {
                Some(read) => self
                    .projects
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone()
                    .into_iter()
                    .filter_map(|(run, repo)| read(&repo, cx).map(|texts| (run, texts)))
                    .collect(),
                None => BTreeMap::new(),
            };
        }
        next.routing = self.routing_of_runs(cx);
        next.policy = self.policy_inputs(cx);
        next.extra_policy = self.extra_policy(cx);
        next.work_ahead = self
            .work_ahead
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        // The runtime records the refusals of these rules in test-mode runs, and refuses a
        // `command` wait they refuse.
        let test_rules = crate::tool_policy::TestModeRules::rules(cx);
        {
            let mut lifecycle = self.lifecycle();
            if lifecycle.runtime().test_mode_rules() != test_rules.as_slice() {
                lifecycle.runtime_mut().set_test_mode_rules(test_rules);
            }
        }
        if next != previous {
            self.inputs.set(next);
        }
    }

    /// What the tool-call policy of agent steps reads, at every refresh: whether it is on
    /// (`unattended_runs.enabled`), the secret patterns and the definitions folder of each run's
    /// project, whose `policy/` files its steps take.
    fn policy_inputs(&self, cx: &App) -> crate::tool_policy::PolicyInputs {
        let settings = WorkflowsSettings::get_global(cx);
        if !settings.env_waits {
            return crate::tool_policy::PolicyInputs::default();
        }
        let definitions = self
            .projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(run, repo)| {
                (
                    run.clone(),
                    repo.location()
                        .repository
                        .join(bongos_project_repo_model::layout::DEFINITIONS_DIR),
                )
            })
            .collect();
        crate::tool_policy::PolicyInputs {
            enabled: true,
            mode: None,
            secret_patterns: settings.policy_secret_patterns.clone(),
            definitions,
            hook_program: None,
        }
    }

    /// What the registered [`crate::tool_policy::ExtraPolicyRules`] add to the steps of each run
    /// that is not over, read at every refresh whatever `unattended_runs.enabled` says (a source
    /// may force the policy on). Empty while no source is registered.
    fn extra_policy(&self, cx: &App) -> crate::tool_policy::ExtraPolicies {
        use crate::tool_policy::{ExtraPolicies, ExtraPolicyRules, PolicyRun};
        if !ExtraPolicyRules::any(cx) {
            return ExtraPolicies::default();
        }
        let runs: Vec<(PolicyRun, Vec<String>)> = {
            let lifecycle = self.lifecycle();
            lifecycle
                .all_runs()
                .into_iter()
                .filter(|run| lifecycle.state(run).is_some_and(|state| !state.is_over()))
                .filter_map(|run| {
                    let definition = lifecycle.runtime().definition(&run)?;
                    let nodes = definition
                        .nodes
                        .iter()
                        .filter(|node| {
                            node.kind.value == bongos_workflow_model::definition::NodeKind::Agent
                        })
                        .map(|node| node.name.clone())
                        .collect();
                    let binding = lifecycle.binding(&run);
                    let started_by = binding
                        .as_ref()
                        .and_then(|binding| binding.setup.facts.started_by)
                        .or_else(|| lifecycle.record(&run).map(|record| record.started_by));
                    let test_mode = binding
                        .as_ref()
                        .is_some_and(|binding| binding.setup.facts.test_mode)
                        || lifecycle
                            .record(&run)
                            .is_some_and(|record| record.test_mode);
                    let working_copy = binding
                        .map(|binding| binding.worktree.path)
                        .filter(|path| !path.as_os_str().is_empty());
                    Some((
                        PolicyRun {
                            id: run,
                            started_by,
                            working_copy,
                            test_mode,
                        },
                        nodes,
                    ))
                })
                .collect()
        };
        ExtraPolicies {
            sources: true,
            runs: runs
                .into_iter()
                .map(|(run, nodes)| {
                    let extra = ExtraPolicyRules::of_run(&run, &nodes, cx);
                    (run.id, extra)
                })
                .collect(),
        }
    }

    /// The routing table landed for the project of each run, read at every refresh through the
    /// app's [`crate::model_routing::RoutingSeam`]; empty while none is set.
    fn routing_of_runs(&self, cx: &App) -> BTreeMap<RunId, crate::model_routing::LandedRouting> {
        if !crate::model_routing::RoutingSeam::is_set(cx) {
            return BTreeMap::new();
        }
        let projects = self
            .projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        projects
            .into_iter()
            .filter_map(|(run, repo)| {
                crate::model_routing::RoutingSeam::read(&repo, cx).map(|landed| (run, landed))
            })
            .collect()
    }

    /// The runs whose project's `runs.unsandboxed` refuses unsandboxed starts, read at every
    /// refresh ([`sandbox_switch::refusing_runs`]). The loaded runs whose project is not known
    /// yet are placed again first; those still unplaced refuse too (fail closed).
    fn refusing_runs(&self, cx: &App) -> BTreeSet<RunId> {
        self.place_unplaced(cx);
        let projects = self
            .projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let values = projects
            .into_iter()
            .map(|(run, repo)| {
                let value = (self.lookup.switch_of)(&repo);
                (run, value)
            })
            .collect::<Vec<_>>();
        let mut misread = self.misread.lock().unwrap_or_else(PoisonError::into_inner);
        let mut refusing = sandbox_switch::refusing_runs(values, &misread);
        *misread = refusing.misread;
        drop(misread);
        for warning in refusing.warnings {
            log::warn!("workflows: {warning}");
        }
        refusing.runs.extend(
            self.unplaced
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .cloned(),
        );
        refusing.runs
    }

    /// [`Self::place_runs`] of the loaded runs whose project is not known yet, when there are any
    /// and the work tree is loaded.
    fn place_unplaced(&self, cx: &App) {
        let unplaced = self
            .unplaced
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if unplaced.is_empty() {
            return;
        }
        if let Some(tree) = self.writes.tree(cx) {
            self.place_runs(unplaced, &tree, cx);
        }
    }

    /// Records the project repository of each of `runs` (loaded from disk, so the start never
    /// recorded it) for [`Self::refusing_runs`] and the restore holds. A run whose subject is not
    /// in `tree`, or whose new-format project's repository is not open yet, stays unplaced: it
    /// refuses unsandboxed starts and is placed again at every refresh. A run of an old-format
    /// project has no project repository and nothing to place.
    fn place_runs(&self, runs: impl IntoIterator<Item = RunId>, tree: &WorkTree, cx: &App) {
        let subjects: Vec<(RunId, Option<RunSubject>)> = {
            let lifecycle = self.lifecycle();
            runs.into_iter()
                .map(|run| {
                    let subject = lifecycle.record(&run).map(|record| record.subject.clone());
                    (run, subject)
                })
                .collect()
        };
        let mut placed = Vec::new();
        let mut unplaced = Vec::new();
        let mut done = Vec::new();
        for (run, subject) in subjects {
            let task = match &subject {
                // A run no longer loaded has nothing to place.
                None => None,
                Some(RunSubject::Task { id }) => tree.task_by_id(id),
                Some(RunSubject::Project { id }) => tree
                    .projects
                    .iter()
                    .map(|project| &project.task)
                    .find(|task| task.id() == Some(id.as_str())),
            };
            match (subject.is_some(), task) {
                (false, _) => done.push(run),
                (true, None) => unplaced.push(run),
                (true, Some(task)) => match (self.lookup.repo_of)(task, cx) {
                    Some(repo) => placed.push((run, repo)),
                    None if task.definition.is_some() => unplaced.push(run),
                    None => done.push(run),
                },
            }
        }
        {
            let mut projects = self.projects.lock().unwrap_or_else(PoisonError::into_inner);
            for (run, repo) in &placed {
                projects.insert(run.clone(), repo.clone());
            }
        }
        let mut waiting = self.unplaced.lock().unwrap_or_else(PoisonError::into_inner);
        for run in placed.iter().map(|(run, _)| run).chain(&done) {
            waiting.remove(run);
        }
        for run in unplaced {
            if waiting.insert(run.clone()) {
                log::warn!(
                    "workflows: run {run}: its project is not open yet, so it starts nothing unsandboxed until it is"
                );
            }
        }
    }

    /// One tick of the runs: the runner's snapshot is refreshed, then the lifecycle ticks under
    /// the current settings. Does nothing (and reads nothing) while no run is loaded, after a
    /// quit, or while workflows are off. Whether anything changed; the caller publishes.
    fn tick_runs(&self, cx: &mut App) -> bool {
        if self.ticker.stopped() {
            return false;
        }
        {
            let lifecycle = self.lifecycle();
            if lifecycle.all_runs().is_empty() {
                return false;
            }
        }
        self.ticker.ticks.fetch_add(1, Ordering::SeqCst);
        self.refresh_runner_inputs(cx);
        let settings = WorkflowsSettings::get_global(cx).clone();
        let graph_edits = GraphEditSinks::is_set(cx);
        self.token_policy_on
            .store(settings.scoped_tokens, Ordering::SeqCst);
        self.gate_policy_on.store(
            bongos_project_repo::GithubLanesSettings::try_get(cx)
                .is_some_and(|settings| settings.enabled),
            Ordering::SeqCst,
        );
        let fan_out_checks = bongos_project_repo::GithubLanesSettings::try_get(cx)
            .is_some_and(|settings| settings.fan_out_checks);
        let mut lifecycle = self.lifecycle();
        lifecycle.set_settings(settings);
        lifecycle.set_needs(bongos_project_repo::installed_rules(cx).node_key_rule("needs"));
        lifecycle.set_checkouts(checkouts_of(cx));
        lifecycle.runtime_mut().set_graph_edits(graph_edits);
        lifecycle.runtime_mut().set_fan_out_checks(fan_out_checks);
        lifecycle
            .runtime_mut()
            .set_start_gates(crate::env_waits::NodeStartGates::any(cx));
        lifecycle
            .runtime_mut()
            .set_detached_programs(crate::builtin_nodes::DetachedBuiltins::global(cx).names());
        lifecycle.tick_with(&mut app_freeze(cx))
    }

    /// Loads the runs on disk once, at the first work tree the app's engine sees. A run that
    /// cannot be loaded is logged and skipped; orphan processes are logged with what became of
    /// them. The runs of a project whose writer another process holds (a window that is a client
    /// of an engine host) are that process's and are not loaded here.
    fn load_runs_once(&self, cx: &mut App) {
        if !self.ticker.load_pending.load(Ordering::SeqCst) {
            return;
        }
        let Some(tree) = self.writes.tree(cx) else {
            return;
        };
        // A tree with no project yet (the engine host's project is still opening) holds no run to
        // load, and loading now would leave the runs of the project unloaded for good.
        if tree.projects.is_empty() {
            return;
        }
        if !self.ticker.load_pending.swap(false, Ordering::SeqCst) {
            return;
        }
        let checkouts = checkouts_of(cx);
        let report = {
            let mut lifecycle = self.lifecycle();
            lifecycle.set_checkouts(checkouts);
            lifecycle.load_runs_except(&tree, &files_held_elsewhere(cx))
        };
        match report {
            Ok(report) => {
                for (path, reason) in &report.skipped {
                    log::warn!("workflows: did not load {}: {reason}", path.display());
                }
                for (run, orphans) in &report.orphans {
                    for (key, outcome) in orphans {
                        log::info!("workflows: run {run}, {key}: leftover process {outcome:?}");
                    }
                }
                if !report.loaded.is_empty() {
                    log::info!("workflows: loaded {} runs", report.loaded.len());
                }
                self.place_runs(report.loaded, &tree, cx);
            }
            Err(error) => log::error!("workflows: could not load the runs: {error}"),
        }
        self.publish(cx);
    }

    /// Reads again, from their records, the runs of the projects another process writes (a
    /// window that is a client of an engine host), so the Runs panel, the status item, the
    /// needs-you list and the run view show them ([`Lifecycle::observe_runs`]). Only the runs whose
    /// files changed are read again; nothing is written, no lock is taken and nothing drives them
    /// here. A change tells the views, never the engine's observers: those act on runs this
    /// process drives.
    pub fn refresh_observed_runs(&self, cx: &mut App) {
        let held = files_held_elsewhere(cx);
        let changed = if held.is_empty() {
            self.lifecycle().observe_runs(&WorkTree::default(), &[])
        } else {
            let Some(tree) = self.writes.tree(cx) else {
                return;
            };
            self.lifecycle().observe_runs(&tree, &held)
        };
        if changed {
            NeedsYouRegistry::changed(cx);
            crate::status_item::changed(cx);
            crate::run_view::refresh_views(cx);
        }
    }

    /// One pass of the loop; whether the loop goes on.
    fn loop_pass(&self, cx: &mut App) -> bool {
        if self.ticker.stopped() || !WorkflowsSettings::get_global(cx).enabled {
            return false;
        }
        self.ticker.passes.fetch_add(1, Ordering::SeqCst);
        self.load_runs_once(cx);
        self.refresh_observed_runs(cx);
        if self.tick_runs(cx) {
            self.publish(cx);
        }
        self.start_adoptions(cx);
        true
    }

    /// Adopts the bundles of finished placed keys through their detached built-ins
    /// ([`crate::builtin_nodes::DetachedBuiltin::adopt`]); each adoption's end is handed back to
    /// the runtime, which appends the key's finish at the next tick, and the runs are woken.
    fn start_adoptions(&self, cx: &mut App) {
        let adoptions = self.lifecycle().runtime_mut().take_adoptions();
        if adoptions.is_empty() {
            return;
        }
        let builtins = crate::builtin_nodes::DetachedBuiltins::global(cx);
        for adoption in adoptions {
            let builtin = adoption
                .program
                .as_deref()
                .and_then(|program| builtins.get(program));
            let subject = self.lifecycle().node_subject(&adoption.run);
            let task = match builtin {
                Some(builtin) => builtin.adopt(&adoption.key, &subject, &adoption.bundle, cx),
                None => gpui::Task::ready(Err(format!(
                    "no built-in '{}' is registered to adopt it",
                    adoption.program.as_deref().unwrap_or_default()
                ))),
            };
            let engine = self.clone();
            cx.spawn(async move |cx| {
                let result = task.await;
                cx.update(|cx| {
                    engine.lifecycle().runtime_mut().adopted(&adoption, result);
                    engine.wake(cx);
                });
            })
            .detach();
        }
    }

    /// Starts the engine's tick loop unless one runs already: every [`TICK_INTERVAL`] it loads
    /// the runs once, ticks and publishes. It ends after a quit or once workflows are off.
    pub(crate) fn run_loop(&self, cx: &mut App) {
        if self.ticker.looping.swap(true, Ordering::SeqCst) {
            return;
        }
        let engine = self.clone();
        cx.spawn(async move |cx| {
            loop {
                cx.background_executor().timer(TICK_INTERVAL).await;
                if !cx.update(|cx| engine.loop_pass(cx)) {
                    break;
                }
            }
            engine.ticker.looping.store(false, Ordering::SeqCst);
        })
        .detach();
    }

    /// Makes this the app's engine: the global, with its quit hook, its watch on
    /// `workflows.enabled`, the runs on disk loaded at the first work tree, and its tick loop.
    pub(crate) fn attach(&self, cx: &mut App) {
        cx.set_global(self.clone());
        // The quit closure stops every process before it returns: gpui gives the future it
        // returns only a short time. Weak, so the hook does not keep the runs alive.
        let runs = Arc::downgrade(&self.runs);
        let ticker = self.ticker.clone();
        cx.on_app_quit(move |_| {
            ticker.quit.store(true, Ordering::SeqCst);
            if let Some(runs) = runs.upgrade() {
                runs.lock().unwrap_or_else(PoisonError::into_inner).quit();
            }
            async {}
        })
        .detach();
        let engine = self.clone();
        cx.observe_global::<settings::SettingsStore>(move |cx| engine.follow_enabled(cx))
            .detach();
        self.ticker.load_pending.store(true, Ordering::SeqCst);
        self.run_loop(cx);
    }

    /// Follows `workflows.enabled`: turned off, every live run's processes stop and the runs are
    /// interrupted, and the loop ends; turned on again, the loop starts again.
    fn follow_enabled(&self, cx: &mut App) {
        if WorkflowsSettings::get_global(cx).enabled {
            if self.ticker.off.swap(false, Ordering::SeqCst) {
                self.run_loop(cx);
            }
            return;
        }
        if self.ticker.off.swap(true, Ordering::SeqCst) {
            return;
        }
        let interrupted = self.lifecycle().interrupt_all();
        if interrupted {
            self.publish(cx);
        }
    }

    /// Discovers the MCP servers of the agent CLIs on the background executor, for the start
    /// checks. Resolves when the discovery has ended; `mcp list` is cut off after
    /// [`mcp::LIST_TIMEOUT`], and then the checks skip the MCP servers.
    pub fn refresh_mcp(&self, cx: &mut App) -> gpui::Task<()> {
        let (home, data_dir) = match cx.try_global::<EngineRoots>() {
            Some(roots) => (roots.home.clone(), roots.data_dir.clone()),
            None => (util::paths::home_dir().clone(), paths::data_dir().clone()),
        };
        let mut env: BTreeMap<String, String> = std::env::vars().collect();
        let mut programs = BTreeMap::new();
        let mut targets = Vec::new();
        if let Some(health) = ChatHealth::global(cx) {
            let health = health.read(cx);
            env = health.env().clone();
            let command = bongos_chat::ChatsSettings::get_global(cx)
                .claude
                .command
                .clone();
            if let Some(program) = bongos_chat::find_program(&command, &env) {
                programs.insert(AgentKind::Claude, program);
            }
            let has_mcp = health
                .health(Agent::Claude)
                .caps
                .as_ref()
                .is_some_and(|caps| caps.has_subcommand("mcp"));
            targets.push((AgentKind::Claude, has_mcp));
        }
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
        let lister = mcp::ProcessLister {
            programs,
            env,
            scratch: data_dir.join("workflows").join("mcp-scratch"),
            timeout: mcp::LIST_TIMEOUT,
        };
        let location = mcp::Location::new(cwd, home);
        let cache = self.mcp.cache.clone();
        cx.background_spawn(async move {
            mcp::refresh(&cache, Instant::now(), &targets, &lister, &location);
        })
    }

    /// Refreshes the MCP discovery every [`mcp::CACHE_TTL`] while runs are live. One loop at a
    /// time; it ends when no run is live.
    fn keep_mcp_fresh(&self, cx: &mut App) {
        if self.mcp.polling.swap(true, Ordering::SeqCst) {
            return;
        }
        let engine = self.clone();
        cx.spawn(async move |cx| {
            loop {
                cx.background_executor().timer(mcp::CACHE_TTL).await;
                if engine.lifecycle().active_runs().is_empty() {
                    break;
                }
                let refresh = cx.update(|cx| engine.refresh_mcp(cx));
                refresh.await;
            }
            engine.mcp.polling.store(false, Ordering::SeqCst);
        })
        .detach();
    }

    /// The same engine writing task changes through `writes`.
    pub fn with_task_writes(mut self, writes: Arc<dyn TaskWrites>) -> Self {
        self.writes = writes;
        self
    }

    /// The same engine finding projects and their `runs.unsandboxed` through `lookup`.
    #[cfg(test)]
    pub(crate) fn with_project_lookup(mut self, lookup: ProjectLookup) -> Self {
        self.lookup = lookup;
        self
    }

    /// Records `repo` as the open project repository of `run`, as a start from it would.
    #[cfg(test)]
    pub(crate) fn place_run(&self, run: &str, repo: ProjectRepo) {
        self.projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(run.to_string(), repo);
    }

    /// The same engine merging with `merger`.
    pub fn with_merger(mut self, merger: Merger) -> Self {
        self.merger = merger;
        self
    }

    /// The engine of the running app: the shipped directory of this version (written when
    /// missing), the profile directory under the home directory. The roots come from
    /// [`EngineRoots`] when it is set, else from the real data and home directories. The project
    /// layer of a new-format task is read per command ([`WorkflowEngine::dirs_for`]); the one set
    /// with [`WorkflowEngine::with_project`] is that of an old-format project.
    fn open(cx: &mut App) -> Self {
        let version = release_channel::AppVersion::global(cx);
        let version = format!("{}.{}.{}", version.major, version.minor, version.patch);
        let (data_dir, home) = match cx.try_global::<EngineRoots>() {
            Some(roots) => (roots.data_dir.clone(), roots.home.clone()),
            None => (paths::data_dir().clone(), util::paths::home_dir().clone()),
        };
        let shipped = shipped_dir(&data_dir, &version);
        if let Err(error) = materialize(&shipped, SHIPPED_FILES) {
            log::warn!("workflows: could not write the shipped definitions: {error}");
        }
        let wiring = EngineExtensions::update(cx, |extensions| extensions.wiring.clone());
        wiring.set_protected(
            bongos_project_repo::project_hooks_or_install(cx)
                .protected_locations
                .clone(),
        );
        Self::with_wiring(
            LayerDirs {
                shipped: Some(shipped),
                profile: Some(profile_layer_dir(
                    &home,
                    WorkflowsSettings::get_global(cx).definitions_dir.as_deref(),
                )),
                project: None,
            },
            wiring,
        )
    }

    /// The same engine with the project layer set to `dir`.
    pub fn with_project(mut self, dir: Option<PathBuf>) -> Self {
        self.dirs.project = dir;
        self
    }

    /// The global engine, created on first use (registering the `workflows` live-modes source and
    /// starting its tick loop). `None` while `workflows.enabled` is false, when nothing may be
    /// read or written; an engine made before workflows were turned off stays idle until they
    /// are turned on again.
    pub fn ensure(cx: &mut App) -> Option<Self> {
        if !WorkflowsSettings::get_global(cx).enabled {
            return None;
        }
        if let Some(engine) = cx.try_global::<Self>() {
            return Some(engine.clone());
        }
        let engine = Self::open(cx);
        engine.use_builtins(cx);
        crate::admission::use_registered(&engine, cx);
        cx.set_global(engine.clone());
        crate::sources::register(&engine, cx);
        engine.register_project_sources(cx);
        engine.install_landing_runs(cx);
        crate::gates::register(&engine, cx);
        crate::token_preflight::register(&engine, cx);
        crate::run_view::observe_focus(&engine, cx);
        engine.attach(cx);
        Some(engine)
    }

    /// Runs the program nodes of the built-ins registered in the app ([`BuiltinNodes`]),
    /// including those registered later, through them.
    pub fn use_builtins(&self, cx: &mut App) {
        let builtins = BuiltinNodes::global(cx);
        self.lifecycle().runtime_mut().set_builtins(builtins);
    }

    pub fn dirs(&self) -> &LayerDirs {
        &self.dirs
    }

    /// Ticks the runs now and publishes what changed, as the loop's next pass would: for what
    /// another crate knows changed (a pool granted to a waiting key).
    pub fn wake(&self, cx: &mut App) {
        if self.tick_runs(cx) {
            self.publish(cx);
        }
        self.start_adoptions(cx);
    }

    /// The id of the project run `run` belongs to, once it was placed.
    pub fn run_project_id(&self, run: &str) -> Option<String> {
        self.projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(run)
            .map(|repo| repo.location().id.clone())
    }

    /// The project repository run `run` was placed in, read without the lock on the runs, so a
    /// freeze the engine asks for inside its own tick may call it. A project run's subject is
    /// its project's top task, whose id is not the repository's id: this is the way from a run
    /// to its repository. `None` until the run was placed.
    pub fn run_project_repo(&self, run: &str) -> Option<ProjectRepo> {
        self.projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(run)
            .cloned()
    }

    /// The layers a command on `task` reads: the engine's own, with the project layer of a
    /// new-format task read from its project's verified commit. The layer stays materialized
    /// until the result is dropped. An old-format task, or none, gets the engine's layers as
    /// they are.
    pub fn dirs_for(&self, task: Option<&Task>, cx: &App) -> Result<TaskDirs, Refusal> {
        self.dirs_at(task, None, cx)
    }

    /// [`Self::dirs_for`] with the project layer read from `commit` instead of the verified
    /// commit when one is given; a task with no project repository cannot honor it.
    pub fn dirs_at(
        &self,
        task: Option<&Task>,
        commit: Option<CommitId>,
        cx: &App,
    ) -> Result<TaskDirs, Refusal> {
        let mut dirs = self.dirs.clone();
        let repo = task.and_then(|task| bongos_work::project_repo_of(task, cx));
        if let Some(commit) = &commit
            && repo.is_none()
        {
            return Err(Refusal::new(
                RefusalKind::BadRequest,
                format!(
                    "The run asks for the definitions of commit {}, but its project has no repository.",
                    commit.0
                ),
                "Start it without a definition commit.",
            ));
        }
        let layer = match repo
            .as_ref()
            .map(|repo| project_layer_in(repo, commit.clone()))
            .transpose()
        {
            Ok(layer) => layer,
            Err(error) => {
                return Err(Refusal::new(
                    RefusalKind::Io,
                    format!("Could not read the project's workflows: {error:#}."),
                    "Check the project repository, then try again.",
                ));
            }
        };
        if let Some(layer) = &layer {
            dirs.project = Some(layer.dir.clone());
        } else if let Some(task) = task {
            // An old-format task reads its project's folder under the work root.
            let root = bongos_work::WorkStore::global(cx)
                .and_then(|store| store.read(cx).snapshot())
                .map(|tree| tree.root.clone());
            if let Some(dir) = root.and_then(|root| old_format_layer(&root, task)) {
                dirs.project = Some(dir);
            }
        }
        // The setting is live: a changed `definitions_dir` applies to the next command.
        if let Some(definitions_dir) = WorkflowsSettings::get_global(cx).definitions_dir.clone() {
            dirs.profile = Some(definitions_dir);
        }
        Ok(TaskDirs {
            commit: layer.as_ref().map(|layer| layer.commit.0.clone()),
            dirs,
            repo,
            _layer: layer,
        })
    }

    /// [`Self::dirs_for`] the task `task_id` of the loaded work tree.
    fn dirs_for_id(&self, task_id: &str, cx: &App) -> Result<TaskDirs, Refusal> {
        let tree = self.writes.tree(cx);
        self.dirs_for(tree.as_ref().and_then(|tree| tree.task_by_id(task_id)), cx)
    }

    /// The live runs. Never held across a call into the live-modes registry, whose `workflows`
    /// source locks it too.
    pub fn lifecycle(&self) -> MutexGuard<'_, Lifecycle<EngineRunner>> {
        self.runs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lands a document for `node` of `run` in the task's folder or its group's folder, through
    /// the document sink, with the run's documents view as its base. What the `document-write`
    /// built-in and the document MCP tool share. Refusals are failures of the node.
    pub fn write_document(
        &self,
        run: &str,
        node: &NodeKey,
        path: &str,
        folder: bongos_project_repo_model::documents::DocumentFolder,
        content: Vec<u8>,
        cx: &mut App,
    ) -> gpui::Task<Result<crate::project_writes::DocumentReceipt, bongos_workflow_model::Failure>>
    {
        let Some(binding) = self.lifecycle().binding(run) else {
            return gpui::Task::ready(Err(bongos_workflow_model::Failure::new(
                bongos_workflow_model::FailureReason::DocumentRefused,
                Some(node.clone()),
                format!("{run} is not a loaded run"),
            )));
        };
        crate::builtin_document_write::write_in_view(
            crate::builtin_document_write::ViewWrite {
                run_dir: binding.run_dir.clone(),
                run: run.to_string(),
                key: node.clone(),
                attempt: crate::builtin_document_write::attempt_of_dir(&binding.attempt_dir),
                path: path.to_string(),
                folder,
                content,
            },
            cx,
        )
    }

    /// Pushes an item onto `queue` for `node` of `run` through the queue push sink, as the run's
    /// workflow, with the run's unattended state. What the `queue-push` built-in and the queue
    /// MCP tool share. Refusals are failures of the node.
    pub fn push_queue_item(
        &self,
        run: &str,
        node: &NodeKey,
        args: crate::project_writes::QueuePushArgs,
        cx: &mut App,
    ) -> gpui::Task<Result<crate::builtin_queue_push::PushOutcome, bongos_workflow_model::Failure>>
    {
        let Some(binding) = self.lifecycle().binding(run) else {
            return gpui::Task::ready(Err(bongos_workflow_model::Failure::new(
                bongos_workflow_model::FailureReason::QueuePushRefused,
                Some(node.clone()),
                format!("{run} is not a loaded run"),
            )));
        };
        crate::builtin_queue_push::push(
            crate::builtin_queue_push::PushRequest {
                run: run.to_string(),
                workflow: binding.workflow.clone(),
                key: node.clone(),
                unattended: binding.setup.facts.unattended,
                queue: args.queue,
                fields: args.fields,
                before: args.before,
                after: args.after,
                areas: args.areas,
                paths: args.paths,
            },
            cx,
        )
    }

    /// Appends one line to the record log `name` through the record sink, as the request `id`
    /// (the sink lands a line once per id). On a hosted job the strings of `fields` are scrubbed
    /// first; a local run stores them as given. Needs no node: what the `record-append` built-in
    /// and the record agent tools share.
    pub fn append_record(
        &self,
        id: String,
        name: String,
        fields: serde_json::Value,
        cx: &mut App,
    ) -> gpui::Task<
        Result<crate::project_writes::RecordReceipt, crate::project_writes::RecordRefusal>,
    > {
        crate::builtin_records::append(id, name, fields, false, cx)
    }

    /// The lines of the record log `name` that `query` selects at `now`, oldest first, read from
    /// the project's records source. An error is why they could not be read, naming the log.
    pub async fn read_records(
        &self,
        name: &bongos_project_repo_model::records::LogName,
        query: bongos_project_repo_model::records::Query,
        now: chrono::DateTime<chrono::Utc>,
        cx: &gpui::AsyncApp,
    ) -> Result<Vec<bongos_project_repo_model::records::RecordLine>, String> {
        crate::builtin_records::read(name, query, now, cx).await
    }

    /// Builds the documents view of `run`'s new attempt when `workflows.project_writes` is on and
    /// the run's task is in an open project, and removes any view an earlier attempt left in every
    /// other case, so a restart never keeps the previous attempt's view or base. Never on a
    /// resume. An error is why a view that should exist could not be read: the run does not start.
    fn start_documents_view(&self, run: &str, cx: &mut App) -> Result<(), String> {
        use bongos_project_repo_model::documents::TaskFolder;
        let Some(binding) = self.lifecycle().binding(run) else {
            return Ok(());
        };
        let none = |binding: &crate::runtime::RunBinding| {
            crate::documents_view::remove_view(&binding.run_dir);
            Ok(())
        };
        if !WorkflowsSettings::get_global(cx).project_writes {
            return none(&binding);
        }
        let loaded = bongos_work::OpenProjectRepos::global(cx)
            .list()
            .into_iter()
            .find(|loaded| {
                binding
                    .task_dir
                    .starts_with(&loaded.repo().location().files)
            });
        let Some(loaded) = loaded else {
            return none(&binding);
        };
        let tree = loaded.definitions();
        let Some(node) = tree.node(&binding.task_id) else {
            return none(&binding);
        };
        let Some(task_folder) = TaskFolder::new(&node.folder) else {
            return none(&binding);
        };
        let trees: Vec<PathBuf> = std::iter::once(binding.worktree.path.clone())
            .chain(binding.setup.trees.iter().map(|tree| tree.path.clone()))
            .collect();
        let source: Arc<dyn crate::project_writes::DocumentsSource> =
            match crate::project_writes::documents_source(cx) {
                Some(source) => source,
                None => Arc::new(crate::documents_source::RepoDocumentsSource::new(
                    loaded.repo().clone(),
                )),
            };
        // The reads are blocking git reads on the app's thread: the view must exist before the
        // run's first node starts, and `materialize` takes a synchronous source.
        if let Err(failure) = crate::documents_view::materialize(
            &binding.run_dir,
            &trees,
            source.as_ref(),
            &task_folder,
            !node.children.is_empty(),
        ) {
            crate::documents_view::remove_view(&binding.run_dir);
            // A hosted job's refusal names no document, task, run directory or worktree.
            return Err(match crate::project_writes::write_filter(cx) {
                Some(filter) => filter.text(&crate::documents_view::hosted_failure_text(&failure)),
                None => failure.to_string(),
            });
        }
        Ok(())
    }

    fn documents_view_refusal(reason: String) -> Refusal {
        Refusal::new(
            RefusalKind::Invalid,
            format!("The run's documents could not be read: {reason}"),
            "Try again; the project repository could not be read.",
        )
    }

    /// Whether `run` has a record on disk: it is loaded, or a task or project of the loaded work
    /// tree has a `runs/<id>` directory for it (a run whose log could not be loaded still has one).
    /// `None` when no work tree is loaded, so it cannot be told.
    pub fn run_recorded(&self, run: &str, cx: &App) -> Option<bool> {
        if self.lifecycle().status(run).is_some() {
            return Some(true);
        }
        let tree = self.writes.tree(cx)?;
        // An id that is not one path component names no run directory.
        if run.is_empty() || run == "." || run == ".." || run.contains(['/', '\\']) {
            return Some(false);
        }
        Some(tree.tasks().into_iter().any(|task| {
            bongos_work_model::layout::runs_dir(&task.dir)
                .join(run)
                .exists()
        }))
    }

    /// Checks the definition `name`, or every definition with no name, over `dirs`, such as the
    /// layers [`Self::dirs_for`] built, under `context`, such as
    /// `WorkflowsSettings::validation_context`, with the hooks of `rules`.
    pub fn validate_in(
        &self,
        dirs: &LayerDirs,
        name: Option<&str>,
        context: &ValidationContext,
        rules: &bongos_project_repo::DefinitionRuleSet,
    ) -> Result<Report, DefinitionError> {
        definitions::validate_definitions_in(dirs, name, context, rules)
    }

    /// Creates a definition in the profile layer from the minimal template, or with `template`
    /// from a shipped definition.
    pub fn new_definition(
        &self,
        name: Option<&str>,
        template: Option<&Template>,
    ) -> Result<NewDefinition, DefinitionError> {
        definitions::new_definition_from(self.dirs.profile.as_deref(), name, template)
    }

    /// The `workflow.toml` of the definition `name`, or of the first by name with no name (until
    /// the run picker exists).
    pub fn definition_path(&self, name: Option<&str>) -> Result<PathBuf, DefinitionError> {
        definitions::definition_path(&self.dirs, name)
    }

    /// What `workflow: edit definition` opens for the definition `name` (the first by name with
    /// none): its `workflow.toml`, or for a definition of a project repository's layer the
    /// repository and the definition's folder inside `definitions/`, to open in a working copy
    /// (master is never edited in place).
    pub fn edit_target(
        &self,
        name: Option<&str>,
        task: Option<&Task>,
        cx: &App,
    ) -> Result<EditTarget, String> {
        let task_dirs = self
            .dirs_for(task, cx)
            .map_err(|refusal| refusal.to_string())?;
        let resolved = definitions::find_definition(&task_dirs.dirs, name)
            .map_err(|error| error.to_string())?;
        let folder = resolved.dir.file_name().map(PathBuf::from);
        match (resolved.layer, task_dirs.repo, folder) {
            (Layer::Project, Some(repo), Some(folder)) if task_dirs.commit.is_some() => {
                Ok(EditTarget::WorkingCopy {
                    repo,
                    folder: PathBuf::from(WORKFLOWS_DIR).join(folder),
                })
            }
            _ => Ok(EditTarget::File(resolved.dir.join(DEFINITION_FILE))),
        }
    }

    /// Calls `f` with every event of the engine, for the life of the app.
    pub fn observe(cx: &mut App, f: impl Fn(&WorkflowEvent, &mut App) + 'static) {
        EngineExtensions::update(cx, |extensions| extensions.observers.push(Rc::new(f)));
    }

    /// Calls `f` with every decision a run records, for the life of the app. A reload hands the
    /// decisions of each loaded run on again ([`crate::NewDecision`]).
    pub fn observe_decisions(cx: &mut App, f: impl Fn(&crate::NewDecision, &mut App) + 'static) {
        EngineExtensions::update(cx, |extensions| {
            extensions.decision_observers.push(Rc::new(f))
        });
    }

    /// The active run of `task_id` as the `workflows` source reports it.
    pub fn active_run(&self, task_id: &str) -> Option<ActiveRun> {
        self.lifecycle().active_run(task_id)
    }

    /// The id of the active run of `task_id`.
    pub fn active_run_id(&self, task_id: &str) -> Option<RunId> {
        self.lifecycle().active_run_id(task_id)
    }

    /// The id and the worktree path of the active run of `task_id`.
    pub fn active_run_worktree(&self, task_id: &str) -> Option<(RunId, PathBuf)> {
        let lifecycle = self.lifecycle();
        let run = lifecycle.active_run_id(task_id)?;
        let path = lifecycle.worktree(&run)?.path.clone();
        Some((run, path))
    }

    /// Starts a run on the task of `request` in the loaded work tree ([`Self::start_in`]).
    pub fn start(&self, request: StartRequest, cx: &mut App) -> Result<RunId, Refusal> {
        let tree = self.writes.tree(cx).ok_or_else(|| {
            Refusal::new(
                RefusalKind::UnknownTask,
                "The task tree is not loaded yet.",
                "Try again in a moment.",
            )
        })?;
        self.start_in(request, &tree, cx)
    }

    /// [`Self::start`] for a landing check's run: `reply` is registered as the run's waiter as
    /// soon as the run exists, before any event of it is handed on, so a run that ends at once
    /// still reaches the check. `reply` is left in place when the start is refused.
    fn start_waited(
        &self,
        request: StartRequest,
        reply: &mut Option<LandingWaiter>,
        cx: &mut App,
    ) -> Result<RunId, Refusal> {
        let tree = self.writes.tree(cx).ok_or_else(|| {
            Refusal::new(
                RefusalKind::UnknownTask,
                "The task tree is not loaded yet.",
                "Try again in a moment.",
            )
        })?;
        self.start_with_waiter(request, &tree, reply, cx)
    }

    /// Starts a run on the task of `request` in `tree`. A run another source reports on the task
    /// (`can_start_run`) refuses it, with the run's workflow, state and node.
    pub fn start_in(
        &self,
        request: StartRequest,
        tree: &WorkTree,
        cx: &mut App,
    ) -> Result<RunId, Refusal> {
        self.start_with_waiter(request, tree, &mut None, cx)
    }

    fn start_with_waiter(
        &self,
        mut request: StartRequest,
        tree: &WorkTree,
        reply: &mut Option<LandingWaiter>,
        cx: &mut App,
    ) -> Result<RunId, Refusal> {
        // The runs on disk are loaded before any new one exists, so the load never meets it.
        self.load_runs_once(cx);
        // A project run's subject is its project's top task. A start naming the project by its
        // repository's id (`project.toml`'s, as lanes and triggers know it) runs on that task,
        // whose id is another in a project the product made.
        if let StartSubject::Project { id } = &mut request.subject {
            *id = self.project_task_id(tree, id, cx);
        }
        // A run with no task holds no task, so no other source's run can refuse it.
        let active_run = request.task_id().and_then(|task_id| {
            if LiveModesRegistry::can_start_run(task_id, cx).allowed {
                None
            } else {
                LiveModesRegistry::live_modes(task_id, cx).run
            }
        });
        let checks = AppChecks::read(&self.mcp.cache, &self.wiring, cx);
        let settings = WorkflowsSettings::get_global(cx).clone();
        // The project layer is read from the verified commit, or the commit the request names,
        // and stays materialized until the run's definition has been copied into its first
        // attempt.
        let subject_task = match &request.subject {
            StartSubject::Task { id, .. } => tree.task_by_id(id),
            StartSubject::Project { id } => tree
                .projects
                .iter()
                .map(|project| &project.task)
                .find(|task| task.id() == Some(id.as_str())),
        };
        let task_dirs = self.dirs_at(subject_task, request.definition_commit.clone(), cx)?;
        if let Some(repo) = &task_dirs.repo {
            self.refuse_held(repo)?;
            let reason = self
                .start_refusals
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&repo.location().id)
                .cloned();
            if let Some(reason) = reason {
                return Err(Refusal::new(
                    RefusalKind::Held,
                    reason,
                    "Change the setting named above, then try again.",
                ));
            }
        }
        // A start that states no choice (a hand start) records the project's, whoever started it.
        if request.unattended.is_none() {
            let project = task_dirs
                .repo
                .as_ref()
                .map(|repo| repo.location().id.clone());
            request.unattended = Some(crate::ProjectUnattended::choice(
                project.as_deref().unwrap_or_default(),
                cx,
            ));
        }
        // A lane run takes the trees of its further repositories from its job's trees in the
        // request, which the lane made from the task's branch in each; the task's own trees there
        // (which a branch-only start never made) are read for a run in fresh worktrees alone.
        let repos = match (&request.subject, subject_task, &request.tree) {
            (_, _, RunTree::Lane { .. }) => Vec::new(),
            (StartSubject::Task { id, .. }, Some(task), _) => {
                crate::repo_trees::task_repo_sources(id, task, task_dirs.repo.as_ref())?
            }
            _ => Vec::new(),
        };
        // A rebalancer started on a project with no snapshot (a trigger, `workflow: run` on a
        // project) runs on the snapshot of the verified commit its definitions were read from.
        let mut snapshot = None;
        if matches!(request.subject, StartSubject::Project { .. })
            && request.tree == RunTree::default()
            && let (Some(repo), Some(commit)) = (&task_dirs.repo, &task_dirs.commit)
            && crate::lifecycle::names_rebalancer(&task_dirs.dirs, &request, &checks)
        {
            match futures::executor::block_on(repo.materialize(commit)) {
                Ok(pin) => {
                    request.tree = RunTree::Snapshot {
                        path: pin.path().to_path_buf(),
                    };
                    snapshot = Some(pin);
                }
                Err(error) => {
                    return Err(Refusal::new(
                        RefusalKind::Io,
                        format!("Could not materialize the project's master: {error:#}."),
                        "Check the project repository, then try again.",
                    ));
                }
            }
        }
        let work_ahead = request.work_ahead.clone();
        let mut result = {
            let mut lifecycle = self.lifecycle();
            lifecycle.set_settings(settings);
            lifecycle.set_needs(bongos_project_repo::installed_rules(cx).node_key_rule("needs"));
            lifecycle.set_checkouts(checkouts_of(cx));
            lifecycle.set_gating(StartPreflights::any(cx));
            // A test run starts only under the rules loaded now (refused while there are none).
            if request.test_mode {
                let test_rules = crate::tool_policy::TestModeRules::rules(cx);
                if lifecycle.runtime().test_mode_rules() != test_rules.as_slice() {
                    lifecycle.runtime_mut().set_test_mode_rules(test_rules);
                }
            }
            let context = StartContext {
                tree,
                active_run,
                checks: &checks,
                definition_commit: task_dirs.commit.clone(),
                // The project repository's own checkout of its definitions, which stays.
                definitions: task_dirs.repo.as_ref().map(|repo| {
                    repo.location()
                        .repository
                        .join(bongos_project_repo_model::layout::DEFINITIONS_DIR)
                }),
                repos,
            };
            lifecycle.start(request, &task_dirs.dirs, &context)
        };
        if let Ok(run) = &result {
            // The hook is registered before the run's first node starts.
            if let Some(hook) = work_ahead {
                self.work_ahead
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(run.clone(), hook);
            }
            // Both registrations come before any event of the run is handed on.
            if let Some(reply) = reply.take() {
                self.landing_waiters
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(run.clone(), reply);
            }
            if let Some(repo) = task_dirs.repo.clone() {
                self.projects
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(run.clone(), repo.clone());
                // A restore may have taken its hold while the run was starting, after the
                // check above: the run counts as work now, so it is cancelled and refused.
                if let Err(refusal) = self.refuse_held(&repo) {
                    let run = run.clone();
                    let waiter = self
                        .landing_waiters
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .remove(&run);
                    *reply = waiter.or(reply.take());
                    self.lifecycle().cancel(&run).ok();
                    Self::graph_edits_stopped(&run, cx);
                    result = Err(refusal);
                }
            }
        }
        drop(task_dirs);
        if let (Ok(run), Some(pin)) = (&result, snapshot) {
            self.pinned
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(run.clone(), pin);
        }
        if let Ok(run) = &result {
            if let Err(reason) = self.start_documents_view(run, cx) {
                let run = run.clone();
                let waiter = self
                    .landing_waiters
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&run);
                *reply = waiter.or(reply.take());
                self.lifecycle().cancel(&run).ok();
                Self::graph_edits_stopped(&run, cx);
                self.publish(cx);
                return Err(Self::documents_view_refusal(reason));
            }
            self.gate_start(run, cx);
            self.link_start(run, cx);
            self.keep_mcp_fresh(cx);
            // The run's first nodes begin now, not at the loop's next pass.
            self.tick_runs(cx);
        }
        self.publish(cx);
        result
    }

    /// Awaits the start preflights of a run the lifecycle holds for them, then lets it start (its
    /// trees are made now) or refuses it ([`Lifecycle::refuse_gate`]).
    fn gate_start(&self, run: &str, cx: &mut App) {
        let subject = self.lifecycle().gate_subject(run);
        let Some((project, record)) = subject else {
            self.lifecycle().release_gate(run);
            return;
        };
        // The checks know a project by its repository's id, the key of its state and its
        // profiles; the work tree's slug names it only when no repository is open for the run.
        let repository = self
            .projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(run)
            .map(|repo| repo.location().id.clone());
        let project = repository.unwrap_or(project);
        let check = StartPreflights::check(&project, &record, cx);
        let engine = self.clone();
        let run = run.to_string();
        cx.spawn(async move |cx| {
            let verdict = check.await;
            cx.update(|cx| {
                // What a refusal becomes is chosen before the lifecycle is locked: the policy
                // may read settings, never the engine.
                let refusal = verdict.err().map(|detail| {
                    let failure = bongos_workflow_model::Failure::new(
                        bongos_workflow_model::FailureReason::ProfileVerifyFailed,
                        None,
                        detail.clone(),
                    );
                    let choice = StartRefusalPolicy::choose(&record, &failure, cx);
                    (detail, failure, choice)
                });
                let answer = {
                    let mut lifecycle = engine.lifecycle();
                    match refusal {
                        None => {
                            lifecycle.release_gate(&run);
                            Ok(StartOutcome::Started)
                        }
                        Some((detail, failure, OnRefusal::Wait))
                            if lifecycle.wait_gate(&run, failure.clone()) =>
                        {
                            Ok(StartOutcome::Waiting(crate::start_refusal::waiting_text(
                                &run, &detail,
                            )))
                        }
                        Some((detail, failure, _)) => {
                            lifecycle.refuse_gate(&run, failure.reason, detail.clone());
                            Err(crate::start_preflight::refusal_text(&detail))
                        }
                    }
                };
                let started = matches!(answer, Ok(StartOutcome::Started));
                engine.answer_start(&run, answer);
                // Its trees are made now: what it starts from can be read.
                if started {
                    engine.record_start_fingerprint(&run, cx);
                }
                engine.tick_runs(cx);
                engine.publish(cx);
            });
        })
        .detach();
    }

    /// Tells whoever waits on the start of `run` how its start preflight ended.
    fn answer_start(&self, run: &str, answer: Result<StartOutcome, String>) {
        let waiters = self
            .gate_waiters
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(run)
            .unwrap_or_default();
        for waiter in waiters {
            waiter.send(answer.clone()).ok();
        }
    }

    /// Resolves once the start of `run` is settled: `Ok(Started)` when it is not held for a start
    /// preflight, or the preflight passed; `Ok(Waiting(text))` when the preflight refused it and
    /// it waits on the environment ([`crate::OnRefusal::Wait`]); and `Err(message)` when the
    /// preflight refused it and it ended.
    pub fn started(
        &self,
        run: &str,
    ) -> futures::future::BoxFuture<'static, Result<StartOutcome, String>> {
        let (sender, receiver) = futures::channel::oneshot::channel();
        {
            // The check is made under the waiters' lock, so an answer cannot slip between them.
            let mut waiters = self
                .gate_waiters
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let lifecycle = self.lifecycle();
            if let Some(problems) = lifecycle.start_wait(run) {
                let text = crate::start_refusal::waiting_text(run, &problems);
                sender.send(Ok(StartOutcome::Waiting(text))).ok();
            } else if lifecycle.is_gated(run) {
                waiters.entry(run.to_string()).or_default().push(sender);
            } else {
                sender.send(Ok(StartOutcome::Started)).ok();
            }
        }
        Box::pin(async move { receiver.await.unwrap_or(Ok(StartOutcome::Started)) })
    }

    /// Marks the run's todo started and records `run started: <workflow>` on its task.
    /// Once the start is on the task, what the attempt starts from is recorded
    /// ([`Self::record_start_fingerprint`]), so a run that did nothing ends where it began.
    fn link_start(&self, run: &str, cx: &mut App) {
        let Some((task_id, todo, workflow)) = self.run_task(run) else {
            self.record_start_fingerprint(run, cx);
            return;
        };
        let name = workflow.clone();
        let ctx = WorkContext::new(task_link::by(&workflow), now());
        let write = self.writes.write(
            ctx,
            Box::new(move |tree, ctx| {
                task_link::start_change(tree, ctx, &task_id, todo.index, &name)
            }),
            cx,
        );
        let engine = self.clone();
        let run = run.to_string();
        cx.spawn(async move |cx| {
            if let Err(error) = write.await {
                log::warn!("workflows: could not record the run on its task: {error}");
            }
            cx.update(|cx| engine.record_start_fingerprint(&run, cx));
        })
        .detach();
    }

    /// The task id, todo and workflow of `run`.
    fn run_task(&self, run: &str) -> Option<(String, TodoRef, String)> {
        let lifecycle = self.lifecycle();
        let record = lifecycle.record(run)?;
        Some((
            record.task_id.clone(),
            record.todo.clone()?,
            record.workflow.clone(),
        ))
    }

    /// Writes `command` on the run's task by `workflow:<name>`, logging a refusal.
    fn write_detached(&self, workflow: &str, command: WriteCommand, cx: &mut App) {
        let ctx = WorkContext::new(task_link::by(workflow), now());
        let write = self.writes.write(ctx, command, cx);
        cx.spawn(async move |_| {
            if let Err(error) = write.await {
                log::warn!("workflows: could not record the run on its task: {error}");
            }
        })
        .detach();
    }

    /// Records an outcome feature 21 reports for `run` from `key`: the same records as an
    /// outcome field, delivered now. Resolves to what it left on the task. The report marks the
    /// key as having reported, which a node declaring `outcome_channel` needs for its try to
    /// succeed; a `None` outcome (kind `none`) records that mark and delivers nothing.
    pub fn report_outcome(
        &self,
        run: &RunId,
        key: &NodeKey,
        outcome: Option<RunOutcome>,
        cx: &mut App,
    ) -> gpui::Task<Result<Option<Delivered>, String>> {
        let marked = self
            .lifecycle()
            .runtime_mut()
            .mark_reported(run, key)
            .map_err(|error| error.to_string());
        let Some(outcome) = outcome else {
            return gpui::Task::ready(marked.map(|()| None));
        };
        let reported = Reported {
            key: key.clone(),
            outcome,
        };
        let Some(context) = self.settle_context(run, cx) else {
            return gpui::Task::ready(Err(format!("No run {run} is loaded.")));
        };
        let engine = self.clone();
        cx.spawn(async move |cx| engine.deliver(&context, &reported, cx).await.map(Some))
    }

    pub fn pause(&self, run: &RunId, cx: &mut App) -> Result<(), Refusal> {
        self.act(cx, |lifecycle, _| lifecycle.pause(run))
    }

    pub fn halt(&self, run: &RunId, cx: &mut App) -> Result<(), Refusal> {
        self.act(cx, |lifecycle, _| lifecycle.halt(run))
    }

    /// Gives `run` its work-ahead hook when it has none: the hooks live in memory only, so a run
    /// resumed after a restart gets its hook back this way before its next node starts. A run
    /// this engine does not know is left alone.
    pub fn restore_work_ahead_hook(&self, run: &RunId, hook: crate::runner_claude::WorkAheadHook) {
        if self.lifecycle().status(run).is_none() {
            return;
        }
        self.work_ahead
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(run.clone())
            .or_insert(hook);
    }

    /// Stops the try of `key` of `run` and finishes it as failed with `reason`, so the node's own
    /// `retries` follow: a stalled try is stopped this way. `stop` says whether the try uses one
    /// of those retries and whether the retry follows at all (with `hold_retry` the run ends
    /// `Failed`, for a retry step); both are recorded on the try's finish, so replay agrees.
    /// Refused when the run is not running or `key` has no try in flight.
    pub fn stop_try(
        &self,
        run: &RunId,
        key: &NodeKey,
        reason: FailureReason,
        stop: StopOptions,
        cx: &mut App,
    ) -> Result<(), Refusal> {
        self.act(cx, |lifecycle, _| {
            lifecycle.stop_try(run, key, reason, stop)
        })
    }

    /// Resumes `run` for someone who is not a person at a window: a run its judge halted is
    /// refused ([`crate::lifecycle::JUDGE_HALT_NEEDS_PERSON`]).
    pub fn resume(&self, run: &RunId, cx: &mut App) -> Result<(), Refusal> {
        self.resume_by(run, None, cx)
    }

    /// Resumes `run` as `author`. Past a judge's halt only an author of kind
    /// [`AuthorKind::Person`] (a person at this process's keyboard) goes on: the pass is
    /// recorded as theirs (`Verified { Pre, PassedByPerson }`); any other author is refused.
    pub fn resume_as(&self, run: &RunId, author: &Author, cx: &mut App) -> Result<(), Refusal> {
        let person = (author.kind() == AuthorKind::Person).then_some(author.name.as_str());
        self.resume_by(run, person, cx)
    }

    /// Passes the judge's halt of `run` for the person a peer names (a client window's
    /// `workflow: resume`): believed only when `peer` may attest a person, else refused like any
    /// resume that is not a person's. Refused for a run its judge did not halt.
    pub fn pass_judge_for_peer(
        &self,
        run: &RunId,
        person: Option<&str>,
        peer: &PeerIdentity,
        cx: &mut App,
    ) -> Result<(), Refusal> {
        self.load_runs_once(cx);
        let judge_halted = self
            .lifecycle()
            .state(run)
            .is_some_and(|state| state.judge_halt().is_some());
        if !judge_halted {
            return Err(Refusal::new(
                RefusalKind::WrongState,
                crate::lifecycle::NOT_JUDGE_HALTED,
                "",
            ));
        }
        let person = person
            .map(str::trim)
            .filter(|name| peer.may_attest_person() && !name.is_empty());
        self.resume_by(run, person, cx)
    }

    fn resume_by(&self, run: &RunId, person: Option<&str>, cx: &mut App) -> Result<(), Refusal> {
        self.refuse_held_run(run)?;
        self.refuse_deferred(run, cx)?;
        // A resume may let a start that waited on the environment go on.
        self.act_on_start(run, cx, |engine, cx| {
            engine.act(cx, |lifecycle, _| lifecycle.resume_as(run, person))
        })
    }

    /// Cancels `run`; its task records `run cancelled` and the todo stays open.
    /// The graph edit changes still open for it (a landing waiting for approval) are abandoned.
    ///
    /// A run waiting at its end while its graph edits land is not cancelled at once: the sink is
    /// told to abandon the change, and the landing's end decides. An abandoned or refused change
    /// ends the run Cancelled; a change that already held the landing lock (46 refuses to abandon
    /// it) and lands ends it Succeeded with the note "cancel arrived after the graph edits
    /// landed", since a landed change cannot be unlanded.
    pub fn cancel(&self, run: &RunId, cx: &mut App) -> Result<(), Refusal> {
        if self.cancel_at_end(run, cx) {
            return Ok(());
        }
        self.act(cx, |lifecycle, _| lifecycle.cancel(run))?;
        Self::graph_edits_stopped(run, cx);
        Ok(())
    }

    /// Cancels `run` as [`Self::cancel`] does, after noting `reason` in memory for
    /// [`Self::cancel_reason`]. The note is dropped when the cancel is refused.
    pub fn cancel_ending(
        &self,
        run: &RunId,
        reason: FailureReason,
        cx: &mut App,
    ) -> Result<(), Refusal> {
        self.cancel_reasons
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(run.clone(), reason);
        let outcome = self.cancel(run, cx);
        if outcome.is_err() {
            self.cancel_reasons
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(run);
        }
        outcome
    }

    /// The reason [`Self::cancel_ending`] noted for `run`, if any.
    pub fn cancel_reason(&self, run: &str) -> Option<FailureReason> {
        self.cancel_reasons
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(run)
            .copied()
    }

    /// For a run whose run-end landing is in flight here: marks its attempt cancelling and tells
    /// the sink to abandon the change, leaving the end to the landing ([`Self::cancel`]). False
    /// for any other run.
    fn cancel_at_end(&self, run: &str, cx: &mut App) -> bool {
        let Some(attempt) = self.attempt_of(run) else {
            return false;
        };
        let landing = self.still_ending(run, attempt)
            && self
                .landing_ends
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(&(run.to_string(), attempt))
            && GraphEditSinks::is_set(cx);
        if !landing {
            return false;
        }
        self.cancelling
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert((run.to_string(), attempt));
        Self::graph_edits_stopped(run, cx);
        self.publish(cx);
        true
    }

    /// Whether attempt `attempt` of `run` was cancelled while its run-end landing is in flight.
    fn is_cancelling(&self, run: &str, attempt: u32) -> bool {
        self.cancelling
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&(run.to_string(), attempt))
    }

    /// Tells the graph edit sink that the attempt of `run` it served stopped (cancelled or
    /// restarted): the changes it holds open for the run are abandoned.
    fn graph_edits_stopped(run: &str, cx: &mut App) {
        if let Some(sink) = GraphEditSinks::get(cx) {
            sink.run_stopped(run, cx);
        }
    }

    pub fn retry(
        &self,
        run: &RunId,
        node: Option<NodeKey>,
        fresh_definition: bool,
        cx: &mut App,
    ) -> Result<(), Refusal> {
        self.refuse_held_run(run)?;
        // A retry that reads the definition again, and a restart, read the project's verified
        // commit now; any other retry reads nothing and keeps its attempt's commit.
        let task_dirs = if fresh_definition {
            self.run_dirs(run, cx)?
        } else {
            None
        };
        let (dirs, commit) = match &task_dirs {
            Some(task_dirs) => (&task_dirs.dirs, task_dirs.commit.clone()),
            None => (&self.dirs, None),
        };
        self.act(cx, |lifecycle, _| {
            lifecycle.retry(run, node, fresh_definition, dirs, commit)
        })
    }

    /// Reruns the failed `key` of `run` with its definition read fresh at `commit` (the project
    /// layer of the run's task read from that commit, which the attempt records as its
    /// `definition_commit`), keeping every other result. Refused for a run that is not Failed,
    /// and, with the reason and the restart offer, when the new graph drops a completed node.
    pub fn retry_fresh_at(
        &self,
        run: &RunId,
        key: &NodeKey,
        commit: &str,
        cx: &mut App,
    ) -> Result<(), Refusal> {
        self.refuse_held_run(run)?;
        let task_dirs = match self.run_task(run) {
            Some((task_id, _, _)) => {
                let tree = self.writes.tree(cx);
                let task = tree.as_ref().and_then(|tree| tree.task_by_id(&task_id));
                Some(self.dirs_at(task, Some(CommitId(commit.to_string())), cx)?)
            }
            None => None,
        };
        // Without a task the definition comes from `self.dirs`, not read at `commit`, so no
        // commit is recorded for it.
        let (dirs, commit) = match &task_dirs {
            Some(task_dirs) => (
                &task_dirs.dirs,
                Some(
                    task_dirs
                        .commit
                        .clone()
                        .unwrap_or_else(|| commit.to_string()),
                ),
            ),
            None => (&self.dirs, None),
        };
        self.act(cx, |lifecycle, _| {
            lifecycle.retry_fresh_at(run, key.clone(), dirs, commit)
        })
    }

    pub fn restart(&self, run: &RunId, cx: &mut App) -> Result<RunId, Refusal> {
        self.refuse_held_run(run)?;
        let task_dirs = self.run_dirs(run, cx)?;
        let (dirs, commit) = match &task_dirs {
            Some(task_dirs) => (&task_dirs.dirs, task_dirs.commit.clone()),
            None => (&self.dirs, None),
        };
        // Not `act`: its tick would start the new attempt's first nodes before its documents view
        // exists, and they would read the previous attempt's view.
        self.load_runs_once(cx);
        let settings = WorkflowsSettings::get_global(cx).clone();
        let restarted = {
            let mut lifecycle = self.lifecycle();
            lifecycle.set_settings(settings);
            lifecycle.set_needs(bongos_project_repo::installed_rules(cx).node_key_rule("needs"));
            lifecycle.set_checkouts(checkouts_of(cx));
            lifecycle.restart(run, dirs, commit)
        };
        let restarted = match restarted {
            Ok(restarted) => restarted,
            Err(refusal) => {
                self.tick_runs(cx);
                self.publish(cx);
                return Err(refusal);
            }
        };
        if let Err(reason) = self.start_documents_view(&restarted, cx) {
            self.lifecycle().cancel(&restarted).ok();
            Self::graph_edits_stopped(&restarted, cx);
            self.tick_runs(cx);
            self.publish(cx);
            return Err(Self::documents_view_refusal(reason));
        }
        self.tick_runs(cx);
        self.publish(cx);
        self.record_start_fingerprint(&restarted, cx);
        // The earlier attempt's changes (a run-end landing waiting for approval) are its own.
        Self::graph_edits_stopped(run, cx);
        Ok(restarted)
    }

    /// Refuses work in a project a restore holds new work back in.
    fn refuse_held(&self, repo: &ProjectRepo) -> Result<(), Refusal> {
        if self.holds.is_held(&repo.location().id) {
            return Err(Refusal::new(
                RefusalKind::Held,
                "This project is being restored, so no workflow work starts in it.",
                "Try again when the restore is over.",
            ));
        }
        Ok(())
    }

    /// [`Self::refuse_held`] for the project of `run`, when it has one.
    fn refuse_held_run(&self, run: &str) -> Result<(), Refusal> {
        let repo = self
            .projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(run)
            .cloned();
        match repo {
            Some(repo) => self.refuse_held(&repo),
            None => Ok(()),
        }
    }

    /// The layers `run`'s task reads now, `None` when the run is not loaded (the lifecycle then
    /// refuses the command by name).
    fn run_dirs(&self, run: &str, cx: &App) -> Result<Option<TaskDirs>, Refusal> {
        let Some((task_id, _, _)) = self.run_task(run) else {
            return Ok(None);
        };
        self.dirs_for_id(&task_id, cx).map(Some)
    }

    pub fn approve(
        &self,
        run: &RunId,
        key: &NodeKey,
        edit: Option<(String, Value)>,
        cx: &mut App,
    ) -> Result<(), Refusal> {
        self.refuse_deferred(run, cx)?;
        self.act(cx, |lifecycle, _| lifecycle.approve(run, key, edit))
    }

    /// Refuses a path that would let `run` go on while it is halted for an approval given in a
    /// verified window elsewhere ([`crate::DeferredApprovalHook`]).
    pub fn refuse_deferred(&self, run: &str, cx: &App) -> Result<(), Refusal> {
        let run_dir = self.lifecycle().run_dir(run).map(Path::to_path_buf);
        crate::DeferredApprovalHook::refuse(run, run_dir.as_deref(), cx)
    }

    pub fn revise(
        &self,
        run: &RunId,
        key: &NodeKey,
        comment: String,
        cx: &mut App,
    ) -> Result<(), Refusal> {
        self.refuse_deferred(run, cx)?;
        self.act(cx, |lifecycle, _| lifecycle.revise(run, key, comment))
    }

    /// Cancels the start gate of a built-in's `key`: the key fails with `GateCancelled`.
    pub fn cancel_gate(&self, run: &RunId, key: &NodeKey, cx: &mut App) -> Result<(), Refusal> {
        self.act(cx, |lifecycle, _| lifecycle.cancel_gate(run, key))
    }

    /// Refuses closing a built-in's start gate at `key` for a peer that cannot attest a person.
    pub fn refuse_unattested(
        &self,
        run: &RunId,
        key: &NodeKey,
        attested: bool,
    ) -> Result<(), Refusal> {
        self.lifecycle().refuse_unattested(run, key, attested)
    }

    /// Answers `run`'s pending ask to run without the OS sandbox ([`Lifecycle::answer_unsandboxed`]):
    /// `allowed` lets every program and wait of the run go without it for the rest of the run in
    /// this process; otherwise its held keys fail `refused: no OS sandbox`. `by` is who answered.
    pub fn answer_unsandboxed(
        &self,
        run: &RunId,
        allowed: bool,
        by: &str,
        cx: &mut App,
    ) -> Result<(), Refusal> {
        self.act(cx, |lifecycle, _| {
            lifecycle.answer_unsandboxed(run, allowed, by)
        })
    }

    /// The keys of `run` holding a question, in key order.
    pub fn held_questions(&self, run: &str) -> Vec<NodeKey> {
        self.lifecycle()
            .state(run)
            .map(|state| state.questions.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// The blocked steps of `run`, in key order.
    pub fn blocked_steps(&self, run: &str) -> Vec<NodeKey> {
        self.lifecycle()
            .state(run)
            .map(|state| state.blocked.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// The worktrees a halted run is edited in.
    pub fn halt_worktrees(&self, run: &RunId) -> Option<HaltWorktrees> {
        self.lifecycle().halt_worktrees(run)
    }

    /// The command that resumes the last agent session of `run`.
    pub fn resume_command(&self, run: &RunId) -> Result<String, Refusal> {
        self.lifecycle().resume_command(run, None)
    }

    /// The open gates of `run`.
    pub fn open_gates(&self, run: &RunId) -> Vec<NodeKey> {
        self.lifecycle().open_gates(run)
    }

    /// The open start gates of built-ins in `run`, which `workflow: cancel gate` cancels.
    pub fn start_gates(&self, run: &RunId) -> Vec<NodeKey> {
        self.lifecycle().start_gates(run)
    }

    /// The fields of the held result of the gate at `key`, which `workflow: approve` may edit.
    pub fn gate_fields(&self, run: &RunId, key: &NodeKey) -> Vec<GateField> {
        self.lifecycle().gate_fields(run, key)
    }

    /// The text of `workflow: dump engine`.
    pub fn dump_text(&self) -> String {
        self.lifecycle().dump_text()
    }

    /// `workflow: clear finished`, the part that needs no question: the runs that ended succeeded
    /// or were cancelled leave the Runs panel ([`Lifecycle::clear_finished`]). The runs on disk
    /// are loaded first when they are not yet; the panel and the live-modes registry are told.
    pub fn clear_finished(&self, cx: &mut App) -> ClearOutcome {
        self.load_runs_once(cx);
        let outcome = self.lifecycle().clear_finished();
        if !outcome.cleared.is_empty() {
            {
                let mut projects = self.projects.lock().unwrap_or_else(PoisonError::into_inner);
                for run in &outcome.cleared {
                    projects.remove(run);
                }
            }
            {
                let mut work_ahead = self
                    .work_ahead
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                for run in &outcome.cleared {
                    work_ahead.remove(run);
                }
            }
            {
                let mut unplaced = self.unplaced.lock().unwrap_or_else(PoisonError::into_inner);
                for run in &outcome.cleared {
                    unplaced.remove(run);
                }
            }
            {
                // A failed run keeps its snapshot for a retry; clearing it ends that.
                let mut pinned = self.pinned.lock().unwrap_or_else(PoisonError::into_inner);
                for run in &outcome.cleared {
                    pinned.remove(run);
                }
            }
            LiveModesRegistry::changed(cx);
            NeedsYouRegistry::changed(cx);
            // The Runs panel and the status chip redraw on this.
            crate::status_item::changed(cx);
        }
        outcome
    }

    /// The cleared runs on disk whose run worktree is still there: what `clear finished` offers
    /// to remove, those it just cleared and those an earlier clear left. Empty while the app has
    /// no work tree. Each recorded run directory is checked before anything is removed
    /// ([`crate::worktrees::plan_clear`]).
    pub fn cleared_runs(&self, cx: &App) -> Vec<ClearedRun> {
        let Some(tree) = self.writes.tree(cx) else {
            return Vec::new();
        };
        find_cleared(&tree)
            .into_iter()
            .filter(|run| run.worktree.path.exists())
            .collect()
    }

    /// The active runs, in start order.
    pub fn active_runs(&self) -> Vec<RunId> {
        self.lifecycle().active_runs()
    }

    /// The runs that move on by itself, not those waiting for a person, in start order.
    pub fn progressing_runs(&self) -> Vec<RunId> {
        self.lifecycle().progressing_runs()
    }

    /// Loads the runs on disk now when they are still to be loaded, before a handover reads
    /// them. False when they cannot be loaded yet (no work tree), so a handover would miss runs
    /// this engine loads later.
    pub fn runs_loaded(&self, cx: &mut App) -> bool {
        self.load_runs_once(cx);
        !self.ticker.load_pending.load(Ordering::SeqCst)
    }

    /// The runs not over whose records are under `files` (a project's files), in start order:
    /// the runs a handover of that project moves.
    pub fn live_runs_under(&self, files: &Path) -> Vec<RunId> {
        let lifecycle = self.lifecycle();
        lifecycle
            .runs_under(files)
            .into_iter()
            .filter(|run| lifecycle.state(run).is_some_and(|state| !state.is_over()))
            .collect()
    }

    /// Run `run` as it is live in this engine: its record, its current attempt and its replayed
    /// state. `None` for a run this engine does not hold.
    pub fn live_run(&self, run: &str) -> Option<LiveRun> {
        self.live_run_index().live_run(run)
    }

    /// The handle [`Self::live_run`] reads, which any thread may hold.
    pub fn live_run_index(&self) -> LiveRunIndex {
        LiveRunIndex {
            runs: self.runs.clone(),
            projects: self.projects.clone(),
        }
    }

    /// How many of `runs` have a node process in flight.
    pub fn runs_in_flight(&self, runs: &[RunId]) -> usize {
        let lifecycle = self.lifecycle();
        runs.iter()
            .filter(|run| !lifecycle.runtime().in_flight(run).is_empty())
            .count()
    }

    /// Starts no new node in any run until [`Self::undrain`]; resolves once no node process runs
    /// ([`crate::runtime::Runtime::drain`]).
    pub fn drain(&self) -> futures::channel::oneshot::Receiver<()> {
        self.lifecycle().runtime_mut().drain()
    }

    /// Lets nodes start again after [`Self::drain`].
    pub fn undrain(&self) {
        self.lifecycle().runtime_mut().undrain();
    }

    /// Records that a drain stopped the check of checks key `key` of `run`
    /// ([`crate::runtime::Runtime::checks_drained`]): the key counts as parked, and the run starts
    /// it again from its checkpoint, with no person, wherever it is loaded next.
    pub fn checks_drained(&self, run: &str, key: &NodeKey, cx: &mut App) -> Result<(), String> {
        let recorded = self
            .lifecycle()
            .runtime_mut()
            .checks_drained(run, key)
            .map_err(|error| error.to_string());
        self.publish(cx);
        recorded
    }

    /// "Interrupt them now" at a handover: the processes of `runs` stop and the runs with a node
    /// in flight are recorded interrupted, as at quit.
    pub fn interrupt_runs(&self, runs: &[RunId], cx: &mut App) {
        if self.lifecycle().interrupt_runs(runs) {
            self.publish(cx);
        }
    }

    /// Hands `runs` over to the process `to_pid`: `HandedOver` to each, then they leave this
    /// engine, which appends nothing to them again.
    ///
    /// A run waiting at its end while its graph edits land is handed over like a run at a gate,
    /// never interrupted: its `Ending` stays, the sink drops its landing here without touching the
    /// change, and the process that loads it re-enters `before_end` and lands the change once.
    pub fn hand_over_runs(&self, to_pid: u32, runs: &[RunId], cx: &mut App) {
        self.lifecycle().hand_over_runs(to_pid, runs);
        if let Some(sink) = GraphEditSinks::get(cx) {
            for run in runs {
                sink.run_handed_over(run, cx);
            }
        }
        self.publish(cx);
    }

    /// While `on`, no run starts or restarts under `files` (a project's files): its writer moves
    /// to another process ([`Lifecycle::refuse_starts_under`]).
    pub fn refuse_starts_under(&self, files: &Path, on: bool) {
        self.lifecycle().refuse_starts_under(files, on);
    }

    /// Loads again `runs`, those on disk this engine does not hold: after a handover the other
    /// process never took, the runs it handed over come back and continue. Runs another handover
    /// moved away stay away. The runs loaded.
    pub fn reload_runs(&self, runs: &[RunId], cx: &mut App) -> Vec<RunId> {
        let Some(tree) = self.writes.tree(cx) else {
            log::error!("workflows: no work tree to load the runs again from");
            return Vec::new();
        };
        let loaded = match self.lifecycle().load_new_runs(&tree, runs) {
            Ok(report) => {
                for (path, reason) in &report.skipped {
                    log::warn!("workflows: did not load {}: {reason}", path.display());
                }
                report.loaded
            }
            Err(error) => {
                log::error!("workflows: could not load the runs again: {error}");
                Vec::new()
            }
        };
        self.publish(cx);
        loaded
    }

    /// Runs `command` on the lifecycle, then ticks once so what it set going begins at once, then
    /// publishes. The runs on disk are loaded first when they are not yet.
    pub(crate) fn act<T>(
        &self,
        cx: &mut App,
        command: impl FnOnce(&mut Lifecycle<EngineRunner>, &LayerDirs) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        self.load_runs_once(cx);
        let settings = WorkflowsSettings::get_global(cx).clone();
        let result = {
            let mut lifecycle = self.lifecycle();
            lifecycle.set_settings(settings);
            lifecycle.set_needs(bongos_project_repo::installed_rules(cx).node_key_rule("needs"));
            lifecycle.set_checkouts(checkouts_of(cx));
            command(&mut lifecycle, &self.dirs)
        };
        self.tick_runs(cx);
        self.publish(cx);
        result
    }

    /// Hands the lifecycle's events on: the live-modes registry recomputes, then the observers.
    /// A run that failed or was cancelled records it on its task; a run held at a succeeded end
    /// is settled ([`WorkflowEngine::settle_run`]).
    pub fn publish(&self, cx: &mut App) {
        self.drive_env_waits(cx);
        self.submit_graph_edits(cx);
        let (events, settling, decisions) = {
            let mut lifecycle = self.lifecycle();
            (
                lifecycle.take_events(),
                lifecycle.take_settling(),
                lifecycle.take_new_decisions(),
            )
        };
        for run in settling {
            self.settle_run(run, cx);
        }
        if !decisions.is_empty() {
            let observers: Vec<_> = EngineExtensions::try_read(cx)
                .map(|extensions| extensions.decision_observers.snapshot().to_vec())
                .unwrap_or_default();
            for decision in &decisions {
                for observer in &observers {
                    observer(decision, cx);
                }
            }
        }
        if events.is_empty() {
            return;
        }
        for event in &events {
            let WorkflowEvent::Changed {
                run,
                task_id,
                state,
            } = event;
            self.export_run(run, *state, cx);
            self.end_landing_wait(run, *state);
            self.watch_pull_requests_at_end(run, *state, cx);
            if matches!(state, RunStatus::Succeeded | RunStatus::Cancelled) {
                self.pinned
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(run);
            }
            let failure = match state {
                RunStatus::Failed => self
                    .lifecycle()
                    .state(run)
                    .and_then(|state| state.ended)
                    .map(|(_, failure)| failure),
                RunStatus::Cancelled => None,
                _ => continue,
            };
            let Some((_, _, workflow)) = self.run_task(run) else {
                continue;
            };
            let task_id = task_id.clone();
            let command: WriteCommand = match failure {
                Some(failure) => Box::new(move |tree, ctx| {
                    task_link::failed_change(tree, ctx, &task_id, failure.as_ref())
                }),
                None => Box::new(move |tree, ctx| task_link::cancelled_change(tree, ctx, &task_id)),
            };
            self.write_detached(&workflow, command, cx);
        }
        LiveModesRegistry::changed(cx);
        NeedsYouRegistry::changed(cx);
        let observers: Vec<_> = EngineExtensions::try_read(cx)
            .map(|extensions| extensions.observers.snapshot().to_vec())
            .unwrap_or_default();
        for event in &events {
            for observer in &observers {
                observer(event, cx);
            }
        }
    }
}

impl WorkflowEngine {
    /// Records the state of `run` in the project's state (the `runs.toml` of its snapshots), and
    /// takes a snapshot when the run ended (a job end).
    fn export_run(&self, run: &str, state: RunStatus, cx: &mut App) {
        let Some(repo) = self
            .projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(run)
            .cloned()
        else {
            return;
        };
        let Some((task_id, _, workflow)) = self.run_task(run) else {
            return;
        };
        let row = project_sources::run_row(&task_id, &workflow, state);
        if let Err(error) = project_sources::export_run(&repo, run, row) {
            log::warn!("workflows: {error:#}");
        }
        if matches!(
            state,
            RunStatus::Succeeded | RunStatus::Failed | RunStatus::Cancelled
        ) {
            cx.background_spawn(async move {
                if let Err(error) = repo
                    .snapshot_now(SnapshotReason::JobEnd, chrono::Utc::now())
                    .await
                {
                    log::warn!("workflows: snapshot at the end of run: {error:#}");
                }
            })
            .detach();
        }
    }

    /// When a `ship PR` or `babysit PR` run ends, reads the pull requests of the tasks' results
    /// once ([`bongos_work::pr_watch`]): a pull request the run merged, or one merged meanwhile,
    /// is then recorded as merged. A no-op while `github_lanes.enabled` is off.
    fn watch_pull_requests_at_end(&self, run: &str, state: RunStatus, cx: &mut App) {
        if !matches!(
            state,
            RunStatus::Succeeded | RunStatus::Cancelled | RunStatus::Failed
        ) {
            return;
        }
        let Some(workflow) = self
            .lifecycle()
            .record(run)
            .map(|record| record.workflow.clone())
        else {
            return;
        };
        if workflow != crate::shipped::SHIP_PR && workflow != crate::shipped::BABYSIT_PR {
            return;
        }
        let authority = match self
            .projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(run)
        {
            Some(repo) if bongos_work::branch_sync::shares_remotely(Some(repo)) => {
                bongos_work::pr_watch::Authority::Remote
            }
            _ => bongos_work::pr_watch::Authority::Local,
        };
        if let Some(watching) =
            bongos_work::pr_watch::run(bongos_work::pr_watch::Trigger::RunEnded, authority, cx)
        {
            watching.detach();
        }
    }

    /// Tells the landing check waiting on `run` how it ended.
    fn end_landing_wait(&self, run: &str, state: RunStatus) {
        if !matches!(
            state,
            RunStatus::Succeeded | RunStatus::Cancelled | RunStatus::Failed
        ) {
            return;
        }
        let waiter = self
            .landing_waiters
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(run);
        let Some(waiter) = waiter else {
            return;
        };
        let mut failure_end = false;
        let end = match state {
            RunStatus::Succeeded => LandingRunEnd::Succeeded,
            RunStatus::Cancelled => LandingRunEnd::Cancelled,
            _ => {
                let state = self.lifecycle().state(run);
                let failure = state
                    .as_ref()
                    .and_then(|state| state.ended.clone())
                    .and_then(|(_, failure)| failure);
                failure_end = failure
                    .as_ref()
                    .is_some_and(|failure| failure.reason == FailureReason::FailureEndReached);
                let mut detail = failure
                    .as_ref()
                    .map(|failure| failure.detail.clone())
                    .unwrap_or_default();
                let text = waiter
                    .failure_text
                    .as_deref()
                    .and_then(|field| failure_text(state.as_ref()?, failure.as_ref()?, field));
                if let Some(text) = text {
                    detail = format!("{detail}: {text}");
                }
                LandingRunEnd::Failed(detail)
            }
        };
        let result = waiter
            .result_of
            .as_deref()
            .and_then(|node| self.last_result_of(run, node));
        waiter.send_report(LandingRunReport {
            run: Some(run.to_string()),
            end,
            result,
            failure_end,
        });
    }

    /// The last result of the node `node` of `run` names: the node of that name, else the
    /// program node whose `use` is `node`.
    fn last_result_of(&self, run: &str, node: &str) -> Option<serde_json::Value> {
        let lifecycle = self.lifecycle();
        let name = lifecycle
            .shown_definition(run)
            .and_then(|definition| {
                definition
                    .nodes
                    .iter()
                    .find(|candidate| candidate.name == node)
                    .or_else(|| {
                        definition.nodes.iter().find(|candidate| {
                            candidate
                                .use_node
                                .as_ref()
                                .is_some_and(|used| used.value == node)
                        })
                    })
                    .map(|found| found.name.clone())
            })
            .unwrap_or_else(|| node.to_string());
        let state = lifecycle.shown_state(run)?;
        state
            .finished
            .iter()
            .rev()
            .find(|finished| finished.key.node == name && finished.result.is_some())
            .and_then(|finished| finished.result.clone())
    }

    /// Makes the engine start the runs of `workflow` landing checks ([`crate::landing`]): each
    /// request is started on the main thread with `StartedBy::Landing`, and the check hears how
    /// the run ends.
    pub(crate) fn install_landing_runs(&self, cx: &mut App) {
        let (requests, mut incoming) = futures::channel::mpsc::unbounded::<LandingRequest>();
        let engine = self.clone();
        cx.spawn(async move |cx| {
            while let Some(request) = incoming.next().await {
                cx.update(|cx| engine.start_landing_run(request, cx));
            }
        })
        .detach();
        let runs: Arc<dyn LandingRuns> = Arc::new(EngineLandingRuns { requests });
        self.wiring.set_landing_runs(Some(runs));
        self.wiring.set_resolver_dirs(Some(self.dirs.clone()));
        // The `workflow` checks of the installed rules start their runs through this wiring.
        bongos_project_repo::set_workflow_kind(
            Some(crate::landing::workflow_parser(&self.wiring)),
            cx,
        );
        bongos_project_repo::set_workflow_layers(self.dirs.clone(), cx);
    }

    pub(crate) fn start_landing_run(&self, request: LandingRequest, cx: &mut App) {
        let (start, failure_text, result_of) = match request.target {
            LandingTarget::Task(task_id) => (
                StartRequest {
                    workflow: Some(request.workflow),
                    started_by: StartedBy::Landing,
                    ..StartRequest::new(task_id)
                },
                None,
                None,
            ),
            LandingTarget::Change(change) => {
                let project = self.landing_project(&change.project, cx);
                (
                    StartRequest {
                        workflow: Some(request.workflow),
                        started_by: StartedBy::Landing,
                        overrides: change.inputs,
                        tree: RunTree::Snapshot {
                            path: change.snapshot,
                        },
                        ..StartRequest::project(project)
                    },
                    change.failure_text,
                    change.result_of,
                )
            }
        };
        let mut reply = Some(LandingWaiter {
            reply: request.reply,
            failure_text,
            result_of,
        });
        if let Err(refusal) = self.start_waited(start, &mut reply, cx) {
            if let Some(reply) = reply {
                reply.send(LandingRunEnd::NotStarted(refusal.to_string()));
            }
        }
    }

    /// The id a project run on `project` is started with: the id of the loaded project's top
    /// task, found by that id or by its repository's id (a `project.toml` id), else `project`.
    pub fn landing_project(&self, project: &str, cx: &App) -> String {
        match self.writes.tree(cx) {
            Some(tree) => self.project_task_id(&tree, project, cx),
            None => project.to_string(),
        }
    }

    /// [`Self::landing_project`] in `tree`.
    fn project_task_id(&self, tree: &WorkTree, project: &str, cx: &App) -> String {
        tree.projects
            .iter()
            .map(|loaded| &loaded.task)
            .find_map(|task| {
                let id = task.id()?;
                let matches = id == project
                    || (self.lookup.repo_of)(task, cx)
                        .is_some_and(|repo| repo.location().id == project);
                matches.then(|| id.to_string())
            })
            .unwrap_or_else(|| project.to_string())
    }

    /// Registers what runs tell a project repository: the live source of active runs and the
    /// activity source a restore waits on.
    pub(crate) fn register_project_sources(&self, cx: &mut App) {
        *LIVE_RUN_INDEX
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(self.live_run_index());
        LiveSources::register(Arc::new(self.live_source()), cx);
        if let Some(hooks) = bongos_project_repo::project_hooks(cx) {
            hooks
                .activity_sources
                .push(Arc::new(self.activity_source()));
        }
    }

    pub(crate) fn live_source(&self) -> WorkflowLiveSource {
        WorkflowLiveSource {
            runs: self.runs.clone(),
        }
    }

    pub(crate) fn activity_source(&self) -> WorkflowActivity {
        WorkflowActivity {
            runs: self.runs.clone(),
            projects: self.projects.clone(),
            holds: self.holds.clone(),
        }
    }
}

/// A run live in an engine ([`WorkflowEngine::live_run`]).
#[derive(Debug, Clone, PartialEq)]
pub struct LiveRun {
    pub record: RunToml,
    /// The current attempt.
    pub attempt: Attempt,
    pub state: RunState,
    /// The definition the attempt runs: its copy in the attempt, at its current revision.
    pub definition: Definition,
    /// The keys whose graph edits are landing now
    /// ([`crate::runtime::Runtime::landing_graph_edits`]): each is
    /// still in `state.running` until its landing ends.
    pub landing: Vec<NodeKey>,
}

/// What [`WorkflowEngine::live_run`] reads, shared with the engine: a landing engine's thread may
/// look a run up through it while the engine goes on.
#[derive(Clone)]
pub struct LiveRunIndex {
    runs: SharedLifecycle,
    projects: RunProjects,
}

impl LiveRunIndex {
    /// Run `run` as it is live in the engine: its record, its current attempt, its replayed state
    /// and its definition. `None` for a run the engine does not hold.
    pub fn live_run(&self, run: &str) -> Option<LiveRun> {
        let lifecycle = self.runs.lock().unwrap_or_else(PoisonError::into_inner);
        let record = lifecycle.record(run)?.clone();
        let attempt = record.attempts.last()?.clone();
        let state = lifecycle.state(run)?;
        let definition = lifecycle.runtime().definition(run)?.clone();
        let landing = lifecycle.runtime().landing_graph_edits(run);
        Some(LiveRun {
            record,
            attempt,
            state,
            definition,
            landing,
        })
    }

    /// The project repository run `run` was started in; `None` for a run of an old-format
    /// project or one the engine does not hold.
    pub fn project_of(&self, run: &str) -> Option<ProjectRepo> {
        self.projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(run)
            .cloned()
    }
}

/// The [`crate::fan_placement::Freeze`] of every tick the app runs: a fan placed elsewhere
/// carries what its detached built-in nodes froze in `cx`, frozen as it is placed. A freeze that
/// fails or panics keeps the fan here rather than taking the runs down with it.
pub(crate) fn app_freeze(
    cx: &mut App,
) -> impl FnMut(
    &str,
    &crate::builtin_nodes::NodeSubject,
    &str,
    &toml::Table,
) -> Result<Option<String>, String>
+ '_ {
    let builtins = crate::builtin_nodes::DetachedBuiltins::global(cx);
    move |program, subject, node, with| {
        let Some(builtin) = builtins.get(program) else {
            return Ok(None);
        };
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            builtin.freeze(subject, node, with, cx)
        }))
        .unwrap_or_else(|_| Err(format!("the freeze of '{program}' failed")))
    }
}

/// The index of the engine of this process, set once the engine is made.
static LIVE_RUN_INDEX: Mutex<Option<LiveRunIndex>> = Mutex::new(None);

/// The live runs of this process's engine; `None` before the engine is made (with workflows off
/// no run is live).
pub fn live_run_index() -> Option<LiveRunIndex> {
    LIVE_RUN_INDEX
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

impl WorkflowEngine {
    /// Hands the graph edit fields of held tries to the sink, each in the background: its
    /// submission is recorded once the change is made, and its receipt ends the hold. With no
    /// sink set (turned off since the try was held) the field is refused at once.
    fn submit_graph_edits(&self, cx: &mut App) {
        let submissions = self.lifecycle().runtime_mut().take_graph_edit_submissions();
        for submission in submissions {
            let run = submission.run.clone();
            let key = submission.key.clone();
            let refuse = |engine: &Self, cause: String, cx: &mut App| {
                let receipt = GraphEditReceipt::Refused {
                    change: None,
                    cause,
                };
                engine
                    .lifecycle()
                    .graph_edits_ended(&run, &key, receipt, &mut app_freeze(cx));
                engine.publish(cx);
            };
            let Some(sink) = GraphEditSinks::get(cx) else {
                refuse(self, GRAPH_EDITS_OFF.to_string(), cx);
                continue;
            };
            let Some(mut request) = self.graph_edit_request(submission) else {
                refuse(self, "the run's record is not loaded".to_string(), cx);
                continue;
            };
            let (submitted, told) = futures::channel::oneshot::channel();
            request.submitted = Some(submitted);
            let receipt = sink.submit(request, cx);
            let engine = self.clone();
            let (told_run, told_key) = (run.clone(), key.clone());
            cx.spawn(async move |cx| {
                if let Ok(note) = told.await {
                    let change = note.change;
                    let recorded = cx.update(|cx| {
                        let recorded = engine.lifecycle().runtime_mut().graph_edits_submitted(
                            &told_run,
                            &told_key,
                            &change.project,
                            &change.change_id,
                        );
                        if recorded == Ok(true) {
                            crate::node_status::NodeStatusSources::changed(cx);
                        }
                        recorded
                    });
                    // The sink lands the change only once the record names it.
                    note.recorded.send(recorded.map(|_| ())).ok();
                }
            })
            .detach();
            let engine = self.clone();
            cx.spawn(async move |cx| {
                let receipt = receipt.await;
                cx.update(|cx| {
                    let held = engine.lifecycle().graph_edits_ended(
                        &run,
                        &key,
                        receipt,
                        &mut app_freeze(cx),
                    );
                    if !held {
                        log::warn!(
                            "workflows: run {run}, {key}: graph edits ended after the key was let go"
                        );
                    }
                    engine.publish(cx);
                    crate::node_status::NodeStatusSources::changed(cx);
                });
            })
            .detach();
        }
    }

    /// What the sink needs about the run of `submission`, read from its record and definition.
    fn graph_edit_request(&self, submission: GraphEditSubmission) -> Option<GraphEditRequest> {
        let run_project = self
            .projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&submission.run)
            .map(|repo| repo.location().id.clone());
        let lifecycle = self.lifecycle();
        let record = lifecycle.record(&submission.run)?;
        let attempt = record.attempts.last()?;
        let definition = lifecycle.runtime().definition(&submission.run)?;
        let decl = definition.graph_edits.clone();
        // Staged for the run's end exactly when its end lands them (a rebalancer's verify run
        // does even with no `land_at`).
        let land_at = if bongos_graph_model::lands_at_end(definition, record) {
            bongos_workflow_model::definition::LandAt::RunEnd
        } else {
            bongos_workflow_model::definition::LandAt::Step
        };
        let submitted_since_finish = lifecycle
            .runtime()
            .state(&submission.run)
            .and_then(|state| state.graph_edits_since_finish.get(&submission.key).cloned())
            .unwrap_or_default()
            .into_iter()
            .map(|(_, change_id)| change_id)
            .collect();
        Some(GraphEditRequest {
            run_id: submission.run.clone(),
            attempt: attempt.n,
            node: submission.key,
            field: submission.field,
            workflow: record.workflow.clone(),
            run_project,
            run_task: record.task_id.clone(),
            decl,
            definition_hash: attempt.definition_hash.clone(),
            layer: record.layer.clone(),
            batch: submission.batch,
            land_at,
            refs: submission.refs,
            earlier: submission.earlier,
            earlier_nodes: submission.earlier_nodes,
            submitted_since_finish,
            submitted: None,
        })
    }
}

/// A run a landing check asks for.
pub(crate) struct LandingRequest {
    pub(crate) workflow: String,
    pub(crate) target: LandingTarget,
    pub(crate) reply: LandingReply,
}

/// What a landing check's run is on.
pub(crate) enum LandingTarget {
    /// A task, by id.
    Task(String),
    /// The change itself, as a project run in its snapshot.
    Change(ChangeRun),
}

/// The text of `field` in the result of the node that routed to the failure end `failure` names,
/// trimmed; `None` when the run failed some other way or the field holds no text.
fn failure_text(state: &RunState, failure: &Failure, field: &str) -> Option<String> {
    if failure.reason != FailureReason::FailureEndReached {
        return None;
    }
    let key = failure.node.as_ref()?;
    let result = state
        .finished
        .iter()
        .rev()
        .find(|finished| &finished.key == key)?
        .result
        .as_ref()?;
    let text = result.get(field)?.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// Hands the runs of landing checks to the engine's main-thread loop.
struct EngineLandingRuns {
    requests: futures::channel::mpsc::UnboundedSender<LandingRequest>,
}

impl LandingRuns for EngineLandingRuns {
    fn run(
        &self,
        workflow: &str,
        task_id: &str,
    ) -> futures::future::BoxFuture<'static, LandingRunEnd> {
        self.send(workflow, LandingTarget::Task(task_id.to_string()))
    }

    fn run_on_change(
        &self,
        workflow: &str,
        change: ChangeRun,
    ) -> futures::future::BoxFuture<'static, LandingRunEnd> {
        self.send(workflow, LandingTarget::Change(change))
    }

    fn run_on_change_report(
        &self,
        workflow: &str,
        change: ChangeRun,
    ) -> futures::future::BoxFuture<'static, LandingRunReport> {
        let (reply, report) = futures::channel::oneshot::channel();
        let request = LandingRequest {
            workflow: workflow.to_string(),
            target: LandingTarget::Change(change),
            reply: LandingReply::Report(reply),
        };
        let stopped = || {
            LandingRunReport::of_end(LandingRunEnd::NotStarted(
                "the workflow engine stopped".to_string(),
            ))
        };
        if self.requests.unbounded_send(request).is_err() {
            return Box::pin(std::future::ready(stopped()));
        }
        Box::pin(async move { report.await.unwrap_or_else(|_| stopped()) })
    }
}

impl EngineLandingRuns {
    fn send(
        &self,
        workflow: &str,
        target: LandingTarget,
    ) -> futures::future::BoxFuture<'static, LandingRunEnd> {
        let (reply, end) = futures::channel::oneshot::channel();
        let request = LandingRequest {
            workflow: workflow.to_string(),
            target,
            reply: LandingReply::End(reply),
        };
        if self.requests.unbounded_send(request).is_err() {
            return Box::pin(std::future::ready(LandingRunEnd::NotStarted(
                "the workflow engine stopped".to_string(),
            )));
        }
        Box::pin(async move {
            end.await.unwrap_or_else(|_| {
                LandingRunEnd::NotStarted("the workflow engine stopped".to_string())
            })
        })
    }
}

/// What settling a run reads, taken before any await.
#[derive(Clone)]
struct SettleContext {
    run: RunId,
    workflow: String,
    task_id: String,
    /// `None` for a group run, which completes no todo.
    todo: Option<TodoRef>,
    task: Option<Task>,
    definition: Definition,
    state: RunState,
    checkout: TaskCheckout,
    worktree: RunWorktree,
    attempt_dir: PathBuf,
    merge_is_ship: bool,
}

/// The file in an attempt directory recording the outcomes the engine delivered, so a run settled
/// again after a wait does not deliver them twice.
pub const DELIVERED_FILE: &str = "outcomes.json";

/// How long the end of a successful run waits for its completion hooks. Past it the run ends
/// anyway; a hook still running then leaves its task as the completion left it.
pub(crate) const COMPLETION_HOOKS_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(10 * 60);

impl WorkflowEngine {
    /// The failing tests the checks nodes of `run` reported, one line each (see
    /// `bongos_workflow_model::failing_tests::of`); empty for a run the engine does not know.
    pub fn failing_tests(&self, run: &str) -> Vec<String> {
        self.lifecycle()
            .state(run)
            .map(|state| bongos_workflow_model::failing_tests::of(&state))
            .unwrap_or_default()
    }

    /// Whether `run` has what settling it needs, as a test of which records qualify.
    #[cfg(test)]
    pub(crate) fn can_settle(&self, run: &str, cx: &App) -> bool {
        self.settle_context(run, cx).is_some()
    }

    fn settle_context(&self, run: &str, cx: &App) -> Option<SettleContext> {
        let (workflow, task_id, todo, definition, state, checkout, worktree, attempt_dir) = {
            let lifecycle = self.lifecycle();
            let record = lifecycle.record(run)?;
            // Only a group run may have no todo; any other run without one is not settled.
            if record.todo.is_none() && group_run_of(record).is_none() {
                return None;
            }
            (
                record.workflow.clone(),
                record.task_id.clone(),
                record.todo.clone(),
                lifecycle.runtime().definition(run)?.clone(),
                lifecycle.state(run)?,
                lifecycle.task_checkout(run)?.clone(),
                lifecycle.worktree(run)?.clone(),
                lifecycle.current_attempt_dir(run)?,
            )
        };
        let task = self
            .writes
            .tree(cx)
            .and_then(|tree| tree.task_by_id(&task_id).cloned());
        let merge_is_ship = task
            .as_ref()
            .is_none_or(|task| self.writes.merge_is_ship(task, cx));
        Some(SettleContext {
            run: run.to_string(),
            workflow,
            task_id,
            todo,
            task,
            definition,
            state,
            checkout,
            worktree,
            attempt_dir,
            merge_is_ship,
        })
    }

    /// Settles `run`, held at a succeeded end, in the background: final merge, deploy
    /// confirmation, outcomes and todo ([`task_link::next`]), then ends it or waits on Kyle.
    ///
    /// A run that lands its graph edits at its end ([`bongos_graph_model::lands_at_end`]) lands
    /// them first, through the sink's `before_end`, so nothing merges or completes before they
    /// landed; a landing that fails fails the run at its last key. An attempt already being
    /// settled is left to that settlement. A settlement whose attempt was cancelled or restarted
    /// meanwhile settles nothing: a new attempt reaches its own end and is settled by its own.
    fn settle_run(&self, run: RunId, cx: &mut App) {
        let Some(attempt) = self.attempt_of(&run) else {
            return;
        };
        if !self
            .settling
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert((run.clone(), attempt))
        {
            log::info!("workflows: run {run}, attempt {attempt} is being settled already");
            self.resettle
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert((run, attempt));
            return;
        }
        // The verification of the success end (`crate::run_end_checks`), from its markers: a
        // run that may have advanced its todo goes straight to the advance's re-entry (its
        // landing and merge are behind it), one whose checks before the advance passed to what
        // follows them, and any other runs those checks first.
        let state = self.lifecycle().state(&run).unwrap_or_default();
        let verify_first = self.verifies_ends(cx) && state.advancing.is_none() && !state.pre_passed;
        let engine = self.clone();
        if verify_first {
            cx.spawn(async move |cx| {
                if engine.verify_before_advance(&run, attempt, cx).await {
                    let landing = cx.update(|cx| engine.begin_landing(&run, attempt, cx));
                    engine
                        .settle_after_landing(&run, attempt, landing, cx)
                        .await;
                }
                engine.settled(run, attempt, cx);
            })
            .detach();
            return;
        }
        let landing = if state.advancing.is_some() {
            Ok(None)
        } else {
            self.begin_landing(&run, attempt, cx)
        };
        cx.spawn(async move |cx| {
            engine
                .settle_after_landing(&run, attempt, landing, cx)
                .await;
            engine.settled(run, attempt, cx);
        })
        .detach();
    }

    /// The settlement of attempt `attempt` of `run` is over: a request to settle it that came
    /// meanwhile is taken now, while the runtime still offers the run for settling.
    fn settled(&self, run: RunId, attempt: u32, cx: &mut AsyncApp) {
        let key = (run, attempt);
        self.settling
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&key);
        let again = self
            .resettle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&key);
        if again {
            let (run, _) = key;
            cx.update(|cx| {
                if self.lifecycle().runtime().wants_settling(&run) {
                    self.settle_run(run, cx);
                }
            });
        }
    }

    /// [`Self::run_end_landing`], marking a landing that began in flight, so a cancel from now
    /// on waits for its end (`cancel_at_end`).
    fn begin_landing(
        &self,
        run: &str,
        attempt: u32,
        cx: &mut App,
    ) -> Result<Option<gpui::Task<Result<(), String>>>, String> {
        let landing = self.run_end_landing(run, attempt, cx);
        if matches!(landing, Ok(Some(_))) {
            self.landing_ends
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert((run.to_string(), attempt));
        }
        landing
    }

    /// The number of the current attempt of `run`.
    pub(crate) fn attempt_of(&self, run: &str) -> Option<u32> {
        let lifecycle = self.lifecycle();
        lifecycle
            .record(run)
            .map(|record| record.attempts.last().map_or(1, |attempt| attempt.n))
    }

    /// Whether attempt `attempt` of `run` is still waiting at its end while its graph edits land:
    /// false once it was cancelled, restarted or settled.
    fn still_ending(&self, run: &str, attempt: u32) -> bool {
        self.attempt_of(run) == Some(attempt)
            && self
                .lifecycle()
                .state(run)
                .is_some_and(|state| state.ending.is_some() && state.ended.is_none())
    }

    async fn settle_after_landing(
        &self,
        run: &str,
        attempt: u32,
        landing: Result<Option<gpui::Task<Result<(), String>>>, String>,
        cx: &mut AsyncApp,
    ) {
        let landed = match landing {
            Ok(Some(task)) => {
                // Marked in flight by `settle_run`, before this task first ran.
                let key = (run.to_string(), attempt);
                let landed = task.await;
                self.landing_ends
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&key);
                let cancelling = self
                    .cancelling
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&key);
                if !cx.update(|_| self.still_ending(run, attempt)) {
                    // Restarted, handed over or ended while it landed: the result is the old
                    // attempt's.
                    log::info!(
                        "workflows: run {run}, attempt {attempt} stopped while its graph edits \
                         landed; its landing settles nothing"
                    );
                    return;
                }
                if cancelling {
                    cx.update(|cx| self.end_cancelled_landing(run, landed, cx));
                    return;
                }
                landed
            }
            Ok(None) => Ok(()),
            Err(cause) => Err(cause),
        };
        if let Err(cause) = landed {
            let result = cx.update(|cx| {
                let state = self.lifecycle().state(run).unwrap_or_default();
                let failure = crate::graph_edits::run_end_failure(&state, &cause);
                let result = self.lifecycle().settle(run, Settlement::Fail(failure));
                self.publish(cx);
                result
            });
            if let Err(error) = result {
                log::warn!("workflows: could not fail run {run} at its end: {error}");
            }
            return;
        }
        let project_end = cx.update(|_| self.lifecycle().project_end(run));
        if let Some(end) = project_end {
            // A run with no task: its merge, if it names one, and nothing of a task's.
            let mut settled = cx
                .background_spawn(async move {
                    crate::lifecycle::project_settlement(&Git::new("git"), &end).await
                })
                .await;
            if cx.update(|_| self.attempt_of(run)) != Some(attempt) {
                return;
            }
            // It has no todo to advance: the checks after the advance run once its merge and
            // documents are in, before it ends. Its merge is recorded before them, so a crash
            // after they passed never leaves a merge unrecorded.
            if settled.settlement == Settlement::Succeed && cx.update(|cx| self.verifies_ends(cx)) {
                if let Some(head) = settled.merged_head.take() {
                    let recorded = cx.update(|_| {
                        self.lifecycle()
                            .record_merge(run, task_link::MERGE_GATE, head)
                    });
                    if let Err(refusal) = recorded {
                        settled.settlement = Settlement::Fail(Failure::new(
                            FailureReason::WorktreeUnavailable,
                            None,
                            refusal.to_string(),
                        ));
                    }
                }
            }
            if settled.settlement == Settlement::Succeed && cx.update(|cx| self.verifies_ends(cx)) {
                match self.verify_after_advance(run, attempt, cx).await {
                    Some(settlement) => settled.settlement = settlement,
                    None => return,
                }
            }
            let result = cx.update(|cx| {
                let result = self.lifecycle().settle_project(run, settled);
                self.publish(cx);
                result
            });
            if let Err(error) = result {
                log::warn!("workflows: could not settle run {run}: {error}");
            }
            return;
        }
        let Some(settlement) = self.settlement(run, attempt, cx).await else {
            return;
        };
        if cx.update(|_| self.attempt_of(run)) != Some(attempt) {
            return;
        }
        let result = cx.update(|cx| {
            let result = self.lifecycle().settle(run, settlement);
            self.publish(cx);
            result
        });
        if let Err(error) = result {
            log::warn!("workflows: could not settle run {run}: {error}");
        }
    }

    /// Ends `run`, cancelled while its run-end graph edits landed, as the landing ended: landed,
    /// it ends Succeeded with [`crate::graph_edits::RUN_END_CANCEL_NOTE`] and nothing else of its
    /// settlement runs (no merge, no outcomes); otherwise (abandoned, refused) it ends Cancelled.
    fn end_cancelled_landing(&self, run: &str, landed: Result<(), String>, cx: &mut App) {
        let result = match landed {
            Ok(()) => self.lifecycle().settle_noted(
                run,
                Settlement::Succeed,
                Some(crate::graph_edits::RUN_END_CANCEL_NOTE.to_string()),
            ),
            Err(cause) => {
                log::info!("workflows: run {run} cancelled at its end; its graph edits: {cause}");
                self.lifecycle().cancel(run)
            }
        };
        if let Err(error) = result {
            log::warn!("workflows: could not end run {run}, cancelled at its end: {error}");
        }
        self.publish(cx);
    }

    /// The landing of the run-end graph edits of `run`, held at its succeeded end: `None` for a
    /// run that does not land at its end, else the sink's `before_end` once `Ending` is recorded
    /// (at once `Ok` when no node staged a batch). `Err` when the run cannot wait at its end.
    /// The sink is told when `attempt` stops being at its end, and records no change for it then.
    fn run_end_landing(
        &self,
        run: &str,
        attempt: u32,
        cx: &mut App,
    ) -> Result<Option<gpui::Task<Result<(), String>>>, String> {
        let run_project = self
            .projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(run)
            .map(|repo| repo.location().id.clone());
        let request = {
            let mut lifecycle = self.lifecycle();
            let (Some(record), Some(definition)) =
                (lifecycle.record(run), lifecycle.runtime().definition(run))
            else {
                return Ok(None);
            };
            if !bongos_graph_model::lands_at_end(definition, record) {
                return Ok(None);
            }
            let (record, definition) = (record.clone(), definition.clone());
            lifecycle
                .begin_ending(run)
                .map_err(|refusal| refusal.to_string())?;
            let state = lifecycle.state(run).unwrap_or_default();
            let batches = crate::graph_edits::run_end_batches(&definition, &state);
            let verified = crate::graph_edits::rebalance_verified(&definition, &state);
            let engine = self.clone();
            let recorded_run = run.to_string();
            let current_engine = self.clone();
            let current_run = run.to_string();
            crate::graph_edits::RunEndRequest {
                run_id: run.to_string(),
                attempt,
                workflow: record.workflow.clone(),
                run_project,
                run_task: record.task_id.clone(),
                decl: definition.graph_edits,
                definition_hash: record
                    .attempts
                    .last()
                    .map(|attempt| attempt.definition_hash.clone())
                    .unwrap_or_default(),
                layer: record.layer.clone(),
                last_key: crate::graph_edits::last_key(&state),
                change_id: state.ending.clone().flatten(),
                earlier_changes: state.ending_changes.clone(),
                batches,
                record_change: Box::new(move |change_id, _cx| {
                    // A later attempt is never told of an earlier one's change.
                    if !engine.still_ending(&recorded_run, attempt)
                        || engine.is_cancelling(&recorded_run, attempt)
                    {
                        return Err(crate::graph_edits::RUN_END_STOPPED.to_string());
                    }
                    engine
                        .lifecycle()
                        .record_ending(&recorded_run, change_id)
                        .map_err(|refusal| refusal.to_string())
                }),
                // A cancel while the change is built lands nothing.
                current: Box::new(move |_cx| {
                    current_engine.still_ending(&current_run, attempt)
                        && !current_engine.is_cancelling(&current_run, attempt)
                }),
                verified,
            }
        };
        LiveModesRegistry::changed(cx);
        NeedsYouRegistry::changed(cx);
        match GraphEditSinks::get(cx) {
            Some(sink) => Ok(Some(sink.before_end(request, cx))),
            None if request.batches.is_empty()
                && request.change_id.is_none()
                && request.verified.is_none() =>
            {
                Ok(Some(gpui::Task::ready(Ok(()))))
            }
            None => Err(GRAPH_EDITS_OFF.to_string()),
        }
    }

    async fn settlement(&self, run: &str, attempt: u32, cx: &mut AsyncApp) -> Option<Settlement> {
        loop {
            let Some(context) = cx.update(|cx| self.settle_context(run, cx)) else {
                return Some(Settlement::Fail(Failure::new(
                    FailureReason::WorktreeUnavailable,
                    None,
                    "the run's task is not loaded",
                )));
            };
            let finale = Finale::read(
                &context.definition,
                context.task.as_ref(),
                context.todo.as_ref(),
                context.merge_is_ship,
            );
            let mut merged = context
                .state
                .merged
                .iter()
                .any(|merged| merged.join == task_link::MERGE_GATE);
            // A read-only run (explain, risk findings, review) makes no commit: there is nothing
            // to merge, so it does not wait on Kyle for the final merge.
            // A ships todo still waits for the sign-off, and a run that left uncommitted edits in
            // its worktree has work to merge; the files the run delivers as its outcomes are not
            // edits.
            if !merged
                && finale.may_skip_merge_gate()
                && let Some(request) = merge_request(&context)
            {
                let git = Git::new("git");
                let run_worktree = context.worktree.path.clone();
                let outputs = outcomes::worktree_outputs(
                    &context.definition,
                    &context.state,
                    &context.worktree,
                );
                merged = cx
                    .background_spawn(async move {
                        builtin_merge::nothing_to_merge(&git, &request, &run_worktree, &outputs)
                            .await
                    })
                    .await;
            }
            let delivered = context.attempt_dir.join(DELIVERED_FILE).exists();
            match task_link::next(&finale, &context.state, merged, delivered) {
                Next::Wait { key, question } => return Some(Settlement::Wait { key, question }),
                Next::Merge => {
                    let Some(request) = merge_request(&context) else {
                        return Some(Settlement::Fail(Failure::new(
                            FailureReason::WorktreeUnavailable,
                            None,
                            "the task has no worktree and branch to merge the run into",
                        )));
                    };
                    let merger = self.merger.clone();
                    let merged = cx.background_spawn(async move { merger(&request) }).await;
                    match merged {
                        Ok(head) => {
                            if let Err(refusal) =
                                self.lifecycle()
                                    .record_merge(run, task_link::MERGE_GATE, head)
                            {
                                return Some(Settlement::Fail(Failure::new(
                                    FailureReason::WorktreeUnavailable,
                                    None,
                                    refusal.to_string(),
                                )));
                            }
                        }
                        Err(refusal) => {
                            let reason = match refusal {
                                MergeRefusal::Conflict(_) => FailureReason::MergeConflict,
                                _ => FailureReason::WorktreeUnavailable,
                            };
                            return Some(Settlement::Fail(Failure::new(
                                reason,
                                None,
                                refusal.to_string(),
                            )));
                        }
                    }
                }
                Next::Deliver => {
                    if let Some(failure) = self.deliver_all(&context, cx).await {
                        return Some(Settlement::Fail(failure));
                    }
                }
                Next::CompleteTodo => {
                    // A group run has no todo to complete: it ends succeeded, and neither @todo
                    // nor @refused opens.
                    let Some(todo) = context.todo.clone() else {
                        return Some(Settlement::Succeed);
                    };
                    let verify = cx.update(|cx| self.verifies_ends(cx));
                    let advancing = context.state.advancing.clone();
                    let task_id = context.task_id.clone();
                    let todo_id = task_link::todo_id(context.task.as_ref(), &todo);
                    let command: WriteCommand = match advancing.clone() {
                        // The advance may have happened before a crash or a wait: exactly the
                        // todo `Advancing` named, and only while it is still open.
                        Some(todo_id) => Box::new(move |tree, ctx| {
                            task_link::advance_if_open(
                                tree,
                                ctx,
                                &task_id,
                                todo_id.as_deref(),
                                &todo,
                            )
                        }),
                        None => Box::new(move |tree, ctx| {
                            task_link::complete_change(tree, ctx, &task_id, &todo)
                        }),
                    };
                    if verify && advancing.is_none() {
                        if !cx.update(|_| self.mark_end(run, Event::Advancing { todo_id })) {
                            return None;
                        }
                    }
                    let write = cx.update(|cx| {
                        self.writes.write(
                            WorkContext::new(task_link::by(&context.workflow), now()),
                            command,
                            cx,
                        )
                    });
                    let result = write.await;
                    let advanced = match &result {
                        Err(bongos_work::WriteError::Refused(reason)) => {
                            reason == task_link::ALREADY_ADVANCED
                        }
                        other => other.is_ok(),
                    };
                    if advanced {
                        // The hooks look at the run's worktree, so the run ends only after them.
                        let hooks = cx.update(|cx| {
                            CompletionHooks::after_complete(
                                &context.task_id,
                                &context.run,
                                &context.worktree.path,
                                cx,
                            )
                        });
                        let timeout = cx.background_executor().timer(COMPLETION_HOOKS_TIMEOUT);
                        if let futures::future::Either::Right(_) =
                            futures::future::select(hooks, timeout).await
                        {
                            log::warn!(
                                "workflows: run {} ends without its completion hooks, which \
                                 took longer than {COMPLETION_HOOKS_TIMEOUT:?}",
                                context.run
                            );
                        }
                    }
                    let completed = if advanced {
                        Completed::Done
                    } else {
                        task_link::completed(&context.state, &result)
                    };
                    return match completed {
                        // The checks after the advance, before the run ends.
                        Completed::Done if verify => {
                            self.verify_after_advance(run, attempt, cx).await
                        }
                        Completed::Done => Some(Settlement::Succeed),
                        Completed::Wait { key, question } => {
                            Some(Settlement::Wait { key, question })
                        }
                    };
                }
            }
        }
    }

    /// Delivers every outcome of the run, then records them delivered. The failure when one the
    /// success ends promised could not be delivered; an outcome nobody promised that fails is
    /// logged and skipped.
    async fn deliver_all(&self, context: &SettleContext, cx: &mut AsyncApp) -> Option<Failure> {
        let limits = cx.update(|_| self.lifecycle().runtime().run_limits(&context.run));
        let promised = outcomes::promised(&context.definition, &context.state, &limits);
        let mut delivered: Vec<Outcome> = Vec::new();
        let mut first_failure: Option<(Reported, String)> = None;
        let mut record = Vec::new();
        for reported in outcomes::collect(&context.definition, &context.state) {
            match self.deliver(context, &reported, cx).await {
                Ok(done) => {
                    delivered.push(reported.outcome.kind());
                    record.push(format!("{done:?}"));
                }
                Err(detail) => {
                    log::warn!(
                        "workflows: run {} could not deliver an outcome of {}: {detail}",
                        context.run,
                        reported.key
                    );
                    if first_failure.is_none() {
                        first_failure = Some((reported, detail));
                    }
                }
            }
        }
        if let Some(missing) = promised.iter().find(|outcome| !delivered.contains(outcome)) {
            let (key, detail) = match first_failure {
                Some((reported, detail)) if reported.outcome.kind() == *missing => {
                    (Some(reported.key), detail)
                }
                _ => (None, "no node delivered it".to_string()),
            };
            return Some(Failure::new(
                FailureReason::OutcomePromisedNotDelivered,
                key,
                detail,
            ));
        }
        let marker = context.attempt_dir.join(DELIVERED_FILE);
        let text = serde_json::to_string_pretty(&record).unwrap_or_default();
        if let Err(error) = std::fs::write(&marker, text) {
            log::warn!("workflows: could not write {}: {error}", marker.display());
        }
        None
    }

    /// Delivers one outcome.
    async fn deliver(
        &self,
        context: &SettleContext,
        reported: &Reported,
        cx: &mut AsyncApp,
    ) -> Result<Delivered, String> {
        let by = WorkContext::new(task_link::by(&context.workflow), now());
        let task_id = context.task_id.clone();
        match &reported.outcome {
            RunOutcome::Pr {
                url,
                title,
                branch,
                draft,
            } => {
                let result = outcomes::pr_result(url, title.as_deref(), branch.as_deref(), *draft);
                let write = cx.update(|cx| {
                    self.writes.write(
                        by,
                        Box::new(move |tree, ctx| {
                            outcomes::pr_change(tree, ctx, &task_id, result.clone())
                        }),
                        cx,
                    )
                });
                write.await.map_err(|error| error.to_string())?;
                Ok(Delivered::Pr { url: url.clone() })
            }
            RunOutcome::Document { path } => {
                let task = context
                    .task
                    .as_ref()
                    .ok_or("the run's task is not loaded")?;
                let root = outcomes::source_root(&context.worktree, &reported.key, path);
                let source = outcomes::source_file(&root, path)?;
                let name = outcomes::copy_document(&source, &task.dir)?;
                let description = outcomes::document_description(&context.run, &reported.key.node);
                let manifest = outcomes::shared_manifest(&task.dir, &name, &description)?;
                let write = cx.update(|cx| {
                    self.writes.write(
                        by,
                        Box::new(move |tree, ctx| {
                            outcomes::manifest_change(tree, ctx, &task_id, manifest.clone())
                        }),
                        cx,
                    )
                });
                write.await.map_err(|error| error.to_string())?;
                Ok(Delivered::Document { name })
            }
            RunOutcome::Tasks { path } => {
                let task = context
                    .task
                    .as_ref()
                    .ok_or("the run's task is not loaded")?;
                let root = outcomes::source_root(&context.worktree, &reported.key, path);
                let source = outcomes::source_file(&root, path)?;
                let written = outcomes::copy_proposal(task, &source, &context.workflow)?;
                Ok(Delivered::Proposal { path: written })
            }
            // A claim, checked before the advance when success ends are verified: nothing of
            // it is written to the task.
            RunOutcome::MergedPr { url } => Ok(Delivered::Pr { url: url.clone() }),
        }
    }
}

/// The final merge of the run into its task branch.
fn merge_request(context: &SettleContext) -> Option<MergeRequest> {
    Some(MergeRequest {
        task_worktree: context.checkout.worktree.clone()?,
        task_branch: context.checkout.branch.clone()?,
        run_git_dir: context.worktree.git_dir.clone(),
        run_branch: context.worktree.branch.clone(),
        run_id: context.run.clone(),
        workflow: context.workflow.clone(),
        todo: context.todo.as_ref()?.name.clone(),
        style: MergeStyle::default(),
        job: false,
    })
}

/// The start checks of the app: 04's agent health, the program interpreter lookup and the MCP
/// servers the background discovery found (`None`, which skips the check, for a CLI that was
/// never discovered or whose discovery timed out).
pub(crate) struct AppChecks {
    validation: ValidationContext,
    agents: BTreeMap<AgentKind, Result<(), String>>,
    python: Option<String>,
    env: BTreeMap<String, String>,
    /// The servers each discovered CLI has, less `workflows.mcp_exclude`.
    mcp: BTreeMap<AgentKind, BTreeSet<String>>,
    mcp_exclude: Vec<String>,
    /// `work.repositories` and the project's declarations, for `task.merge_method`.
    repositories: Vec<bongos_work::settings::Repository>,
}

impl AppChecks {
    /// The checks over what `cache` holds at `now`, in the directory `cwd`.
    pub(crate) fn from_cache(
        validation: ValidationContext,
        cache: &Mutex<McpCache>,
        cwd: &Path,
        now: Instant,
        mcp_exclude: Vec<String>,
    ) -> Self {
        let cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
        let mcp = [AgentKind::Claude]
            .into_iter()
            .filter_map(|kind| {
                let found = cache.get(kind, cwd, now)?;
                Some((kind, mcp::available(found, &mcp_exclude)))
            })
            .collect();
        Self {
            validation,
            agents: BTreeMap::new(),
            python: None,
            env: BTreeMap::new(),
            mcp,
            mcp_exclude,
            repositories: Vec::new(),
        }
    }

    fn read(cache: &Mutex<McpCache>, wiring: &crate::extensions::EngineWiring, cx: &App) -> Self {
        let mut agents = BTreeMap::new();
        let mut env: BTreeMap<String, String> = std::env::vars().collect();
        if let Some(health) = ChatHealth::global(cx) {
            let health = health.read(cx);
            env = health.env().clone();
            let claude = health.health(Agent::Claude);
            let verdict = match claude.state {
                HealthState::NotFound | HealthState::LoggedOut => Err(claude.fix.clone()),
                HealthState::Ready { .. } | HealthState::Unchecked | HealthState::Waiting => Ok(()),
            };
            agents.insert(AgentKind::Claude, verdict);
        }
        let repositories = known_repositories(cx);
        let settings = WorkflowsSettings::get_global(cx);
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
        Self {
            agents,
            python: settings.programs.python.clone(),
            env,
            repositories,
            ..Self::from_cache(
                settings
                    .validation_context_with(wiring.spread_limit())
                    .with_needs(bongos_project_repo::installed_rules(cx).node_key_rule("needs")),
                cache,
                &cwd,
                Instant::now(),
                settings.mcp_exclude.clone(),
            )
        }
    }
}

impl StartChecks for AppChecks {
    fn agent(&self, kind: AgentKind) -> Result<(), String> {
        self.agents.get(&kind).cloned().unwrap_or(Ok(()))
    }

    fn mcp_exclude(&self) -> Vec<String> {
        self.mcp_exclude.clone()
    }

    fn interpreter(&self) -> Result<(), String> {
        Interpreter::find(self.python.as_deref(), &self.env)
            .map(|_| ())
            .map_err(|failure| failure.detail)
    }

    fn mcp_servers(&self, kind: AgentKind) -> Option<BTreeSet<String>> {
        self.mcp.get(&kind).cloned()
    }

    fn validation(&self) -> ValidationContext {
        self.validation.clone()
    }

    fn merge_method(&self, tree: &WorkTree, task_id: &str) -> Option<String> {
        repository_merge_method(tree, task_id, &self.repositories)
    }
}

/// `work.repositories` and the open projects' declarations; none before the work settings load.
fn known_repositories(cx: &App) -> Vec<bongos_work::settings::Repository> {
    use ::settings::Settings as _;
    if bongos_work::WorkSettings::try_get(cx).is_some() {
        bongos_work::repositories_engine::RepositorySource::all(cx)
    } else {
        Vec::new()
    }
}

fn repository_merge_method(
    tree: &WorkTree,
    task_id: &str,
    repositories: &[bongos_work::settings::Repository],
) -> Option<String> {
    bongos_work::repositories_engine::resolve_repository(tree, task_id, repositories)
        .and_then(|repository| repository.merge_method.clone())
}

/// The merge method the repository of task `task_id` declares, which a run's `task.merge_method`
/// reads; `None` when it declares none (the input is then `squash`).
pub fn declared_merge_method(tree: &WorkTree, task_id: &str, cx: &App) -> Option<String> {
    repository_merge_method(tree, task_id, &known_repositories(cx))
}

/// The project layer of an old-format `task`: `<root>/projects/<project>/workflows`, where the
/// project is the first folder of the task's directory under the projects folder. `None` for a
/// new-format task or a task outside the work root.
pub fn old_format_layer(root: &Path, task: &Task) -> Option<PathBuf> {
    if task.definition.is_some() {
        return None;
    }
    let projects = bongos_work_model::layout::projects_dir(root);
    let slug = task.dir.strip_prefix(projects).ok()?.components().next()?;
    Some(project_layer_dir(root, &slug.as_os_str().to_string_lossy()))
}

/// Creates the global engine when `workflows.enabled` is true. Call after [`crate::init`].
pub(crate) fn init(cx: &mut App) {
    WorkflowEngine::ensure(cx);
}

/// The version of the running app as `major.minor.patch`.
pub fn app_version_text(cx: &App) -> String {
    let version = release_channel::AppVersion::global(cx);
    format!("{}.{}.{}", version.major, version.minor, version.patch)
}
