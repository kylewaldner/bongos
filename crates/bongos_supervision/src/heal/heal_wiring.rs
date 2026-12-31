//! The app's wiring of healing: the heal coordinator of every project whose writer this process
//! holds, built over the workflow engine and the project's repository and state, behind the
//! [`HealHub`] the alert router asks.
//!
//! - The coordinator's seams are real: run facts from the engine's records, bounds from the
//!   workflow definitions and the `supervision.heal` settings, heal runs started through the
//!   engine in a working copy the repository makes, landing through the repository, reruns through
//!   `WorkflowEngine::retry_fresh_at`, the job's heal count in the ledger, and the restart
//!   recovery of the healer's working copies.
//! - The coordinator runs on the router's background thread, while the engine and landing act on
//!   the main thread with the app: those acts go through a queue the main thread drains
//!   ([`MainQueue`]); nothing waits on the main thread, so a pass holding the router can never
//!   deadlock with the main thread. An act the engine refuses later is told back to the
//!   coordinator ([`Coordinator::start_refused`], [`Coordinator::rerun_refused`]).
//! - The engine's run events reach the coordinator: a heal run's triage and end, the success of a
//!   rerun the coordinator verifies, a cancelled run; so do the landing events of the projects'
//!   changes. A timer ends heals past their wall time and applies the stall stops.
//! - Healing stays gated: every entry point reads `supervision.enabled`, and whether healing is on
//!   for a run reads `supervision.heal.enabled` (default off) through the effective bounds.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bongos_hosted_model::healing::{Filed, StopFacts, StopFired};
use bongos_lanes::DispatcherRecord;
use bongos_project_repo::{
    AbandonRefused, ChangeFilter, ChangeState, LandMode, LandRequest, ProjectRepo,
};
use bongos_project_repo_model::FileChange;
use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_project_repo_model::{AuthorKind, ChangeMeta};
use bongos_supervision_model::FileSet;
use bongos_supervision_model::bounds::{
    self, AppHeal, EffectiveHeal, HealBounds, HealLimits, ProjectHeal,
};
use bongos_supervision_model::brief::{BriefEvidence, BriefFailure, BriefInput};
use bongos_supervision_model::heal::{ActiveHeal, HealLogRow, LOG_PREFIX};
use bongos_supervision_model::heal_run::{TRIAGE_NODE, TestsReport, changed_paths};
use bongos_supervision_model::protected::{PROJECT_ADDITIONS_FILE, ProtectedSection};
use bongos_supervision_model::router::AlertRow;
use bongos_supervision_model::snapshot::Snapshot;
use bongos_unattended_model::routing::RoutingTable;
use bongos_work::OpenProjectRepos;
use bongos_work_model::Author;
use bongos_workflow::{RunStatus, StartRequest, WorkflowEngine, WorkflowEvent};
use bongos_workflow_model::definition::HealDecl;
use bongos_workflow_model::record::{EndState, RunSubject, RunToml, RunTreeRecord, StartedBy};
use bongos_workflow_model::{FailureReason, NodeKey, RunState, UnattendedChoice};
use futures::StreamExt as _;
use gpui::{App, AppContext as _, Global};
use settings::{Settings as _, SettingsStore};

use crate::SupervisionSettings;
use crate::core::heal_error::HealError;
use crate::core::heal_hub::{HealHub, HealHubGlobal, HubCoordinator};
use crate::core::heal_store::{HEAL_NAMESPACE, HealStore, StateWriterHealStore, json_of};
use crate::core::ports::{EnginePort, Landing, LandingDetails, ProjectPort};
use crate::core::project_reads;
use crate::core::published::Published;
use crate::core::rerun::{HealRerunEngine, HealRoll, RerunCommit, RetryRefusal};
use crate::core::roll_error::RollError;
use crate::core::roll_starter::{RollInputs, RollStarter};
use crate::core::run_facts::RunFactsSource;
use crate::heal::estimate_writer::EstimateWriter;
use crate::heal::heal_check::{CheckContext, CheckTrees, HealCheckWork};
use crate::heal::heal_coordinator::{Coordinator, CoordinatorSeams};
use crate::heal::heal_handoff::TryEnd;
use crate::heal::heal_landing::{ChangeNow, HealChange, HealLandingSeam, HealRunRecord};
use crate::heal::heal_notes::HealLearning;
use crate::heal::heal_recovery::{HealRecovery, HealerCopy};
use crate::heal::heal_rows::change_digest;
#[cfg(test)]
use crate::heal::heal_seams::NoDefinitionEdit;
use crate::heal::heal_seams::{
    HealBoundsSource, HealBudgets, HealStart, JobHeals, OverrunFiring, OverrunSeams, OverrunStops,
    QueuedStallStops, RunFacts, SharedHealBudget, StallStops,
};
use crate::heal::heal_starter::{
    HEAL_WORKFLOW, HealBriefs, HealEngine, HealFailure, HealFailures, HealProject, HealRouting,
    HealRunSeams, HealRunStarter, HealWorkingCopies,
};
use crate::router::notices::NoticeFanout;
use crate::router::router_seams::FixQueueFiler;
use crate::router::router_store::StateWriterStore;
use crate::router::writer_wiring::{
    ProcessPresence, SystemDesktop, context_inbox, hand_environment_alert,
};
use crate::supervision_source::SupervisionSource as _;

/// Where the files of a heal run made for a working copy go, under the project's `files/`.
pub(crate) const HEAL_RUN_FILES: &str = "heal";
/// The longest the wall-time timer sleeps between two looks.
const TIMER_MAX: Duration = Duration::from_secs(60);

pub(crate) use crate::core::main_queue::MainQueue;

/// Starts a workflow run on the main thread; the run's id.
pub(crate) trait RunStarts: Send + Sync {
    fn start(&self, request: StartRequest, cx: &mut App) -> Result<String, String>;
}

/// Starts runs through the app's workflow engine.
pub(crate) struct EngineStarts;

impl RunStarts for EngineStarts {
    fn start(&self, request: StartRequest, cx: &mut App) -> Result<String, String> {
        let engine = cx
            .try_global::<WorkflowEngine>()
            .cloned()
            .ok_or_else(|| "no workflow engine runs in this process".to_string())?;
        engine
            .start(request, cx)
            .map_err(|refusal| refusal.to_string())
    }
}

/// What the main thread last read of the app's projects for the seams, which run on other
/// threads; published whole by [`HealContext::refresh`].
#[derive(Default)]
pub(crate) struct ProjectsSnapshot {
    /// The open projects whose writer this process holds.
    pub(crate) repos: BTreeMap<String, ProjectRepo>,
    pub(crate) engine: Option<WorkflowEngine>,
    /// The installed rules' rule for a node's `needs`, as the main thread last read it.
    pub(crate) needs: Option<bongos_workflow_model::NodeKeyRule>,
    pub(crate) routing: BTreeMap<String, Option<RoutingTable>>,
    pub(crate) routing_path: Option<String>,
    pub(crate) unattended: BTreeMap<String, UnattendedChoice>,
    /// The inbox's root while it is on.
    pub(crate) inbox_root: Option<PathBuf>,
}

/// What the main thread last read of the settings for the seams; published whole by
/// [`HealContext::refresh`].
#[derive(Default)]
pub(crate) struct SettingsSnapshot {
    pub(crate) supervision_on: bool,
    pub(crate) app_heal: AppHeal,
    pub(crate) watch_interval: Option<Duration>,
    /// The watchers' thresholds of `supervision.watch`, which the overrun tests read.
    pub(crate) thresholds: Option<bongos_supervision_model::pass::Thresholds>,
    /// `supervision.watch.estimate_*`.
    pub(crate) estimate_params: Option<bongos_supervision_model::estimate::EstimateParams>,
    /// `supervision.roll`.
    pub(crate) roll: Option<crate::supervision_settings::RollSettings>,
    pub(crate) max_fix_rounds: Option<u32>,
}

/// The settings snapshot of what the main thread read: the supervision settings (when
/// registered) and the workflows' `max_fix_rounds`.
pub(crate) fn settings_snapshot(
    settings: Option<&SupervisionSettings>,
    max_fix_rounds: Option<u32>,
) -> SettingsSnapshot {
    SettingsSnapshot {
        supervision_on: settings.is_some_and(|settings| settings.enabled),
        app_heal: settings
            .map(|settings| app_heal(&settings.heal))
            .unwrap_or_default(),
        watch_interval: settings.map(|settings| settings.watch.interval),
        thresholds: settings
            .map(|settings| settings.watch.thresholds(crate::WatchContext::default())),
        estimate_params: settings.map(|settings| settings.watch.estimate_params()),
        roll: settings.map(|settings| settings.roll.clone()),
        max_fix_rounds,
    }
}

/// What this process keeps of its heals, and the setters' parts of the wiring; read and written
/// under one lock, never held while a snapshot is read.
#[derive(Default)]
struct HealBook {
    /// The heal run of each heal, as this process started it.
    heal_runs: BTreeMap<String, String>,
    /// The heal runs whose triage was told to the coordinator.
    triaged: BTreeSet<String>,
    /// The agent tries of heal runs told to the coordinator, as `<run> <node key> <try>`.
    tries_seen: BTreeSet<String>,
    /// The runs whose estimate this process wrote (or found written).
    estimated: BTreeSet<String>,
    /// The projects whose coordinator was made and recovered.
    recovered: BTreeSet<String>,
    /// The projects whose landing events are heard.
    hearing: BTreeSet<String>,
    stalls: BTreeMap<String, Arc<QueuedStallStops>>,
    /// The `[heal]` tables of each project's workflow definitions and of its `project.toml`, by
    /// the commit they were read at (a cache the bounds fill off the main thread).
    decls: BTreeMap<String, (String, ProjectDecls)>,
    runs: Option<Arc<dyn RunFactsSource>>,
    starts: Option<Arc<dyn RunStarts>>,
    /// This process is a window (its own client), not an engine host.
    window: bool,
    /// The app's background executor, which a ledger's remote rows are sent on.
    executor: Option<gpui::BackgroundExecutor>,
    /// Each project's bound on the heals of a stop, with the `[self_healing]` table it was built
    /// under (on or off: the claims of heals begun while it was on end through it).
    budgets: BTreeMap<String, (bongos_hosted_model::SelfHealing, SharedHealBudget)>,
    /// Whether a claim sweep is running, and how long the timer waits after sweeps that stayed due.
    sweep: SweepPacing,
}

/// The most timer passes skipped between two sweeps that stayed due.
const SWEEP_SKIP_MAX: u32 = 31;

/// Paces the timer's claim sweeps: at most one runs at a time, and each sweep that leaves claims
/// due doubles the passes skipped before the next (up to [`SWEEP_SKIP_MAX`]); a sweep that did
/// all its work, or a change of the hosted settings, starts the pace over.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct SweepPacing {
    running: bool,
    skip: u32,
    failures: u32,
}

impl SweepPacing {
    /// Whether a sweep may start at this pass; when it may, it counts as running.
    pub(crate) fn begin(&mut self) -> bool {
        if self.running {
            return false;
        }
        if self.skip > 0 {
            self.skip -= 1;
            return false;
        }
        self.running = true;
        true
    }

    /// A sweep ended; `done` when it left nothing due.
    pub(crate) fn finish(&mut self, done: bool) {
        self.running = false;
        if done {
            self.failures = 0;
            self.skip = 0;
        } else {
            self.failures = self.failures.saturating_add(1).min(8);
            self.skip = ((1u32 << self.failures) - 1).min(SWEEP_SKIP_MAX);
        }
    }

    /// The next pass sweeps (unless one is running): the settings changed.
    pub(crate) fn reset(&mut self) {
        self.skip = 0;
        self.failures = 0;
    }
}

/// The heal wiring of this process.
pub(crate) struct HealContext {
    projects: Published<ProjectsSnapshot>,
    settings: Published<SettingsSnapshot>,
    book: Mutex<HealBook>,
    pub(crate) queue: MainQueue,
    pub(crate) hub: Arc<HealHub>,
    /// The desktop notifications of alerts; its one task takes them to the main thread.
    desktop: Arc<SystemDesktop>,
}

#[derive(Clone)]
pub(crate) struct HealContextGlobal(pub Arc<HealContext>);

impl Global for HealContextGlobal {}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs a repository future (which spawns git or jj) to completion on this thread. These calls
/// never run on the main thread.
fn block_on<F: std::future::Future>(future: F) -> F::Output {
    bongos_git::run_blocking(future)
}

impl HealContext {
    /// The wiring of this process, made on first use.
    pub fn global(cx: &mut App) -> Arc<HealContext> {
        if let Some(global) = cx.try_global::<HealContextGlobal>() {
            return global.0.clone();
        }
        let context = Arc::new(HealContext {
            projects: Published::default(),
            settings: Published::default(),
            book: Mutex::new(HealBook::default()),
            queue: MainQueue::new(cx),
            hub: HealHubGlobal::get(cx),
            desktop: Arc::new(SystemDesktop::new(cx)),
        });
        cx.set_global(HealContextGlobal(context.clone()));
        context
    }

    fn book(&self) -> MutexGuard<'_, HealBook> {
        lock(&self.book)
    }

    /// The projects as the main thread last published them.
    pub(crate) fn projects(&self) -> Arc<ProjectsSnapshot> {
        self.projects.load()
    }

    /// The settings as the main thread last published them.
    pub(crate) fn settings(&self) -> Arc<SettingsSnapshot> {
        self.settings.load()
    }

    pub fn repo(&self, project: &str) -> Option<ProjectRepo> {
        self.projects().repos.get(project).cloned()
    }

    pub(crate) fn engine(&self) -> Option<WorkflowEngine> {
        self.projects().engine.clone()
    }

    pub(crate) fn supervision_on(&self) -> bool {
        self.settings().supervision_on
    }

    pub(crate) fn queue(&self) -> &MainQueue {
        &self.queue
    }

    pub(crate) fn desktop(&self) -> &Arc<SystemDesktop> {
        &self.desktop
    }

    /// What a roll coordinator is built over, read of this wiring.
    pub(crate) fn roll_inputs(self: &Arc<Self>) -> RollInputs {
        let (repo, enabled, settings, engine, root) = (
            self.clone(),
            self.clone(),
            self.clone(),
            self.clone(),
            self.clone(),
        );
        let ports = Arc::new(HealPorts::new(self.clone()));
        RollInputs {
            project: ports.clone(),
            engine_port: ports,
            repo: Arc::new(move |project| repo.repo(project)),
            enabled: Arc::new(move || enabled.supervision_on()),
            settings: Arc::new(move || settings.roll_settings()),
            engine: Arc::new(move || engine.engine()),
            inbox_root: Arc::new(move || root.inbox_root()),
            runs: self.runs(),
            rerun: Arc::new(QueuedRerun(self.clone())),
            queue: self.queue.clone(),
        }
    }

    /// `supervision.roll` as the main thread last read it, or its defaults.
    pub(crate) fn roll_settings(&self) -> crate::supervision_settings::RollSettings {
        self.settings()
            .roll
            .clone()
            .unwrap_or(crate::supervision_settings::RollSettings {
                canary_jobs: 1,
                automatic: true,
            })
    }

    /// The inbox's root as the main thread last read it, while the inbox is on.
    pub(crate) fn inbox_root(&self) -> Option<PathBuf> {
        self.projects().inbox_root.clone()
    }

    /// Says whether this process is a window (its own client) or an engine host.
    pub fn set_window(&self, window: bool) {
        self.book().window = window;
    }

    pub(crate) fn runs(self: &Arc<Self>) -> Arc<dyn RunFactsSource> {
        let runs = self.book().runs.clone();
        match runs {
            Some(runs) => runs,
            None => Arc::new(EngineRunFacts(self.clone())),
        }
    }

    fn starts(&self) -> Arc<dyn RunStarts> {
        self.book()
            .starts
            .clone()
            .unwrap_or_else(|| Arc::new(EngineStarts))
    }

    /// The heal run started for heal `heal_id` here, if any.
    pub fn heal_run(&self, heal_id: &str) -> Option<String> {
        self.book().heal_runs.get(heal_id).cloned()
    }

    /// Reads again what the seams need of the app, and publishes it whole. Main thread only.
    pub fn refresh(&self, cx: &mut App) {
        self.book().executor = Some(cx.background_executor().clone());
        let repos: BTreeMap<String, ProjectRepo> = OpenProjectRepos::listed(cx)
            .into_iter()
            .map(|loaded| loaded.repo().clone())
            .filter(|repo| repo.state().and_then(|state| state.writer()).is_some())
            .map(|repo| (repo.location().id.clone(), repo))
            .collect();
        let settings = SupervisionSettings::try_get(cx).cloned();
        let routing_on = bongos_unattended::is_enabled(cx);
        let routing: BTreeMap<String, Option<RoutingTable>> = repos
            .iter()
            .map(|(id, repo)| {
                let table = routing_on
                    .then(|| bongos_unattended::routing::RoutingTables::current(repo, cx).table)
                    .flatten()
                    .map(|table| (*table).clone());
                (id.clone(), table)
            })
            .collect();
        let routing_path =
            bongos_unattended::unattended_settings::UnattendedRunsSettings::try_get(cx)
                .map(|settings| settings.routing.table.clone());
        let unattended = repos
            .keys()
            .map(|id| {
                (
                    id.clone(),
                    bongos_workflow::ProjectUnattended::choice(id, cx),
                )
            })
            .collect();
        let max_fix_rounds = bongos_workflow::WorkflowsSettings::try_get(cx)
            .map(|settings| settings.unattended_rules.max_fix_rounds);
        let engine = cx.try_global::<WorkflowEngine>().cloned();
        let needs = bongos_project_repo::installed_rules(cx).node_key_rule("needs");
        let inbox_root = bongos_unattended::inbox_bridge::inbox_root(cx);
        self.settings
            .publish(settings_snapshot(settings.as_ref(), max_fix_rounds));
        self.projects.publish(ProjectsSnapshot {
            repos,
            engine,
            needs,
            routing,
            routing_path,
            unattended,
            inbox_root,
        });
        self.refresh_budgets(cx);
    }

    /// Builds again the heal budget of each project this process holds the writer of, from its
    /// `[self_healing]` table as last read, on or off: a budget reads its queues (and the remote
    /// authority) again on every call, and is made anew on each refresh so the writer and the
    /// settings it was made with are the current ones. A project whose queues cannot be reached
    /// has none.
    fn refresh_budgets(&self, cx: &mut App) {
        let projects: Vec<String> = self.projects().repos.keys().cloned().collect();
        let mut budgets = BTreeMap::new();
        for project in projects {
            let hosted = bongos_lanes::github_host::last_hosted_settings(&project, cx);
            let unattended_approvals = hosted
                .as_ref()
                .is_some_and(|hosted| hosted.approvals.unattended);
            let settings = hosted.map(|hosted| hosted.self_healing).unwrap_or_default();
            if let Some(budget) = bongos_lanes::github_host::heal_budget(
                &project,
                &settings,
                unattended_approvals,
                cx,
            ) {
                let shared: SharedHealBudget = Arc::new(Mutex::new(budget));
                budgets.insert(project, (settings, shared));
            }
        }
        self.book().budgets = budgets;
    }

    /// The heal budget heals of `project` begin through, while self-healing is on and names a
    /// queue.
    fn budget(&self, project: &str) -> Option<SharedHealBudget> {
        self.book()
            .budgets
            .get(project)
            .filter(|(settings, _)| settings.enabled && settings.queue.is_some())
            .map(|(_, budget)| budget.clone())
    }

    /// The heal budget the claims of `project`'s heals end through, self-healing on or off.
    fn claims(&self, project: &str) -> Option<SharedHealBudget> {
        self.book()
            .budgets
            .get(project)
            .map(|(_, budget)| budget.clone())
    }

    /// The ledger of `repo` over `writer`: under the remote authority opened for the project, its
    /// rows also go to this engine's ledger ref. Before the main thread was read once, a ledger
    /// that writes the project's own rows only.
    fn ledger(
        &self,
        repo: &ProjectRepo,
        writer: Arc<bongos_project_repo::StateWriter>,
    ) -> bongos_unattended::Ledger {
        let executor = self.book().executor.clone();
        match executor {
            Some(executor) => bongos_unattended::ledger_for_repo(repo, writer, &executor),
            None => bongos_unattended::Ledger::new(writer),
        }
    }

    fn stalls_of(&self, project: &str) -> Arc<QueuedStallStops> {
        self.book()
            .stalls
            .entry(project.to_string())
            .or_default()
            .clone()
    }

    /// The coordinator of `project`, built over its repository; `None` when this process does not
    /// hold its writer.
    pub fn build_coordinator(self: &Arc<Self>, project: &str) -> Option<Arc<Coordinator>> {
        let repo = self.repo(project)?;
        let writer = repo.state()?.writer()?.clone();
        let store: Arc<dyn HealStore> = Arc::new(StateWriterHealStore(writer.clone()));
        let runs = self.runs();
        let bounds: Arc<dyn HealBoundsSource> = Arc::new(DefinitionBounds(self.clone()));
        let engine = Arc::new(QueuedEngine(self.clone()));
        let copies = Arc::new(RepoCopies(self.clone()));
        let project_seams = Arc::new(ContextProject(self.clone()));
        let learning = Arc::new(RepoLearning(self.clone()));
        let starter = HealRunStarter::new(HealRunSeams {
            engine: engine.clone(),
            copies: copies.clone(),
            routing: project_seams.clone(),
            project: project_seams,
            failures: Arc::new(EngineFailures(self.clone())),
            briefs: Arc::new(StoreBriefs {
                context: self.clone(),
                store: store.clone(),
            }),
            bounds: bounds.clone(),
        })
        .with_learning(learning.clone());
        let context = self.clone();
        // A heal notice reaches the alert rows, `notices.md`, the desktop when no window is
        // attached, and the inbox while it is on.
        let notices = NoticeFanout::new(
            &repo.location().state,
            Arc::new(StateWriterStore(writer.clone())),
            Arc::new(ProcessPresence {
                window: self.book().window,
            }),
            self.desktop().clone(),
            Some(context_inbox(self)),
        );
        let seams = CoordinatorSeams {
            runs,
            bounds,
            project: Arc::new(HealPorts::new(self.clone())),
            inbox: Arc::new(notices),
            start: Arc::new(QueuedHealStart {
                starter,
                context: self.clone(),
            }),
            stalls: self.stalls_of(project),
            jobs: Arc::new(self.ledger(&repo, writer)),
            #[cfg(test)]
            definitions: Arc::new(NoDefinitionEdit),
            engine,
            copies,
            landing: Arc::new(RepoLanding(self.clone())),
            roll: Arc::new(HubRoll(self.clone())),
            rerun: Arc::new(QueuedRerun(self.clone())),
            budgets: Arc::new(ContextBudgets(self.clone())),
            enabled: Arc::new(move || context.supervision_on()),
        };
        let coordinator = Coordinator::new(
            project,
            store,
            seams,
            crate::watch::supervision_participant::system_clock(),
        )
        .with_learning(learning)
        .with_recovery(Arc::new(RepoRecovery(self.clone())))
        .with_overrun(self.overrun_seams());
        Some(Arc::new(coordinator))
    }

    /// The overrun seams: tries stopped through the engine on the main thread, the overrun tests
    /// judged on the project's last watch snapshot, and at most one stop per watch interval.
    fn overrun_seams(self: &Arc<Self>) -> OverrunSeams {
        let interval = self.clone();
        OverrunSeams {
            stops: Arc::new(EngineOverrunStops(self.clone())),
            firing: Arc::new(SnapshotOverrunFiring(self.clone())),
            interval_ms: Arc::new(move || {
                interval
                    .settings()
                    .watch_interval
                    .map_or(60_000, |interval| interval.as_millis() as i64)
            }),
        }
    }

    /// Makes the coordinators of the held projects not made yet, recovers what a restart left
    /// (working copies, landings), and hears the projects' landing events. Main thread only.
    fn start_projects(self: &Arc<Self>, cx: &mut App) {
        let projects: Vec<String> = self.projects().repos.keys().cloned().collect();
        for project in projects {
            self.hear_landings(&project, cx);
            if !self.supervision_on() {
                continue;
            }
            if let Some(starter) = RollStarter::global(cx) {
                (starter.start)(&self.roll_inputs(), &project, cx);
            }
            if !self.book().recovered.insert(project.clone()) {
                continue;
            }
            let hub = self.hub.clone();
            cx.background_spawn(async move {
                let Some(coordinator) = hub.coordinator_of::<Coordinator>(&project) else {
                    return;
                };
                if let Err(error) = coordinator.started() {
                    log::error!("supervision: recovering the heals of {project}: {error}");
                }
                if let Err(error) = coordinator.resume_landings() {
                    log::error!("supervision: resuming the landings of {project}: {error}");
                }
            })
            .detach();
        }
    }

    /// Sweeps, off the main thread, the fix-queue claims of each started project whose sweep has
    /// not done its work yet: its fix queue was not ready when it started (the hosted settings or
    /// the queue book not read yet), or a claim end failed since. A no-op for the others.
    fn sweep_due_claims(self: &Arc<Self>, cx: &mut App) {
        if !self.supervision_on() {
            return;
        }
        let projects: Vec<String> = self.book().recovered.iter().cloned().collect();
        if projects.is_empty() {
            return;
        }
        let hub = self.hub.clone();
        // Only when a sweep is due at all: an idle timer neither spawns nor backs off.
        let due = projects.iter().any(|project| {
            hub.coordinator_of::<Coordinator>(project)
                .is_some_and(|coordinator| !coordinator.claims_swept())
        });
        if !due || !self.book().sweep.begin() {
            return;
        }
        let context = self.clone();
        cx.background_spawn(async move {
            let mut done = true;
            for project in projects {
                let Some(coordinator) = hub.coordinator_of::<Coordinator>(&project) else {
                    continue;
                };
                if let Some(Err(error)) = coordinator.sweep_claims_due() {
                    log::error!("supervision: sweeping the fix-queue claims of {project}: {error}");
                }
                done &= coordinator.claims_swept();
            }
            context.book().sweep.finish(done);
        })
        .detach();
    }

    fn hear_landings(self: &Arc<Self>, project: &str, cx: &mut App) {
        let Some(repo) = self.repo(project) else {
            return;
        };
        if !self.book().hearing.insert(project.to_string()) {
            return;
        }
        let mut events = repo.landing_events();
        let hub = self.hub.clone();
        let context = self.clone();
        let project = project.to_string();
        cx.spawn(async move |cx| {
            while let Some((change_id, event)) = events.next().await {
                if !context.supervision_on() {
                    continue;
                }
                let hub = hub.clone();
                let project = project.clone();
                cx.background_spawn(async move {
                    let Some(coordinator) = hub.coordinator_of::<Coordinator>(&project) else {
                        return;
                    };
                    if let Err(error) = coordinator.on_landing_event(&change_id, &event) {
                        log::error!(
                            "supervision: the landing event of {change_id} in {project}: {error}"
                        );
                    }
                })
                .await;
            }
        })
        .detach();
    }

    /// What a run event tells the coordinator of the run's project. Main thread only.
    fn run_changed(self: &Arc<Self>, run: &str, status: RunStatus, cx: &mut App) {
        self.refresh(cx);
        self.start_projects(cx);
        if !self.supervision_on() {
            return;
        }
        let Some(engine) = self.engine() else {
            return;
        };
        let Some(project) = engine.run_project_id(run) else {
            return;
        };
        if status == RunStatus::Running && self.book().estimated.insert(run.to_string()) {
            self.write_estimate(&engine, &project, run, cx);
        }
        let (heal_id, triage) = {
            let lifecycle = engine.lifecycle();
            let Some(record) = lifecycle.record(run) else {
                return;
            };
            let heal_id = heal_id_of(record);
            let triage = heal_id
                .as_ref()
                .and_then(|_| lifecycle.state(run))
                .and_then(|state| triage_text(&state));
            (heal_id, triage)
        };
        if let Some(heal_id) = &heal_id {
            self.book()
                .heal_runs
                .entry(heal_id.clone())
                .or_insert_with(|| run.to_string());
        }
        let triage = triage.filter(|_| self.book().triaged.insert(run.to_string()));
        let tries = match &heal_id {
            Some(_) => self.new_try_ends(&engine, &project, run),
            None => Vec::new(),
        };
        let hub = self.hub.clone();
        let run = run.to_string();
        cx.background_spawn(async move {
            let Some(coordinator) = hub.coordinator_of::<Coordinator>(&project) else {
                return;
            };
            let result = match heal_id {
                Some(heal_id) => {
                    let mut result = Ok(());
                    tell_try_ends(&coordinator, &project, &heal_id, &tries);
                    if let Some(text) = triage {
                        result = coordinator.triage_done(&heal_id, &run, &text).map(|_| ());
                    }
                    let ended = !status.is_active() || status == RunStatus::Failed;
                    if result.is_ok() && ended {
                        result = coordinator
                            .heal_run_ended(&heal_id, &run)
                            .map(|_| ())
                            .map_err(String::from);
                    }
                    result
                }
                None => match status {
                    RunStatus::Succeeded => coordinator.run_succeeded(&run).map(|_| ()),
                    RunStatus::Cancelled => coordinator.run_cancelled(&run).map(|_| ()),
                    _ => Ok(()),
                },
            };
            if let Err(error) = result {
                log::error!("supervision: the heal coordinator of {project} on {run}: {error}");
            }
        })
        .detach();
    }

    /// One look of the timer: reads the app again, applies the queued stall stops and ends the
    /// heals past their wall time. Main thread only.
    fn tick(self: &Arc<Self>, cx: &mut App) {
        self.refresh(cx);
        self.start_projects(cx);
        crate::test_mode::refresh(cx);
        if !self.supervision_on() {
            return;
        }
        self.sweep_due_claims(cx);
        // A project opened since the last look gets its alert toasts in a window.
        if self.book().window {
            crate::router::toast_wiring::attach_open_projects(cx);
        }
        let mut tries: Vec<(String, String, Vec<TryEnd>)> = Vec::new();
        if let Some(engine) = self.engine() {
            let stalls: Vec<Arc<QueuedStallStops>> = self.book().stalls.values().cloned().collect();
            for stops in stalls {
                stops.apply(&engine, cx);
            }
            // A run event comes when a run's status changes; the tries of a heal run that ends
            // between two of them are read here.
            let heal_runs: Vec<(String, String)> = self
                .book()
                .heal_runs
                .iter()
                .map(|(heal_id, run)| (heal_id.clone(), run.clone()))
                .collect();
            for (heal_id, run) in heal_runs {
                let Some(project) = engine.run_project_id(&run) else {
                    continue;
                };
                let ended = self.new_try_ends(&engine, &project, &run);
                if !ended.is_empty() {
                    tries.push((project, heal_id, ended));
                }
            }
        }
        let projects: Vec<String> = self.projects().repos.keys().cloned().collect();
        let hub = self.hub.clone();
        cx.background_spawn(async move {
            let now = crate::watch::supervision_participant::system_clock()();
            for (project, heal_id, ended) in &tries {
                if let Some(coordinator) = hub.coordinator_of::<Coordinator>(project) {
                    tell_try_ends(&coordinator, project, heal_id, ended);
                }
            }
            for project in projects {
                let Some(coordinator) = hub.coordinator_of::<Coordinator>(&project) else {
                    continue;
                };
                match coordinator.next_deadline() {
                    Ok(Some(deadline)) if deadline <= now => {
                        if let Err(error) = coordinator.wall_time_pass() {
                            log::error!(
                                "supervision: the wall time of the heals of {project}: {error}"
                            );
                        }
                    }
                    Ok(_) => {}
                    Err(error) => {
                        log::error!("supervision: the heal deadlines of {project}: {error}")
                    }
                }
            }
        })
        .detach();
    }

    /// Writes the estimate of `run` of `project`, which started, unless it has one already (a
    /// restart sees the start again). The ledger's history is read off the main thread.
    fn write_estimate(
        self: &Arc<Self>,
        engine: &WorkflowEngine,
        project: &str,
        run: &str,
        cx: &mut App,
    ) {
        let Some(record) = engine.lifecycle().record(run).cloned() else {
            return;
        };
        let Some((repo, writer)) = self.repo(project).and_then(|repo| {
            let writer = repo.state()?.writer().cloned()?;
            Some((repo, writer))
        }) else {
            return;
        };
        let store: Arc<dyn HealStore> = Arc::new(StateWriterHealStore(writer.clone()));
        let params = self.clone();
        let enabled = self.clone();
        let estimates = EstimateWriter::new(
            store.clone(),
            Arc::new(bongos_unattended::ledger_for_repo(
                &repo,
                writer,
                cx.background_executor(),
            )),
            Arc::new(move || params.settings().estimate_params.unwrap_or_default()),
            crate::watch::supervision_participant::system_clock(),
            Arc::new(move || enabled.supervision_on()),
        );
        let run = run.to_string();
        cx.background_spawn(async move {
            let key = bongos_supervision_model::estimate::estimate_key(&run);
            let written = store
                .scan(crate::router::router_store::SUPERVISION_NAMESPACE, &key)
                .is_ok_and(|rows| rows.iter().any(|(found, _)| *found == key));
            if written {
                return;
            }
            let lane = record.lane.as_ref().map(|lane| lane.id.as_str());
            if let Err(error) = estimates.on_start(&run, &record.workflow, lane) {
                log::error!("supervision: writing the estimate of {run}: {error}");
            }
        })
        .detach();
    }

    /// The agent tries of heal run `run` of `project` that ended since the last look, each once.
    fn new_try_ends(&self, engine: &WorkflowEngine, project: &str, run: &str) -> Vec<TryEnd> {
        let lifecycle = engine.lifecycle();
        let (Some(record), Some(state)) = (lifecycle.record(run), lifecycle.state(run)) else {
            return Vec::new();
        };
        let attempt = lifecycle.current_attempt_dir(run);
        let routing = self.projects().routing.get(project).cloned().flatten();
        let continues = RunStatus::of(&state).is_active();
        let mut book = self.book();
        try_ends(
            run,
            &state,
            record,
            attempt.as_deref(),
            routing.as_ref(),
            continues,
            &mut book.tries_seen,
        )
    }

    /// How long the timer sleeps: the watch interval, at most [`TIMER_MAX`].
    fn timer_interval(&self) -> Duration {
        self.settings()
            .watch_interval
            .unwrap_or(TIMER_MAX)
            .min(TIMER_MAX)
            .max(Duration::from_secs(1))
    }
}

/// The app layer of the bounds: the `supervision.heal` settings.
pub(crate) fn app_heal(heal: &crate::supervision_settings::HealSettings) -> AppHeal {
    AppHeal {
        bounds: HealBounds {
            enabled: Some(heal.enabled),
            max_per_job: Some(heal.max_per_job),
            same_key_limit: Some(heal.same_key_limit),
            fix_rounds: Some(heal.fix_rounds),
            timeout_minutes: Some(heal.timeout_minutes),
            rerun: Some(heal.rerun),
            review_rounds: Some(heal.review.rounds),
            review_tier: Some(heal.review.tier.clone()),
        },
        limits: HealLimits {
            context_limit_percent: Some(heal.context_limit_percent),
            notes_path: Some(heal.notes_path.clone()),
            notes_max_lines: Some(heal.notes_max_lines),
            recurrence_runs: Some(heal.recurrence_runs),
            recurrence_days: Some(heal.recurrence_days),
            triage_tier: Some(heal.triage_tier.clone()),
            fix_tier: Some(heal.fix_tier.clone()),
            overrun_cancel: Some(heal.overrun_cancel),
        },
    }
}

/// The heal a run of the `heal` workflow started by the healer works for: the name of the working
/// copy it runs in.
pub(crate) fn heal_id_of(record: &RunToml) -> Option<String> {
    if record.workflow != HEAL_WORKFLOW || record.started_by != StartedBy::Healer {
        return None;
    }
    match &record.tree {
        Some(RunTreeRecord::Existing { path }) => {
            Some(path.file_name()?.to_string_lossy().into_owned())
        }
        _ => None,
    }
}

/// The agent tries of heal run `run` that finished and are not in `seen` yet (they are added):
/// each with its stream from the attempt folder, its tokens, its tier's `context_tokens` from
/// `routing`, and the `notes_so_far` and `summary` of its result. A try counts as an agent's when
/// its runner reported tokens or a session. `continues`: the run goes on to another step.
pub(crate) fn try_ends(
    run: &str,
    state: &RunState,
    record: &RunToml,
    attempt: Option<&Path>,
    routing: Option<&RoutingTable>,
    continues: bool,
    seen: &mut BTreeSet<String>,
) -> Vec<TryEnd> {
    state
        .finished
        .iter()
        .filter(|finished| finished.tokens.is_some() || finished.session_id.is_some())
        .filter(|finished| seen.insert(format!("{run} {} {}", finished.key, finished.try_number)))
        .map(|finished| {
            let stream = attempt
                .map(|dir| {
                    bongos_workflow::run_view::try_dir(dir, &finished.key, finished.try_number)
                        .join(bongos_workflow::runner_claude::STREAM_FILE)
                })
                .and_then(|path| std::fs::read_to_string(path).ok())
                .map(|text| text.lines().map(str::to_string).collect())
                .unwrap_or_default();
            let tier = record
                .node_tiers
                .iter()
                .find(|tier| tier.node == finished.key.node)
                .map(|tier| tier.tier.as_str());
            let field = |name: &str| {
                finished
                    .result
                    .as_ref()?
                    .get(name)?
                    .as_str()
                    .map(str::to_string)
            };
            TryEnd {
                node: finished.key.node.clone(),
                stream,
                tokens: finished.tokens,
                context_tokens: tier.and_then(|tier| routing?.context_tokens_for(tier)),
                notes_so_far: field("notes_so_far"),
                summary: field("summary").unwrap_or_default(),
                continues,
            }
        })
        .collect()
}

/// Tells the coordinator of `project` each agent try of heal `heal_id` that ended.
fn tell_try_ends(coordinator: &Coordinator, project: &str, heal_id: &str, tries: &[TryEnd]) {
    for end in tries {
        match coordinator.agent_try_ended(heal_id, end) {
            Ok(Some(hand_off)) => log::info!(
                "supervision: {heal_id} of {project} handed to healer generation {} at {}% of its context",
                hand_off.generation,
                hand_off.percent
            ),
            Ok(None) => {}
            Err(error) => {
                log::error!(
                    "supervision: the {} try of {heal_id} in {project}: {error}",
                    end.node
                )
            }
        }
    }
}

/// The final text of the triage node of a heal run, once it finished.
pub(crate) fn triage_text(state: &RunState) -> Option<String> {
    let finished = state
        .finished
        .iter()
        .rev()
        .find(|node| node.key.node == TRIAGE_NODE && node.succeeded())?;
    Some(match finished.result.as_ref()? {
        serde_json::Value::String(text) => text.clone(),
        value => ["text", "final", "output"]
            .iter()
            .find_map(|field| value.get(field)?.as_str().map(str::to_string))
            .unwrap_or_else(|| value.to_string()),
    })
}

/// The verified commit of `repo` (or the creation commit before one).
fn shown_commit(repo: &ProjectRepo) -> Result<String, HealError> {
    Ok(block_on(repo.shown_commit()).map(|commit| commit.0)?)
}

fn git(repo: &ProjectRepo, dir: &Path, args: &[&str]) -> Result<String, HealError> {
    let output = block_on(repo.git().run_raw(dir, args))?;
    Ok(String::from_utf8_lossy(&output).into_owned())
}

/// The file `relative` of the definitions at `commit`; `None` when it has none.
fn definition_at(repo: &ProjectRepo, commit: &str, relative: &str) -> Option<String> {
    git(
        repo,
        &repo.location().repository,
        &["show", &format!("{commit}:{DEFINITIONS_DIR}/{relative}")],
    )
    .ok()
}

/// Every file of the definitions at `commit`, by path relative to `definitions/`.
fn definitions_at(repo: &ProjectRepo, commit: &str) -> FileSet {
    let listing = git(
        repo,
        &repo.location().repository,
        &[
            "ls-tree",
            "-r",
            "--name-only",
            commit,
            "--",
            DEFINITIONS_DIR,
        ],
    )
    .unwrap_or_default();
    let prefix = format!("{DEFINITIONS_DIR}/");
    FileSet::new(listing.lines().filter_map(|path| {
        let relative = path.strip_prefix(&prefix)?;
        Some((relative.to_string(), definition_at(repo, commit, relative)?))
    }))
}

/// The files of the working copy `copy`'s definitions.
fn definitions_in(copy: &Path) -> FileSet {
    crate::heal::heal_promote_engine::read_tree(&copy.join(DEFINITIONS_DIR))
}

/// How each changed path differs between `master` and `change`.
fn file_changes(master: &FileSet, change: &FileSet) -> Vec<(String, FileChange)> {
    changed_paths(master, change)
        .into_iter()
        .map(|path| {
            let kind = match (master.get(path), change.get(path)) {
                (None, _) => FileChange::Added,
                (_, None) => FileChange::Removed,
                _ => FileChange::Modified,
            };
            (path.to_string(), kind)
        })
        .collect()
}

/// The heal budgets the main thread last built.
struct ContextBudgets(Arc<HealContext>);

impl HealBudgets for ContextBudgets {
    fn budget(&self, project: &str) -> Option<SharedHealBudget> {
        self.0.budget(project)
    }

    fn claims(&self, project: &str) -> Option<SharedHealBudget> {
        self.0.claims(project)
    }
}

/// Run facts read from the engine's records.
pub(crate) struct EngineRunFacts(pub Arc<HealContext>);

impl RunFactsSource for EngineRunFacts {
    fn facts(&self, project: &str, run_id: &str) -> Option<RunFacts> {
        let engine = self.0.engine()?;
        if engine.run_project_id(run_id).as_deref() != Some(project) {
            return None;
        }
        let lifecycle = engine.lifecycle();
        let record = lifecycle.record(run_id)?;
        let state = lifecycle.state(run_id)?;
        Some(facts_of(run_id, record, &state))
    }
}

/// The coordinator's facts of run `run_id`, from its record and replayed state.
pub(crate) fn facts_of(run_id: &str, record: &RunToml, state: &RunState) -> RunFacts {
    let status = RunStatus::of(state);
    let failure = match &state.ended {
        Some((EndState::Failed, Some(failure))) => Some(failure.clone()),
        _ => None,
    };
    let waits_on = match state.attention() {
        Some(bongos_workflow_model::record::Attention::WaitingOnWork(target)) => Some(target),
        _ => None,
    };
    RunFacts {
        workflow: record.workflow.clone(),
        job: run_id.to_string(),
        healer_started: record.started_by == StartedBy::Healer,
        test_mode: record.is_test_mode(),
        prerequisite_only: failure.is_none() && waits_on.is_some(),
        failure_key: failure.as_ref().map(|failure| failure.key.clone()),
        failure_class: failure.as_ref().map(|failure| failure.class),
        waits_on,
        lane: record.lane.as_ref().map(|lane| lane.id.clone()),
        status: Some(status),
        task: match &record.subject {
            RunSubject::Task { id } => Some(id.clone()),
            _ => None,
        },
        progress_at: None,
        definition_commit: record
            .attempts
            .last()
            .and_then(|attempt| attempt.definition_commit.clone()),
    }
}

/// The effective bounds: the workflow definition's `[heal]` (the project's definitions at the
/// verified commit, else the shipped or user-level definition), then the `supervision.heal`
/// settings.
struct DefinitionBounds(Arc<HealContext>);

/// What a project's definitions and `project.toml` declare of healing at one commit.
#[derive(Clone, Default)]
struct ProjectDecls {
    workflows: BTreeMap<String, Option<HealDecl>>,
    project: ProjectHeal,
}

impl DefinitionBounds {
    /// The project's declarations at its verified commit, read once per commit.
    fn project_decls(&self, project: &str) -> Option<ProjectDecls> {
        let repo = self.0.repo(project)?;
        let commit = shown_commit(&repo).ok()?;
        let cached = self
            .0
            .book()
            .decls
            .get(project)
            .filter(|(at, _)| *at == commit)
            .map(|(_, decls)| decls.clone());
        if cached.is_some() {
            return cached;
        }
        let source = crate::supervision_source::StoreSupervision::new(repo);
        let decls = ProjectDecls {
            workflows: source.project_workflow_decls().into_iter().collect(),
            project: source.project_heal(),
        };
        self.0
            .book()
            .decls
            .insert(project.to_string(), (commit, decls.clone()));
        Some(decls)
    }

    fn decl(&self, decls: Option<&ProjectDecls>, workflow: &str) -> Option<HealDecl> {
        if let Some(decl) = decls.and_then(|decls| decls.workflows.get(workflow)) {
            return decl.clone();
        }
        let dirs = bongos_workflow::landing::resolver_dirs()?;
        let (_, dir) = crate::heal::heal_promote_engine::origin_of(workflow, &dirs)?;
        let text = std::fs::read_to_string(dir.join("workflow.toml")).ok()?;
        bongos_workflow_model::definition::parse(&text).ok()?.heal
    }
}

impl HealBoundsSource for DefinitionBounds {
    fn effective(&self, project: &str, workflow: &str) -> EffectiveHeal {
        let app = self.0.settings().app_heal.clone();
        let decls = self.project_decls(project);
        let decl = self.decl(decls.as_ref(), workflow);
        let project_layer = decls.map(|decls| decls.project).unwrap_or_default();
        bounds::effective(decl.as_ref(), workflow, &project_layer, &app)
    }
}

/// The engine's acts, queued to the main thread; reads are taken here.
struct QueuedEngine(Arc<HealContext>);

fn node_key(key: &str) -> Result<NodeKey, HealError> {
    key.parse::<NodeKey>().map_err(|_| HealError::NotANodeKey {
        key: key.to_string(),
    })
}

impl HealEngine for QueuedEngine {
    fn start(&self, _project: &str, request: StartRequest) -> Result<String, String> {
        let starts = self.0.starts();
        self.0.queue.run(move |cx| {
            if let Err(error) = starts.start(request, cx) {
                log::error!("supervision: starting a heal run: {error}");
            }
        });
        Ok(String::new())
    }

    fn cancel(&self, _project: &str, run: &str, reason: &str) -> Result<(), String> {
        let run = run.to_string();
        let reason = reason.to_string();
        self.0.queue.run(move |cx| {
            let Some(engine) = cx.try_global::<WorkflowEngine>().cloned() else {
                return;
            };
            if let Err(refusal) = engine.cancel(&run, cx) {
                log::info!("supervision: heal run {run} not cancelled ({reason}): {refusal}");
            }
        });
        Ok(())
    }

    fn retry(
        &self,
        _project: &str,
        run: &str,
        key: &str,
        _fresh_session: bool,
    ) -> Result<(), String> {
        let key = node_key(key)?;
        let run = run.to_string();
        self.0.queue.run(move |cx| {
            let Some(engine) = cx.try_global::<WorkflowEngine>().cloned() else {
                return;
            };
            if let Err(refusal) = engine.retry(&run, Some(key), false, cx) {
                log::error!("supervision: retrying {run} after triage: {refusal}");
            }
        });
        Ok(())
    }

    fn revise(&self, _project: &str, run: &str, key: &str, comment: &str) -> Result<(), String> {
        let key = node_key(key)?;
        let run = run.to_string();
        let comment = comment.to_string();
        self.0.queue.run(move |cx| {
            let Some(engine) = cx.try_global::<WorkflowEngine>().cloned() else {
                return;
            };
            if let Err(refusal) = engine.revise(&run, &key, comment, cx) {
                log::error!("supervision: revising {run} after triage: {refusal}");
            }
        });
        Ok(())
    }

    fn cost_usd(&self, _project: &str, run: &str) -> f64 {
        self.0
            .engine()
            .and_then(|engine| engine.lifecycle().state(run))
            .map_or(0.0, |state| state.cost_usd)
    }
}

/// Stops an overrun try through the engine, on the main thread. A run that is gone or ended, or a
/// key that names no node, is refused here; a refusal the engine gives later is logged.
struct EngineOverrunStops(Arc<HealContext>);

impl OverrunStops for EngineOverrunStops {
    fn stop_overrun(
        &self,
        _project: &str,
        run_id: &str,
        node_key_text: &str,
        stop: bongos_workflow_model::StopOptions,
    ) -> Result<(), HealError> {
        let key = node_key(node_key_text)?;
        let engine = self.0.engine().ok_or(HealError::NoEngine)?;
        match engine.lifecycle().status(run_id) {
            Some(status) if status.is_active() => {}
            Some(status) => {
                return Err(HealError::RunNotActive {
                    run: run_id.to_string(),
                    status: status.label().to_string(),
                });
            }
            None => {
                return Err(HealError::NoRunToStop {
                    run: run_id.to_string(),
                });
            }
        }
        let run = run_id.to_string();
        self.0.queue.run(move |cx| {
            let Some(engine) = cx.try_global::<WorkflowEngine>().cloned() else {
                return;
            };
            if let Err(refusal) = engine.stop_try(&run, &key, FailureReason::Overrun, stop, cx) {
                log::info!("supervision: the overrun try of {run} was not stopped: {refusal:?}");
            }
        });
        Ok(())
    }
}

/// Whether an overrun line still fires: the overrun tests over the project's last watch
/// snapshot, with the `supervision.watch` thresholds, now.
struct SnapshotOverrunFiring(Arc<HealContext>);

impl OverrunFiring for SnapshotOverrunFiring {
    fn fires(&self, project: &str, run_id: &str, key: &str) -> bool {
        let Some(repo) = self.0.repo(project) else {
            return false;
        };
        let Some(thresholds) = self.0.settings().thresholds.clone() else {
            return false;
        };
        let paths = crate::watch::watcher_host::HostPaths::new(&repo.location().state);
        let Some(snapshot) = std::fs::read_to_string(paths.snapshot())
            .ok()
            .and_then(|text| Snapshot::from_json(&text).ok())
        else {
            return false;
        };
        let now = crate::watch::supervision_participant::system_clock()();
        overrun_fires(&snapshot, &thresholds, now, run_id, key)
    }
}

/// Whether the overrun line `key` of `run_id` fires on `snapshot` at `now`.
pub(crate) fn overrun_fires(
    snapshot: &Snapshot,
    thresholds: &bongos_supervision_model::pass::Thresholds,
    now: bongos_supervision_model::snapshot::Timestamp,
    run_id: &str,
    key: &str,
) -> bool {
    bongos_supervision_model::overrun::entries(snapshot, thresholds, now)
        .iter()
        .any(|entry| entry.run == run_id && entry.key == key)
}

/// Starts the `heal` workflow: the request (and its working copy) is made here, the run is
/// started on the main thread, and a start the engine refuses ends the heal.
struct QueuedHealStart {
    starter: HealRunStarter,
    context: Arc<HealContext>,
}

impl HealStart for QueuedHealStart {
    fn start(&self, project: &str, heal: &ActiveHeal) -> Result<(), HealError> {
        let request = self
            .starter
            .request(project, heal)
            .map_err(HealError::StartRefused)?;
        let context = self.context.clone();
        let project = project.to_string();
        let heal_id = heal.heal_id.clone();
        self.context
            .queue
            .run(move |cx| match context.starts().start(request, cx) {
                Ok(run) => {
                    context.book().heal_runs.insert(heal_id, run);
                }
                Err(error) => {
                    let hub = context.hub.clone();
                    cx.background_spawn(async move {
                        let Some(coordinator) = hub.coordinator_of::<Coordinator>(&project) else {
                            return;
                        };
                        if let Err(error) = coordinator.start_refused(&heal_id, &error) {
                            log::error!("supervision: ending {heal_id} of {project}: {error}");
                        }
                    })
                    .detach();
                }
            });
        Ok(())
    }
}

/// The roll coordinator's answer when the project has one; without one a hand-started run takes
/// master and a lane's job waits for its next job.
struct HubRoll(Arc<HealContext>);

impl HealRoll for HubRoll {
    fn commit_for_rerun(&self, project: &str, lane: Option<&str>) -> RerunCommit {
        if let Some(roll) = self.0.hub.heal_roll(project) {
            return roll.commit_for_rerun(project, lane);
        }
        if lane.is_some() {
            return RerunCommit::Wait(
                "no roll coordinator runs for the project; the lane takes the fix at its next job"
                    .into(),
            );
        }
        match self.0.repo(project).map(|repo| shown_commit(&repo)) {
            Some(Ok(commit)) => RerunCommit::Use(commit),
            Some(Err(error)) => RerunCommit::Wait(error.to_string()),
            None => RerunCommit::Wait(
                HealError::NotOpenHere {
                    project: project.to_string(),
                }
                .to_string(),
            ),
        }
    }

    fn includes(&self, project: &str, commit: &str, landed: &str) -> bool {
        if let Some(roll) = self.0.hub.heal_roll(project) {
            return roll.includes(project, commit, landed);
        }
        let Some(repo) = self.0.repo(project) else {
            return false;
        };
        commit == landed
            || git(
                &repo,
                &repo.location().repository,
                &["merge-base", "--is-ancestor", landed, commit],
            )
            .is_ok()
    }
}

/// The healer's working copies in the project's repository.
pub(crate) struct RepoCopies(pub(crate) Arc<HealContext>);

impl RepoCopies {
    /// [`HealPorts::repo`], said as the writer this process does not hold.
    fn repo(&self, project: &str) -> Result<ProjectRepo, HealError> {
        HealPorts::new(self.0.clone())
            .repo(project)
            .map_err(|_| HealError::NotTheWriter {
                project: project.to_string(),
            })
    }
}

/// A working copy called `name` of `repo`, authored by `author`; its path.
fn create_copy(repo: &ProjectRepo, name: &str, author: &Author) -> Result<PathBuf, HealError> {
    let prefix = repo.land_options().branch_prefix;
    block_on(repo.create_working_copy(name, &prefix, author, chrono::Utc::now()))
        .map(|copy| copy.path)
        .map_err(|error| relayed(format!("making the working copy {name}: {error:#}")))
}

/// Abandons the healer's working copy `name` of `repo`.
fn abandon_copy(repo: &ProjectRepo, name: &str) -> Result<(), HealError> {
    let change =
        healer_change(repo, name).ok_or_else(|| HealError::NoWorkingCopy(name.to_string()))?;
    abandon(repo, &change.change_id)
}

/// Writes `file` into the files of the heal run made for the copy `name` of `repo`.
fn put_run_file(repo: &ProjectRepo, name: &str, file: &str, text: &str) -> Result<(), HealError> {
    let dir = repo.location().files.join(HEAL_RUN_FILES).join(name);
    std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::write(dir.join(file), text))
        .map_err(|error| relayed(format!("writing {file} for {name}: {error}")))
}

/// A seam's text as a [`HealError`] that renders it unchanged.
fn relayed(text: String) -> HealError {
    HealError::Failed(anyhow::anyhow!("{text}"))
}

/// The open (or requested) change of the healer's working copy `name`.
fn healer_change(repo: &ProjectRepo, name: &str) -> Option<bongos_project_repo::ChangeRow> {
    repo.changes(&ChangeFilter {
        author_kind: Some(AuthorKind::Healer),
        ..ChangeFilter::default()
    })
    .ok()?
    .into_iter()
    .find(|row| row.name == name)
}

fn abandon(repo: &ProjectRepo, change_id: &str) -> Result<(), HealError> {
    match block_on(repo.abandon_now(change_id, chrono::Utc::now())) {
        Ok(()) => Ok(()),
        Err(AbandonRefused::Unknown(id)) => Err(HealError::NoWorkingCopy(id)),
        Err(error) => Err(HealError::Abandon(error)),
    }
}

impl HealWorkingCopies for RepoCopies {
    fn create(&self, project: &str, name: &str, author: &Author) -> Result<PathBuf, String> {
        Ok(create_copy(&self.repo(project)?, name, author)?)
    }

    fn abandon(&self, project: &str, name: &str) -> Result<(), String> {
        Ok(abandon_copy(&self.repo(project)?, name)?)
    }

    fn put_run_file(
        &self,
        project: &str,
        name: &str,
        file: &str,
        text: &str,
    ) -> Result<(), String> {
        Ok(put_run_file(&self.repo(project)?, name, file, text)?)
    }
}

/// The project's routing table, runner policy and unattended choice, as the main thread read them.
struct ContextProject(Arc<HealContext>);

impl HealRouting for ContextProject {
    fn table(&self, project: &str) -> Option<RoutingTable> {
        self.0.projects().routing.get(project).cloned().flatten()
    }

    fn runner_enforces_policy(&self, _project: &str, runner: &str) -> bool {
        // No runner declares whether it has a policy hook yet: every named runner is taken to.
        !runner.trim().is_empty()
    }
}

impl HealProject for ContextProject {
    fn unattended(&self, project: &str) -> UnattendedChoice {
        self.0
            .projects()
            .unattended
            .get(project)
            .cloned()
            .unwrap_or(bongos_workflow::ProjectUnattended::FALLBACK)
    }

    fn max_fix_rounds(&self, _project: &str) -> Option<u32> {
        self.0.settings().max_fix_rounds
    }
}

/// The failure of the healed run, from its replayed state.
struct EngineFailures(Arc<HealContext>);

impl HealFailures for EngineFailures {
    fn failure(&self, _project: &str, heal: &ActiveHeal) -> HealFailure {
        let read = self.0.engine().and_then(|engine| {
            let lifecycle = engine.lifecycle();
            let record = lifecycle.record(&heal.run)?.clone();
            let state = lifecycle.state(&heal.run)?;
            Some((record, state))
        });
        let failure = read.as_ref().and_then(|(_, state)| match &state.ended {
            Some((EndState::Failed, Some(failure))) => Some(failure.clone()),
            _ => None,
        });
        let text = match &failure {
            Some(failure) => format!(
                "{}: {}: {}\nkey: {}\nnode: {}",
                failure.class.label(),
                failure.reason.label(),
                failure.detail,
                failure.key,
                failure
                    .node
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_default()
            ),
            None => match &heal.overrun_line {
                Some(line) => format!("overrun: {line}\nkey: {}", heal.key),
                None => format!("key: {}", heal.key),
            },
        };
        let program_node = failure
            .as_ref()
            .is_some_and(|failure| failure.reason == FailureReason::ProgramExitedNonzero);
        let override_from = read
            .as_ref()
            .filter(|(record, _)| record.layer != "project")
            .and_then(|(record, _)| {
                let dirs = bongos_workflow::landing::resolver_dirs()?;
                crate::heal::heal_promote_engine::origin_of(&record.workflow, &dirs)
                    .map(|(_, dir)| dir)
            });
        HealFailure {
            text,
            program_node,
            override_from,
        }
    }
}

/// The brief's facts: the failure record and the paths of the run's evidence, and the heal log
/// rows of the workflow.
struct StoreBriefs {
    context: Arc<HealContext>,
    store: Arc<dyn HealStore>,
}

impl HealBriefs for StoreBriefs {
    fn input(&self, _project: &str, heal: &ActiveHeal) -> BriefInput {
        let mut input = BriefInput::default();
        if let Some(engine) = self.context.engine() {
            let lifecycle = engine.lifecycle();
            if let Some((EndState::Failed, Some(failure))) =
                lifecycle.state(&heal.run).and_then(|state| state.ended)
            {
                input.failure = BriefFailure {
                    class: failure.class.label().to_string(),
                    reason: failure.reason.label().to_string(),
                    key: failure.key.clone(),
                    detail: failure.detail.clone(),
                    node: failure
                        .node
                        .as_ref()
                        .map(ToString::to_string)
                        .unwrap_or_default(),
                };
            }
            if let Some(dir) = lifecycle.current_attempt_dir(&heal.run) {
                input.evidence = BriefEvidence {
                    stream: dir.join("stream.jsonl").to_string_lossy().into_owned(),
                    policy: dir.join("policy.jsonl").to_string_lossy().into_owned(),
                };
            }
        }
        if input.failure.key.is_empty() {
            input.failure.key = heal.key.clone();
        }
        let mut rows: Vec<(u64, HealLogRow)> = self
            .store
            .scan(HEAL_NAMESPACE, LOG_PREFIX)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(key, value)| {
                let n = key.rsplit('/').next()?.parse::<u64>().ok()?;
                let row = HealLogRow::from_json(json_of(&value)?).ok()?;
                (row.workflow == heal.workflow).then_some((n, row))
            })
            .collect();
        rows.sort_by_key(|(n, _)| *n);
        input.log_rows = rows.into_iter().map(|(_, row)| row).collect();
        input
    }
}

/// Notes on master, and the notes attached to a failed run.
struct RepoLearning(Arc<HealContext>);

/// The file in a run's attempt folder the notes filed for its failure are appended to.
pub(crate) const FAILURE_NOTES_FILE: &str = "heal-notes.md";

impl HealLearning for RepoLearning {
    fn master_notes(&self, project: &str, path: &str) -> Result<Option<String>, String> {
        Ok(HealPorts::new(self.0.clone()).master_notes(project, path)?)
    }

    fn attach_to_failure(&self, _project: &str, run: &str, text: &str) -> Result<(), String> {
        let dir = self
            .0
            .engine()
            .and_then(|engine| engine.lifecycle().current_attempt_dir(run))
            .ok_or_else(|| format!("run {run} has no attempt folder here"))?;
        use std::io::Write as _;
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join(FAILURE_NOTES_FILE))
            .and_then(|mut file| writeln!(file, "{text}"))
            .map_err(|error| format!("attaching the notes to {run}: {error}"))
    }
}

/// The healer's working copies at a restart.
pub(crate) struct RepoRecovery(pub(crate) Arc<HealContext>);

impl RepoRecovery {
    /// [`HealPorts::repo`], as it says it.
    fn repo(&self, project: &str) -> Result<ProjectRepo, HealError> {
        HealPorts::new(self.0.clone()).repo(project)
    }
}

/// The healer copy of the change `row` of `repo` as it is now.
fn copy_of(repo: &ProjectRepo, row: &bongos_project_repo::ChangeRow) -> HealerCopy {
    let path = repo.working_copy_path(&row.name);
    let (clean, commits_beyond_base) = if path.exists() {
        let clean = git(repo, &path, &["status", "--porcelain"])
            .map(|status| status.trim().is_empty())
            .unwrap_or(false);
        let commits = shown_commit(repo)
            .and_then(|base| {
                git(
                    repo,
                    &path,
                    &["rev-list", "--count", &format!("{base}..HEAD")],
                )
            })
            .ok()
            .and_then(|count| count.trim().parse::<u32>().ok())
            .unwrap_or(1);
        (clean, commits)
    } else {
        (true, 0)
    };
    HealerCopy {
        change_id: row.change_id.clone(),
        name: row.name.clone(),
        run: row.author.run.clone(),
        clean,
        commits_beyond_base,
    }
}

/// The open changes of `repo` authored by the healer.
fn open_healer_copies(repo: &ProjectRepo) -> Result<Vec<HealerCopy>, HealError> {
    let rows = repo.changes(&ChangeFilter {
        author_kind: Some(AuthorKind::Healer),
        state: Some(ChangeState::Open),
        ..ChangeFilter::default()
    })?;
    Ok(rows.iter().map(|row| copy_of(repo, row)).collect())
}

/// The open healer change `change_id` of `repo`; `None` when it is no longer open.
fn healer_copy(repo: &ProjectRepo, change_id: &str) -> Result<Option<HealerCopy>, HealError> {
    let row = repo.change(change_id)?;
    Ok(row
        .filter(|row| row.state == ChangeState::Open && row.author.kind() == AuthorKind::Healer)
        .map(|row| copy_of(repo, &row)))
}

/// The working copy of the change `change_id` of `repo`; `None` once it is gone.
fn change_copy(repo: &ProjectRepo, change_id: &str) -> Result<Option<HealerCopy>, HealError> {
    let row = repo.change(change_id)?;
    Ok(row
        .filter(|row| repo.working_copy_path(&row.name).exists())
        .map(|row| copy_of(repo, &row)))
}

impl HealRecovery for RepoRecovery {
    fn open_healer_copies(&self, project: &str) -> Result<Vec<HealerCopy>, String> {
        Ok(open_healer_copies(&self.repo(project)?)?)
    }

    fn healer_copy(&self, project: &str, change_id: &str) -> Result<Option<HealerCopy>, String> {
        Ok(healer_copy(&self.repo(project)?, change_id)?)
    }

    fn change_copy(&self, project: &str, change_id: &str) -> Result<Option<HealerCopy>, String> {
        Ok(change_copy(&self.repo(project)?, change_id)?)
    }

    fn abandon_change(&self, project: &str, change_id: &str) -> Result<(), String> {
        Ok(abandon(&self.repo(project)?, change_id)?)
    }
}

/// The heal run's state from the engine, the heal's change from its working copy, and landing
/// through the repository.
pub(crate) struct RepoLanding(pub(crate) Arc<HealContext>);

impl RepoLanding {
    /// [`HealPorts::repo`], as it says it.
    fn repo(&self, project: &str) -> Result<ProjectRepo, HealError> {
        HealPorts::new(self.0.clone()).repo(project)
    }
}

impl HealLandingSeam for RepoLanding {
    fn run(&self, _project: &str, heal_run: &str) -> Result<HealRunRecord, HealError> {
        let engine = self.0.engine().ok_or(HealError::NoEngine)?;
        let lifecycle = engine.lifecycle();
        let record = lifecycle
            .record(heal_run)
            .ok_or_else(|| HealError::RunHasNoRecord {
                run: heal_run.to_string(),
            })?;
        let state = lifecycle
            .state(heal_run)
            .ok_or_else(|| HealError::RunStateUnreadable {
                run: heal_run.to_string(),
            })?;
        Ok(HealRunRecord {
            state,
            pass_limits: record.pass_limits.clone(),
        })
    }

    fn change(&self, project: &str, heal_id: &str) -> Result<HealChange, HealError> {
        let repo = self.repo(project)?;
        let row = healer_change(&repo, heal_id).ok_or_else(|| HealError::NoOpenChange {
            heal: heal_id.to_string(),
        })?;
        let copy = repo.working_copy_path(&row.name);
        let master = definitions_at(&repo, &shown_commit(&repo)?);
        let files = file_changes(&master, &definitions_in(&copy));
        Ok(HealChange {
            change_id: row.change_id,
            digest: change_digest(&copy, &files),
            files: files.into_iter().map(|(path, _)| path).collect(),
        })
    }

    fn land(&self, project: &str, change_id: &str, meta: ChangeMeta) -> Result<(), HealError> {
        let repo = self.repo(project)?;
        let change_id = change_id.to_string();
        self.0.queue.run(move |cx| {
            let landing = repo.land(
                &change_id,
                LandRequest {
                    meta,
                    mode: LandMode::Land,
                },
                cx,
            );
            cx.background_spawn(async move {
                if let Err(error) = landing.await {
                    log::error!("supervision: landing the heal change {change_id}: {error:#}");
                }
            })
            .detach();
        });
        Ok(())
    }

    fn change_now(&self, project: &str, change_id: &str) -> Option<ChangeNow> {
        let row = self.repo(project).ok()?.change(change_id).ok()??;
        Some(match row.state {
            ChangeState::Open => ChangeNow::Open,
            ChangeState::Requested => ChangeNow::Requested,
            ChangeState::Landed => ChangeNow::Landed {
                commit: row.commit.unwrap_or_default(),
            },
            ChangeState::Abandoned => ChangeNow::Abandoned,
        })
    }

    fn landing_stopped(&self, project: &str, change_id: &str) -> bool {
        self.repo(project)
            .is_ok_and(|repo| !repo.landing_in_process(change_id))
    }

    fn review_again(&self, _: &str, _: &ActiveHeal, change_id: &str) -> Result<(), HealError> {
        Err(HealError::NoReviewOnlyStart {
            change: change_id.to_string(),
        })
    }

    fn heal_run_alive(&self, project: &str, heal_id: &str) -> bool {
        let Some(run) = self.heal_run_of(project, heal_id) else {
            return false;
        };
        self.0
            .engine()
            .and_then(|engine| engine.lifecycle().status(&run))
            .is_some_and(|status| status.is_active())
    }

    fn heal_run_of(&self, project: &str, heal_id: &str) -> Option<String> {
        let engine = self.0.engine()?;
        if let Some(run) = self.0.heal_run(heal_id)
            && engine
                .lifecycle()
                .status(&run)
                .is_some_and(|status| status.is_active())
        {
            return Some(run);
        }
        let lifecycle = engine.lifecycle();
        lifecycle.active_runs().into_iter().rev().find(|run| {
            lifecycle
                .record(run)
                .and_then(heal_id_of)
                .is_some_and(|id| id == heal_id)
                && engine.run_project_id(run).as_deref() == Some(project)
        })
    }
}

/// The project and engine ports over this process's wiring: each method answers through the
/// adapter or the shared read the coordinators' seams use today, with the one repository lookup
/// [`HealPorts::repo`]. The coordinators are pointed at these methods in later changes; until then
/// the adapters reach them for the lookup.
pub(crate) struct HealPorts {
    context: Arc<HealContext>,
    /// The fix queue the router files stops in; without one self-healing is off.
    fix_queue: Option<Arc<dyn FixQueueFiler>>,
    /// The heal coordinators the router's healer alerts go to; without them healing is off and
    /// an alert for the healer is only logged.
    hub: Option<Arc<HealHub>>,
}

impl HealPorts {
    pub(crate) fn new(context: Arc<HealContext>) -> Self {
        Self {
            context,
            fix_queue: None,
            hub: None,
        }
    }

    /// These ports answering the healer's alerts and the healing policy from `hub`.
    pub(crate) fn with_hub(mut self, hub: Arc<HealHub>) -> Self {
        self.hub = Some(hub);
        self
    }

    /// These ports filing stops in `fix_queue`.
    #[cfg_attr(
        not(test),
        allow(
            dead_code,
            reason = "the router's fix queue is handed over with the ports"
        )
    )]
    pub(crate) fn with_fix_queue(mut self, fix_queue: Arc<dyn FixQueueFiler>) -> Self {
        self.fix_queue = Some(fix_queue);
        self
    }

    /// The repository of `project`, while this process holds its writer. Each caller says a
    /// missing one its own way by mapping this error.
    pub(crate) fn repo(&self, project: &str) -> Result<ProjectRepo, HealError> {
        self.context
            .repo(project)
            .ok_or_else(|| HealError::NotOpenHere {
                project: project.to_string(),
            })
    }

    /// The state writer of `project`'s repository.
    fn writer(&self, project: &str) -> Result<Arc<bongos_project_repo::StateWriter>, HealError> {
        self.repo(project)?
            .state()
            .and_then(|state| state.writer())
            .cloned()
            .ok_or_else(|| HealError::NotTheWriter {
                project: project.to_string(),
            })
    }

    fn landing(&self) -> RepoLanding {
        RepoLanding(self.context.clone())
    }

    fn project_seams(&self) -> ContextProject {
        ContextProject(self.context.clone())
    }

    fn engine_seams(&self) -> QueuedEngine {
        QueuedEngine(self.context.clone())
    }
}

impl ProjectPort for HealPorts {
    fn master(&self, project: &str) -> Option<String> {
        project_reads::master(&self.repo(project).ok()?)
    }

    fn landings(&self, project: &str) -> Result<Vec<Landing>, RollError> {
        project_reads::landings(&self.repo(project)?)
    }

    fn details(&self, project: &str, landing: &Landing) -> Result<LandingDetails, RollError> {
        project_reads::details(&self.repo(project)?, landing)
    }

    fn create_copy(
        &self,
        project: &str,
        name: &str,
        author: &Author,
    ) -> Result<PathBuf, HealError> {
        create_copy(&self.repo(project)?, name, author)
    }

    fn abandon_copy(&self, project: &str, name: &str) -> Result<(), HealError> {
        abandon_copy(&self.repo(project)?, name)
    }

    fn put_run_file(
        &self,
        project: &str,
        name: &str,
        file: &str,
        text: &str,
    ) -> Result<(), HealError> {
        put_run_file(&self.repo(project)?, name, file, text)
    }

    fn open_healer_copies(&self, project: &str) -> Result<Vec<HealerCopy>, HealError> {
        open_healer_copies(&self.repo(project)?)
    }

    fn healer_copy(&self, project: &str, change_id: &str) -> Result<Option<HealerCopy>, HealError> {
        healer_copy(&self.repo(project)?, change_id)
    }

    fn change_copy(&self, project: &str, change_id: &str) -> Result<Option<HealerCopy>, HealError> {
        change_copy(&self.repo(project)?, change_id)
    }

    fn abandon_change(&self, project: &str, change_id: &str) -> Result<(), HealError> {
        abandon(&self.repo(project)?, change_id)
    }

    fn heal_run(&self, project: &str, heal_run: &str) -> Result<HealRunRecord, HealError> {
        self.landing().run(project, heal_run)
    }

    fn heal_change(&self, project: &str, heal_id: &str) -> Result<HealChange, HealError> {
        self.landing().change(project, heal_id)
    }

    fn land(&self, project: &str, change_id: &str, meta: ChangeMeta) -> Result<(), HealError> {
        self.landing().land(project, change_id, meta)
    }

    fn change_now(&self, project: &str, change_id: &str) -> Option<ChangeNow> {
        self.landing().change_now(project, change_id)
    }

    fn landing_stopped(&self, project: &str, change_id: &str) -> bool {
        self.landing().landing_stopped(project, change_id)
    }

    fn review_again(
        &self,
        project: &str,
        heal: &ActiveHeal,
        change_id: &str,
    ) -> Result<(), HealError> {
        self.landing().review_again(project, heal, change_id)
    }

    fn heal_run_alive(&self, project: &str, heal_id: &str) -> bool {
        self.landing().heal_run_alive(project, heal_id)
    }

    fn heal_run_of(&self, project: &str, heal_id: &str) -> Option<String> {
        self.landing().heal_run_of(project, heal_id)
    }

    fn effective_heal(&self, project: &str, workflow: &str) -> EffectiveHeal {
        DefinitionBounds(self.context.clone()).effective(project, workflow)
    }

    /// The app has no edit of a definition's `[heal] enabled` yet, like the coordinator's seam.
    fn toggle_heal(&self, _project: &str, _workflow: &str) -> Result<bool, HealError> {
        Err(HealError::DefinitionEditUnavailable)
    }

    fn failure(&self, project: &str, heal: &ActiveHeal) -> HealFailure {
        EngineFailures(self.context.clone()).failure(project, heal)
    }

    fn unattended(&self, project: &str) -> UnattendedChoice {
        self.project_seams().unattended(project)
    }

    fn max_fix_rounds(&self, project: &str) -> Option<u32> {
        self.project_seams().max_fix_rounds(project)
    }

    fn master_notes(&self, project: &str, path: &str) -> Result<Option<String>, HealError> {
        let repo = self.repo(project)?;
        let commit = shown_commit(&repo)?;
        Ok(definition_at(&repo, &commit, path))
    }

    fn attach_to_failure(&self, project: &str, run: &str, text: &str) -> Result<(), HealError> {
        RepoLearning(self.context.clone())
            .attach_to_failure(project, run, text)
            .map_err(relayed)
    }

    /// Without the project's writer there are no heal log rows to read, only the run's facts.
    fn brief_input(&self, project: &str, heal: &ActiveHeal) -> BriefInput {
        let store: Arc<dyn HealStore> = match self.writer(project) {
            Ok(writer) => Arc::new(StateWriterHealStore(writer)),
            Err(_) => Arc::new(NoHealRows),
        };
        StoreBriefs {
            context: self.context.clone(),
            store,
        }
        .input(project, heal)
    }

    fn routing_table(&self, project: &str) -> Option<RoutingTable> {
        self.project_seams().table(project)
    }

    fn runner_enforces_policy(&self, project: &str, runner: &str) -> bool {
        self.project_seams().runner_enforces_policy(project, runner)
    }

    fn fix_queue(&self, project: &str) -> Option<String> {
        self.fix_queue.as_ref()?.fix_queue(project)
    }

    fn file_stop(&self, project: &str, stop: &StopFacts) -> Result<Filed, HealError> {
        match &self.fix_queue {
            Some(fix_queue) => fix_queue.file(project, stop),
            None => Err(HealError::SelfHealingOffFor {
                project: project.to_string(),
            }),
        }
    }

    fn fire_triggers(&self, project: &str, stop: &StopFacts) -> Result<Vec<StopFired>, HealError> {
        match &self.fix_queue {
            Some(fix_queue) => fix_queue.fire_triggers(project, stop),
            None => Ok(Vec::new()),
        }
    }

    /// No seam of the heal wiring files flaky sightings yet, so there is no queue.
    fn flaky_queue(&self, _project: &str) -> Option<String> {
        None
    }

    fn healing_on(&self, project: &str, run_id: &str) -> bool {
        self.hub
            .as_ref()
            .is_some_and(|hub| hub.healing_on(project, run_id))
    }

    fn alert_healer(&self, project: &str, row: &AlertRow) {
        match &self.hub {
            Some(hub) => hub.alert(project, row),
            None => log::info!(
                "supervision: alert for the healer in {project}: {} ({})",
                row.line.text,
                row.line.key
            ),
        }
    }

    fn alert_environment(&self, project: &str, row: &AlertRow) {
        hand_environment_alert(self.context.queue(), project, row);
    }
}

/// A heal store with no rows, for a project whose writer this process does not hold.
struct NoHealRows;

impl HealStore for NoHealRows {
    fn scan(
        &self,
        _namespace: &str,
        _prefix: &str,
    ) -> Result<Vec<(String, toml::Value)>, HealError> {
        Ok(Vec::new())
    }

    fn commit(&self, _ops: &[crate::core::heal_store::HealOp]) -> Result<(), HealError> {
        Err(relayed(
            "this process holds no writer to keep heal rows in".to_string(),
        ))
    }
}

impl EnginePort for HealPorts {
    fn start(&self, project: &str, request: StartRequest) -> Result<String, HealError> {
        self.engine_seams().start(project, request).map_err(relayed)
    }

    fn start_on_main(&self, request: StartRequest, cx: &mut App) -> Result<String, HealError> {
        self.context.starts().start(request, cx).map_err(relayed)
    }

    fn cancel(&self, project: &str, run: &str, reason: &str) -> Result<(), HealError> {
        self.engine_seams()
            .cancel(project, run, reason)
            .map_err(relayed)
    }

    fn retry(
        &self,
        project: &str,
        run: &str,
        key: &str,
        fresh_session: bool,
    ) -> Result<(), HealError> {
        self.engine_seams()
            .retry(project, run, key, fresh_session)
            .map_err(relayed)
    }

    fn revise(&self, project: &str, run: &str, key: &str, comment: &str) -> Result<(), HealError> {
        self.engine_seams()
            .revise(project, run, key, comment)
            .map_err(relayed)
    }

    fn cost_usd(&self, project: &str, run: &str) -> f64 {
        self.engine_seams().cost_usd(project, run)
    }

    fn set_heals(&self, project: &str, job: &str, heals: u32) -> Result<(), HealError> {
        let repo = self.repo(project)?;
        let writer = self.writer(project)?;
        JobHeals::set_heals(&self.context.ledger(&repo, writer), project, job, heals)
    }

    fn stop_stalled(&self, project: &str, run_id: &str, node_key: &str) -> Result<(), HealError> {
        self.context
            .stalls_of(project)
            .stop_stalled(project, run_id, node_key)
    }

    fn stop_overrun(
        &self,
        project: &str,
        run_id: &str,
        node_key: &str,
        stop: bongos_workflow_model::StopOptions,
    ) -> Result<(), HealError> {
        EngineOverrunStops(self.context.clone()).stop_overrun(project, run_id, node_key, stop)
    }

    fn overrun_fires(&self, project: &str, run_id: &str, key: &str) -> bool {
        SnapshotOverrunFiring(self.context.clone()).fires(project, run_id, key)
    }

    fn run_facts(&self, project: &str, run_id: &str) -> Option<RunFacts> {
        self.context.runs().facts(project, run_id)
    }

    fn retry_fresh_at(
        &self,
        project: &str,
        run: &str,
        failure_key: &str,
        commit: &str,
    ) -> Result<(), RetryRefusal> {
        QueuedRerun(self.context.clone()).retry_fresh_at(project, run, failure_key, commit)
    }

    fn commit_for_rerun(&self, project: &str, lane: Option<&str>) -> RerunCommit {
        HubRoll(self.context.clone()).commit_for_rerun(project, lane)
    }

    fn includes(&self, project: &str, commit: &str, landed: &str) -> bool {
        HubRoll(self.context.clone()).includes(project, commit, landed)
    }

    fn live_hand_started(&self, project: &str) -> Vec<String> {
        match self.writer(project) {
            Ok(writer) => {
                project_reads::live_hand_started(self.context.engine().as_ref(), &writer, project)
            }
            Err(_) => Vec::new(),
        }
    }

    fn verification_ran(&self, _project: &str, run: &str) -> bool {
        project_reads::verification_ran(self.context.engine().as_ref(), run)
    }

    fn lane_count(&self, project: &str) -> Result<usize, RollError> {
        project_reads::lane_count(&*self.writer(project)?)
    }

    fn table_commit(&self, project: &str) -> Option<String> {
        project_reads::table_commit(&*self.writer(project).ok()?)
    }

    fn has_job(&self, project: &str, lane: &str) -> bool {
        self.writer(project)
            .is_ok_and(|writer| project_reads::has_job(&writer, lane))
    }

    fn dispatcher(&self, project: &str) -> Result<Option<DispatcherRecord>, RollError> {
        project_reads::dispatcher(&*self.writer(project)?)
    }

    fn lanes_at_rest(&self, project: &str) -> Result<bool, RollError> {
        project_reads::lanes_at_rest(&*self.writer(project)?)
    }
}

/// The `heal-check` work over the project: the heal run's working copy, the protected section
/// and compatibility declaration of master, the commit of the copy, and the healed workflow's
/// tests, run in test mode on the copy's commit through the runner `workflow: run tests` uses
/// ([`crate::heal::run_tests`]), live cases skipped. A workflow with no `tests/` folder, or whose cases
/// all lack a verdict, is reported untested (and its review raised a tier).
pub(crate) struct RepoHealCheck(pub Arc<HealContext>);

impl RepoHealCheck {
    fn project_of(&self, run: &str) -> Result<(String, ProjectRepo), HealError> {
        let engine = self.0.engine().ok_or(HealError::NoEngine)?;
        let project = engine
            .run_project_id(run)
            .ok_or_else(|| HealError::RunHasNoProject {
                run: run.to_string(),
            })?;
        let repo = self
            .0
            .repo(&project)
            .ok_or_else(|| HealError::NotTheWriter {
                project: project.clone(),
            })?;
        Ok((project, repo))
    }
}

impl HealCheckWork for RepoHealCheck {
    fn needs(&self) -> Option<bongos_workflow_model::NodeKeyRule> {
        self.0.projects().needs.clone()
    }

    fn working_copy(&self, run: &str) -> Option<PathBuf> {
        let engine = self.0.engine()?;
        let lifecycle = engine.lifecycle();
        match &lifecycle.record(run)?.tree {
            Some(RunTreeRecord::Existing { path }) => Some(path.clone()),
            _ => None,
        }
    }

    fn context(&self, run: &str, copy: &Path) -> Result<CheckContext, String> {
        let (project, repo) = self.project_of(run)?;
        let commit = shown_commit(&repo)?;
        let section =
            ProtectedSection::new(definition_at(&repo, &commit, PROJECT_ADDITIONS_FILE).as_deref())
                .map_err(|error| error.to_string())?;
        let shared = definition_at(
            &repo,
            &commit,
            bongos_supervision_model::compat::DECLARATION_FILE,
        )
        .map(|text| {
            bongos_supervision_model::compat::Declaration::parse(&text)
                .map(|declaration| declaration.shared)
                .map_err(|error| error.to_string())
        })
        .transpose()?
        .unwrap_or_default();
        let heal_id = copy
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        let healed = heal_id
            .and_then(|heal_id| {
                self.0
                    .hub
                    .coordinator_of::<Coordinator>(&project)?
                    .heal_by_id(&heal_id)
                    .ok()
                    .flatten()
            })
            .map(|heal| {
                bongos_workflow::landing::resolver_dirs()
                    .and_then(|dirs| {
                        crate::heal::heal_promote_engine::origin_of(&heal.workflow, &dirs)
                    })
                    .and_then(|(_, dir)| Some(dir.file_name()?.to_string_lossy().into_owned()))
                    .unwrap_or(heal.workflow)
            });
        let routing_table = self
            .0
            .projects()
            .routing_path
            .clone()
            .or_else(|| Some(String::from("routing/routing.toml")));
        Ok(CheckContext {
            section,
            healed,
            routing_table,
            shared,
        })
    }

    fn commit(&self, run: &str, copy: &Path) -> Result<CheckTrees, String> {
        let (_, repo) = self.project_of(run)?;
        git(&repo, copy, &["add", "-A"])?;
        git(
            &repo,
            copy,
            &[
                "-c",
                "user.name=healer",
                "-c",
                "user.email=healer@bongos.invalid",
                "commit",
                "--allow-empty",
                "-m",
                &format!("heal check of {run}"),
            ],
        )?;
        let commit = git(&repo, copy, &["rev-parse", "HEAD"])?.trim().to_string();
        Ok(CheckTrees {
            commit,
            master: definitions_at(&repo, &shown_commit(&repo)?),
            change: definitions_in(copy),
        })
    }

    fn tests(&self, run: &str, copy: &Path, commit: &str, dir: &str) -> TestsReport {
        let definition_dir = copy
            .join(DEFINITIONS_DIR)
            .join(crate::heal::heal_starter::WORKFLOWS_DIR)
            .join(dir);
        if !definition_dir
            .join(bongos_workflow::workflow_tests::TESTS_DIR)
            .is_dir()
        {
            return TestsReport::Untested;
        }
        let no_verdict = |why: String| {
            TestsReport::Cases(vec![bongos_supervision_model::heal_run::CaseReport {
                name: dir.to_string(),
                verdict: bongos_supervision_model::heal_run::CaseVerdict::NoVerdict,
                why,
                refusals: Vec::new(),
            }])
        };
        let project = match self.project_of(run) {
            Ok((project, _)) => project,
            Err(why) => return no_verdict(why.to_string()),
        };
        // The bench is made on the main thread; the cases run here, on the check's own thread.
        let (sender, receiver) = std::sync::mpsc::channel();
        let commit = commit.to_string();
        self.0.queue().run(move |cx| {
            let made = crate::heal::run_tests::TestsTarget::read(
                &definition_dir,
                project,
                Some(commit),
                &crate::heal::run_tests::engine_dirs(cx),
            )
            .and_then(|target| {
                crate::heal::run_tests::bench_for(&target, StartedBy::Healer, cx)
                    .map(|bench| (target, bench))
            });
            sender.send(made).ok();
        });
        let (target, mut bench) = match receiver.recv_timeout(BENCH_TIMEOUT) {
            Ok(Ok(made)) => made,
            Ok(Err(why)) => return no_verdict(why),
            Err(_) => return no_verdict("the app did not make a test bench".to_string()),
        };
        match crate::heal::run_tests::run_all(&mut bench, &target, StartedBy::Healer, true) {
            Ok(results) => crate::heal::run_tests::tests_report(results.as_deref()),
            Err(why) => no_verdict(why),
        }
    }
}

/// How long a heal's check waits for the main thread to make its test bench.
const BENCH_TIMEOUT: Duration = Duration::from_secs(60);

/// Installs the heal wiring: the hub's coordinator factory over the held projects, the run and
/// landing events, and the wall-time timer. Once per process; the participant's router asks the
/// hub (see [`crate::router::writer_wiring::init_writer`]).
pub(crate) fn install(cx: &mut App) -> Arc<HealContext> {
    install_with(None, None, cx)
}

/// [`install`] with the run facts and the run starts given (tests); `None` takes the engine's.
pub(crate) fn install_with(
    runs: Option<Arc<dyn RunFactsSource>>,
    starts: Option<Arc<dyn RunStarts>>,
    cx: &mut App,
) -> Arc<HealContext> {
    let context = HealContext::global(cx);
    {
        let mut book = context.book();
        if runs.is_some() {
            book.runs = runs;
        }
        if starts.is_some() {
            book.starts = starts;
        }
    }
    struct Installed;
    impl Global for Installed {}
    if cx.has_global::<Installed>() {
        return context;
    }
    cx.set_global(Installed);
    let factory_context = context.clone();
    context.hub.set_factory(Arc::new(move |project| {
        factory_context
            .build_coordinator(project)
            .map(|coordinator| coordinator as Arc<dyn HubCoordinator>)
    }));
    if let Some(starter) = RollStarter::global(cx) {
        (starter.install_seams)(cx);
    }
    bongos_engine_host::WriterParticipants::register(
        std::rc::Rc::new(HealWriter(context.clone())),
        cx,
    );
    context.refresh(cx);
    context.start_projects(cx);
    let observed = context.clone();
    cx.observe_global::<SettingsStore>(move |cx| {
        observed.refresh(cx);
        observed.start_projects(cx);
    })
    .detach();
    // The heal budgets follow the hosted settings too, like the fix queue of the router.
    let budgets = context.clone();
    bongos_lanes::github_host::on_hosted_settings(
        std::rc::Rc::new(move |_, cx| {
            budgets.refresh_budgets(cx);
            // A fix queue ready only now gets the sweep the start could not make.
            budgets.book().sweep.reset();
            budgets.sweep_due_claims(cx);
        }),
        cx,
    );
    let events = context.clone();
    WorkflowEngine::observe(cx, move |event, cx| {
        let WorkflowEvent::Changed { run, state, .. } = event;
        let (run, state, events) = (run.clone(), *state, events.clone());
        // After the engine's publish, like the other observers of run ends.
        cx.defer(move |cx| events.run_changed(&run, state, cx));
    });
    let timer = context.clone();
    cx.spawn(async move |cx| {
        loop {
            let interval = timer.timer_interval();
            cx.background_executor().timer(interval).await;
            cx.update(|cx| timer.tick(cx));
        }
    })
    .detach();
    context
}

/// The heal and roll coordinators follow this process's writer: made when it becomes a project's
/// writer, dropped when the writer moves away, so only the writer's coordinators act during a
/// handover.
struct HealWriter(Arc<HealContext>);

impl bongos_engine_host::WriterParticipant for HealWriter {
    fn started(&self, project: &str, cx: &mut App) {
        self.0.hub.resume(project);
        self.0.refresh(cx);
        self.0.start_projects(cx);
    }

    fn drain(&self, project: &str, cx: &mut App) -> gpui::Task<()> {
        self.0.hub.release(project);
        self.0.book().recovered.remove(project);
        if let Some(starter) = RollStarter::global(cx) {
            (starter.stop)(project, cx);
        }
        gpui::Task::ready(())
    }

    fn undrain(&self, project: &str, cx: &mut App) -> anyhow::Result<()> {
        self.started(project, cx);
        Ok(())
    }
}

/// Reruns a healed run's failed node on the main thread; a refusal the engine gives there ends
/// the heal.
pub(crate) struct QueuedRerun(pub(crate) Arc<HealContext>);

impl HealRerunEngine for QueuedRerun {
    fn retry_fresh_at(
        &self,
        project: &str,
        run: &str,
        failure_key: &str,
        commit: &str,
    ) -> Result<(), RetryRefusal> {
        let refused = |reason: String| RetryRefusal {
            reason,
            restart: false,
        };
        let engine = self
            .0
            .engine()
            .ok_or_else(|| refused("no workflow engine runs in this process".into()))?;
        let state = engine
            .lifecycle()
            .state(run)
            .ok_or_else(|| refused(format!("there is no run {run}")))?;
        let Some((EndState::Failed, Some(failure))) = &state.ended else {
            return Err(refused(format!("run {run} is not failed")));
        };
        if !failure_key.is_empty() && failure.key != failure_key {
            log::info!(
                "supervision: run {run} failed with {} now, not {failure_key}; its failed node reruns",
                failure.key
            );
        }
        let key = failure
            .node
            .clone()
            .ok_or_else(|| refused(format!("the failure of run {run} names no node")))?;
        let hub = self.0.hub.clone();
        let (project, run, commit) = (project.to_string(), run.to_string(), commit.to_string());
        self.0.queue.run(move |cx| {
            let Some(engine) = cx.try_global::<WorkflowEngine>().cloned() else {
                return;
            };
            if let Err(refusal) = engine.retry_fresh_at(&run, &key, &commit, cx) {
                let restart = !refusal.offers.is_empty();
                let reason = refusal.to_string();
                cx.background_spawn(async move {
                    let Some(coordinator) = hub.coordinator_of::<Coordinator>(&project) else {
                        return;
                    };
                    if let Err(error) = coordinator.rerun_refused(&run, &reason, restart) {
                        log::error!("supervision: the refused rerun of {run}: {error}");
                    }
                })
                .detach();
            }
        });
        Ok(())
    }
}

#[cfg(test)]
#[path = "heal_wiring_snapshot_tests.rs"]
mod snapshot_tests;
