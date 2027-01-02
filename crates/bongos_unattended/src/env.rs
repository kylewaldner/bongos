//! The environment handler: what is done about each environment wait, the probes that recheck
//! it, the cleanups of a disk below its floor and the lane probe (feature 53, D4).
//!
//! [`EnvironmentHandler`] is the engine's environment probe while unattended runs are on: a
//! usage-limit wait goes to the usage coordinator, every other wait is rechecked here, in the
//! writer, on the [`UnattendedParticipant`](crate::UnattendedParticipant)'s timer every
//! `wait.recheck_seconds` (`Ask` waits included, so a drive mounted later resumes the run with no
//! key press) and at once on `wait: probe now`. The probes are deterministic and call no model,
//! but for an agent's network probe:
//! - free space: the run worktree location, the lane's named directories and the profile's
//!   location floors; the floor is the lanes' profile floor, else the profile's floor of the
//!   location, else its drive's floor, else `workflows.min_free_disk_mb` for the run worktree;
//! - mounts: the profile's expected drives holding those locations ([`crate::mounts`]);
//! - tools: the agent's health, the interpreter on `PATH`, the worktree location writable;
//! - network: the runner's usage probe for an agent, else the failing node again, at most every
//!   `wait.usage_retry_minutes`;
//! - verify: the project profile's run preflight for a start it refused; on `Ok` the wait clears
//!   and the start goes on at its trees.
//!
//! A disk below its floor runs the lane's `cleanup` hook, then reads the free space again; after
//! `wait.cleanup_tries` cleanups it asks a person. A run with no lane, or a lane with no `cleanup`
//! hook, asks after one recheck. Each cleanup is an `EnvCleanupRan` in the run's log (a lane's
//! counts in its `lane-wait` row), so the tries survive a restart.
//!
//! The same floors and mounts of the run worktree are checked before every node starts
//! ([`EnvGate`]), so a node never starts on a missing drive or a full disk.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use bongos_lanes::{LaneProfiles, Problem};
use bongos_lanes_model::LaneId;
use bongos_pools::hooks::HookOutcome;
use bongos_project_profile::{PreflightScope, ProfileDrive, ProfileFloor, ProjectProfiles};
use bongos_project_repo::StateWriter;
use bongos_unattended_model::env::{
    EnvSettings, EnvStep, EnvWaitView, FloorMiss, Observation, action_for, after_cleanup,
    floor_text, network_probe_due, next,
};
use bongos_unattended_model::usage::rfc3339;
use bongos_work_engine::project_repos::OpenProjectRepos;
use bongos_workflow::runner_claude::RUNNER_NAME;
use bongos_workflow::{
    EnvironmentProbe, EnvironmentProbes, NodeGo, NodeStartGate, NodeStartGates, Recheck, WaitDue,
    WorkflowEngine, WorkflowsSettings,
};
use bongos_workflow_model::definition::{AgentKind, Node, NodeKind};
use bongos_workflow_model::{EnvWait, Failure, FailureReason, NodeKey, WaitAction, WaitKey};
use chrono::{DateTime, Utc};
use futures::channel::oneshot;
use gpui::{App, AppContext as _, Task};
use settings::Settings as _;

use crate::UnattendedRunsSettings;
use crate::mounts::{MountTable, SystemMounts, check_drive};
use crate::participant::ProbeTarget;
use crate::usage_waits::{self, UsageFacts, UsageWaits};

/// The hook point a cleanup runs.
pub const CLEANUP_POINT: &str = "cleanup";

/// What the handler reads from the machine and the app, and the few things it asks of others.
/// [`SystemSources`] in the app; tests answer from fakes.
pub trait EnvSources {
    fn now(&self) -> DateTime<Utc>;
    /// The free bytes of the disk holding `path`; `None` when that cannot be told.
    fn free_bytes(&self, path: &Path) -> Option<u64>;
    fn mounts(&self) -> &dyn MountTable;
    /// The drives the active profile of `project` expects.
    fn drives(&self, project: &str, cx: &App) -> Vec<ProfileDrive>;
    /// The free-space floors of the active profile of `project`.
    fn floors(&self, project: &str, cx: &App) -> Vec<ProfileFloor>;
    /// The named locations of `lane` (by name, without the lane), as the profile places them.
    fn lane_locations(&self, project: &str, lane: &LaneId, cx: &App) -> Vec<(String, PathBuf)>;
    /// The lanes' profile floor of `lane`'s location `name`.
    fn lane_floor(&self, project: &str, lane: &LaneId, name: &str, cx: &App) -> Option<u64>;
    /// `workflows.min_free_disk_mb`, in bytes.
    fn run_floor(&self, cx: &App) -> Option<u64>;
    fn preflight(
        &self,
        project: &str,
        scope: PreflightScope,
        cx: &mut App,
    ) -> Task<Result<(), Vec<Problem>>>;
    /// The project's state writer, where the recorded devices and the lane rows are.
    fn writer(&self, project: &str, cx: &App) -> Option<Arc<StateWriter>>;
    /// Runs `lane`'s `cleanup` hook.
    fn run_cleanup(&self, project: &str, lane: &LaneId, cx: &mut App) -> Task<HookOutcome>;
    /// Makes the lanes evaluate `lane` again now.
    fn reevaluate(&self, project: &str, lane: &LaneId, cx: &mut App);
    /// Whether the agent runner is installed and logged in.
    fn agent_ready(&self, cx: &App) -> Result<(), String>;
    /// Whether `program` is found on `PATH`.
    fn on_path(&self, program: &str) -> bool;
    /// The runner's smallest call: whether the network lets an agent through.
    fn network_probe(&self, cx: &mut App) -> Task<bool>;
}

/// What a recheck reads of a run, and what it writes to the run's log.
pub trait RunLog {
    fn facts(&self, run: &str, key: &WaitKey, cx: &App) -> Option<RunFacts>;
    /// Appends `EnvCleanupRan` for the wait at `key`.
    fn record_cleanup(&self, run: &str, key: &WaitKey, try_n: u32, outcome: String, cx: &mut App);
    /// Hands the wait at `key` to a person, saying why.
    fn ask(&self, run: &str, key: &WaitKey, text: String, cx: &mut App);
    /// Appends `UsageProbe`: a probe of whether a usage limit reset.
    fn record_usage_probe(&self, run: &str, ok: bool, cost_usd: f64, cx: &mut App);
    /// What a usage recheck reads of `run`'s wait at `key`.
    fn usage_facts(&self, run: &str, key: &WaitKey, cx: &App) -> Option<UsageFacts>;
}

/// What a recheck knows of a run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunFacts {
    pub project: String,
    pub lane: Option<LaneId>,
    /// Where the run's worktree is (or will be).
    pub worktree: Option<PathBuf>,
    /// The named directories of the run's lane.
    pub lane_dirs: BTreeMap<String, PathBuf>,
    /// The cleanups that ran for the wait.
    pub cleanups: u32,
    /// The waiting key is an agent node.
    pub agent: bool,
    /// The waiting key's program language.
    pub language: Option<String>,
}

/// What a probe of places read: the drives not mounted as expected, and the first floor missed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlaceReading {
    pub mounts: Vec<String>,
    pub floor: Option<FloorMiss>,
}

impl PlaceReading {
    pub fn observation(&self) -> Observation {
        if !self.mounts.is_empty() {
            Observation::Still(self.mounts.join("; "))
        } else if let Some(miss) = &self.floor {
            Observation::BelowFloor(miss.clone())
        } else {
            Observation::Fine
        }
    }

    /// What a person is told of it; empty when all is fine.
    pub fn text(&self) -> String {
        let mut parts = self.mounts.clone();
        if let Some(miss) = &self.floor {
            parts.push(format!(
                "disk below floor on {}: {} free, floor {}",
                miss.location,
                bongos_unattended_model::env::bytes_text(miss.free),
                bongos_unattended_model::env::bytes_text(miss.floor)
            ));
        }
        parts.join("; ")
    }
}

/// Who an environment alert is about (D19).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlertTarget {
    Run(String),
    Lane(String),
    Location(PathBuf),
}

/// An environment alert another feature raises: what it is about and why.
#[derive(Debug, Clone, PartialEq)]
pub struct EnvAlert {
    pub target: AlertTarget,
    pub reason: FailureReason,
}

struct Inner {
    sources: Rc<dyn EnvSources>,
    runs: Rc<dyn RunLog>,
    /// When each wait's network probe last ran, by `<run> <key>`.
    network: RefCell<BTreeMap<String, DateTime<Utc>>>,
    /// What the last probe of each lane found, by project and lane; empty when it passed.
    lanes: RefCell<BTreeMap<(String, String), String>>,
    settings: Cell<EnvSettings>,
    usage: RefCell<Option<crate::usage_waits::UsageCoordinator>>,
}

/// The environment handler of this process (see the module documentation).
#[derive(Clone)]
pub struct EnvironmentHandler(Rc<Inner>);

/// The handler of this process, once unattended runs turned on.
pub fn handler(cx: &App) -> Option<EnvironmentHandler> {
    cx.try_global::<crate::Unattended>()
        .and_then(|unattended| unattended.env.clone())
}

/// Makes `handler` this process's: the engine's environment probe and a start gate of every
/// node. A second install replaces the handler; the gate is registered once.
pub fn install(handler: EnvironmentHandler, cx: &mut App) {
    handler.refresh(cx);
    let slot = &mut crate::Unattended::get_mut(cx).env;
    let first = slot.is_none();
    *slot = Some(handler.clone());
    EnvironmentProbes::set(Rc::new(handler), cx);
    if first {
        NodeStartGates::register(Rc::new(EnvGate), cx);
    }
}

fn settings(cx: &App) -> EnvSettings {
    UnattendedRunsSettings::try_get(cx).map_or_else(EnvSettings::default, |settings| settings.env())
}

/// The longest of `places` (by its path) that holds `path`.
fn holding<'a, T>(places: &'a [T], path: &Path, place: impl Fn(&T) -> &Path) -> Option<&'a T> {
    places
        .iter()
        .filter(|candidate| path.starts_with(place(candidate)))
        .max_by_key(|candidate| place(candidate).as_os_str().len())
}

impl EnvironmentHandler {
    pub fn new(sources: Rc<dyn EnvSources>, runs: Rc<dyn RunLog>) -> Self {
        Self(Rc::new(Inner {
            sources,
            runs,
            network: RefCell::default(),
            lanes: RefCell::default(),
            settings: Cell::new(EnvSettings::default()),
            usage: RefCell::default(),
        }))
    }

    /// The handler over the system and the workflow engine.
    pub fn system() -> Self {
        Self::new(Rc::new(SystemSources), Rc::new(EngineRunLog))
    }

    pub fn sources(&self) -> &Rc<dyn EnvSources> {
        &self.0.sources
    }

    /// The drives of `project` holding any of `paths`, each checked against the mount table.
    fn mount_problems(&self, project: &str, paths: &[PathBuf], cx: &App) -> Vec<String> {
        let sources = &self.0.sources;
        let writer = sources.writer(project, cx);
        sources
            .drives(project, cx)
            .iter()
            .filter(|drive| paths.iter().any(|path| path.starts_with(&drive.mount)))
            .filter_map(|drive| check_drive(drive, sources.mounts(), writer.as_deref()))
            .collect()
    }

    /// The free space of `path` against `floor`; the miss, if any.
    fn floor_miss(&self, path: &Path, floor: Option<u64>) -> Option<FloorMiss> {
        let floor = floor?;
        let free = self.0.sources.free_bytes(path)?;
        (free < floor).then(|| FloorMiss {
            location: path.display().to_string(),
            free,
            floor,
        })
    }

    /// The profile floor of `path`: its location's, else its drive's.
    fn profile_floor(path: &Path, floors: &[ProfileFloor], drives: &[ProfileDrive]) -> Option<u64> {
        holding(floors, path, |floor| &floor.path)
            .map(|floor| floor.floor_bytes)
            .or_else(|| {
                let with_floor: Vec<&ProfileDrive> = drives
                    .iter()
                    .filter(|drive| drive.floor_bytes.is_some())
                    .collect();
                holding(&with_floor, path, |drive| &drive.mount).and_then(|drive| drive.floor_bytes)
            })
    }

    /// The mounts and floors of a run's places: its worktree location and its lane's named
    /// directories.
    pub fn run_reading(&self, facts: &RunFacts, cx: &App) -> PlaceReading {
        let sources = &self.0.sources;
        let project = &facts.project;
        let floors = sources.floors(project, cx);
        let drives = sources.drives(project, cx);
        let mut paths: Vec<PathBuf> = facts.worktree.iter().cloned().collect();
        paths.extend(facts.lane_dirs.values().cloned());
        let mounts = self.mount_problems(project, &paths, cx);
        let mut floor = facts.worktree.as_ref().and_then(|worktree| {
            let at = Self::profile_floor(worktree, &floors, &drives).or(sources.run_floor(cx));
            self.floor_miss(worktree, at)
        });
        if floor.is_none()
            && let Some(lane) = &facts.lane
        {
            floor = facts.lane_dirs.iter().find_map(|(name, path)| {
                let at = self.lane_location_floor(project, lane, name, path, &floors, &drives, cx);
                self.floor_miss(path, at)
            });
        }
        PlaceReading { mounts, floor }
    }

    #[allow(clippy::too_many_arguments)]
    fn lane_location_floor(
        &self,
        project: &str,
        lane: &LaneId,
        name: &str,
        path: &Path,
        floors: &[ProfileFloor],
        drives: &[ProfileDrive],
        cx: &App,
    ) -> Option<u64> {
        let qualified = format!("{lane}:{name}");
        self.0
            .sources
            .lane_floor(project, lane, name, cx)
            .or_else(|| {
                floors
                    .iter()
                    .find(|floor| floor.name == qualified)
                    .map(|floor| floor.floor_bytes)
            })
            .or_else(|| Self::profile_floor(path, floors, drives))
    }

    /// The mounts and floors of `lane`'s locations.
    pub fn lane_reading(&self, project: &str, lane: &LaneId, cx: &App) -> PlaceReading {
        let sources = &self.0.sources;
        let floors = sources.floors(project, cx);
        let drives = sources.drives(project, cx);
        let locations = sources.lane_locations(project, lane, cx);
        let paths: Vec<PathBuf> = locations.iter().map(|(_, path)| path.clone()).collect();
        let mounts = self.mount_problems(project, &paths, cx);
        let floor = locations.iter().find_map(|(name, path)| {
            let at = self.lane_location_floor(project, lane, name, path, &floors, &drives, cx);
            self.floor_miss(path, at)
        });
        PlaceReading { mounts, floor }
    }

    /// Whether a cleanup of `project` may run in this process: where the participant runs its
    /// timers (the writer), or with no participant at all.
    fn may_clean(project: &str, cx: &App) -> bool {
        crate::participant(cx).is_none_or(|participant| participant.is_running(project))
    }

    /// Runs `lane`'s cleanup hook, tracked by the participant so that a handover stops it
    /// (`on_cancel` then records it). Resolves to `None` when it was stopped. Callers check
    /// [`Self::may_clean`] first.
    pub(crate) fn cleanup(
        &self,
        project: &str,
        lane: &LaneId,
        on_cancel: Box<dyn FnOnce(&mut App)>,
        cx: &mut App,
    ) -> Task<Option<HookOutcome>> {
        let hook = self.0.sources.run_cleanup(project, lane, cx);
        let (sender, receiver) = oneshot::channel();
        let tracked = cx.background_spawn(async move {
            sender.send(hook.await).ok();
        });
        match crate::participant(cx) {
            Some(participant) => {
                // The participant takes `on_cancel` and drops it with the task when it refuses
                // (its timers are not started here): the cleanup then never ran, so the try is
                // taken back through `on_cancel`, kept in a shared slot to get it back.
                let slot = Rc::new(RefCell::new(Some(on_cancel)));
                let handed = slot.clone();
                let tracked_cancel: Box<dyn FnOnce(&mut App)> = Box::new(move |cx| {
                    if let Some(on_cancel) = handed.borrow_mut().take() {
                        on_cancel(cx);
                    }
                });
                if let Err(error) = participant.run_cleanup(project, tracked, tracked_cancel, cx) {
                    log::error!("unattended: the cleanup of {lane} did not run: {error:#}");
                    if let Some(on_cancel) = slot.borrow_mut().take() {
                        on_cancel(cx);
                    }
                }
            }
            None => tracked.detach(),
        }
        cx.background_spawn(async move { receiver.await.ok() })
    }

    /// Rechecks the wait of `run` at `key`.
    fn recheck_run(&self, run: &str, key: &WaitKey, wait: &EnvWait, cx: &mut App) -> Task<Recheck> {
        let Some(facts) = self.0.runs.facts(run, key, cx) else {
            return Task::ready(Recheck::Still(format!("run {run} is not loaded here")));
        };
        let settings = settings(cx);
        let now = self.0.sources.now();
        let still = |text: String| Task::ready(Recheck::Still(text));
        match wait.reason {
            FailureReason::ProfileVerifyFailed => {
                let verify = self
                    .0
                    .sources
                    .preflight(&facts.project, PreflightScope::Run, cx);
                cx.background_spawn(async move {
                    match verify.await {
                        Ok(()) => Recheck::Clear,
                        Err(problems) => Recheck::Still(problems_text(&problems)),
                    }
                })
            }
            FailureReason::DiskBelowFloor | FailureReason::MountMissing => {
                self.recheck_places(run, key, wait, facts, settings, now, cx)
            }
            FailureReason::WorktreeUnavailable => {
                match facts.worktree.as_deref().map(writable_location) {
                    Some(Ok(())) => Task::ready(Recheck::Clear),
                    Some(Err(text)) => still(text),
                    None => still("the run has no worktree location".to_string()),
                }
            }
            FailureReason::AgentNotInstalledOrLoggedOut => match self.0.sources.agent_ready(cx) {
                Ok(()) => Task::ready(Recheck::Clear),
                Err(text) => still(text),
            },
            FailureReason::ProgramInterpreterMissing => {
                let program = facts.language.as_deref().map(interpreter);
                match program {
                    Some(program) if self.0.sources.on_path(program) => Task::ready(Recheck::Clear),
                    Some(program) => still(format!("{program} is not on PATH")),
                    None => still("the interpreter is checked when a person resumes".into()),
                }
            }
            FailureReason::NetworkUnavailable
            | FailureReason::McpServerUnavailable
            | FailureReason::ProgramDeclared
                if wait.action == WaitAction::Wait =>
            {
                self.recheck_by_rerun(run, key, &facts, settings, now, cx)
            }
            _ => still("waiting for a person".to_string()),
        }
    }

    /// A network or service wait: the runner's probe for an agent, else the failing node again
    /// (the wait clears and the node reruns), at most every `wait.usage_retry_minutes`.
    fn recheck_by_rerun(
        &self,
        run: &str,
        key: &WaitKey,
        facts: &RunFacts,
        settings: EnvSettings,
        now: DateTime<Utc>,
        cx: &mut App,
    ) -> Task<Recheck> {
        let id = format!(
            "{run} {}",
            key.as_ref().map(ToString::to_string).unwrap_or_default()
        );
        let last = self.0.network.borrow().get(&id).copied();
        if !network_probe_due(last, &settings, now) {
            let at = last
                .map(|last| last + settings.network_retry)
                .unwrap_or(now);
            return Task::ready(Recheck::Still(format!("next probe at {}", rfc3339(at))));
        }
        self.0.network.borrow_mut().insert(id, now);
        if !facts.agent {
            return Task::ready(Recheck::Clear);
        }
        let probing = self.0.sources.network_probe(cx);
        cx.background_spawn(async move {
            if probing.await {
                Recheck::Clear
            } else {
                Recheck::Still("the runner's probe did not go through".to_string())
            }
        })
    }

    /// A disk or mount wait: reads the run's places; a disk below its floor runs a cleanup and
    /// reads again, and asks once the cleanups are spent (or there is none to run).
    #[allow(clippy::too_many_arguments)]
    fn recheck_places(
        &self,
        run: &str,
        key: &WaitKey,
        wait: &EnvWait,
        facts: RunFacts,
        settings: EnvSettings,
        now: DateTime<Utc>,
        cx: &mut App,
    ) -> Task<Recheck> {
        let reading = self.run_reading(&facts, cx);
        let observation = reading.observation();
        let view = EnvWaitView {
            action: wait.action,
            cleanups: facts.cleanups,
            can_clean: facts.lane.is_some(),
        };
        let step = next(&view, &observation, &settings, now);
        let lane = match (step, facts.lane.clone()) {
            (EnvStep::Clear, _) => return Task::ready(Recheck::Clear),
            (EnvStep::RecheckAt(_), _) => return Task::ready(Recheck::Still(reading.text())),
            (EnvStep::Ask(text), _) => {
                self.0.runs.ask(run, key, text.clone(), cx);
                return Task::ready(Recheck::Still(text));
            }
            (EnvStep::RunCleanup, Some(lane)) => lane,
            (EnvStep::RunCleanup, None) => {
                return Task::ready(Recheck::Still(reading.text()));
            }
        };
        if !Self::may_clean(&facts.project, cx) {
            // No cleanup runs and no try is counted: the writer's timers do not run here.
            return Task::ready(Recheck::Still(format!(
                "{}; no cleanup ran: this process does not run the timers of {}",
                reading.text(),
                facts.project
            )));
        }
        let try_n = facts.cleanups + 1;
        let on_cancel: Box<dyn FnOnce(&mut App)> = {
            let runs = self.0.runs.clone();
            let (run, key) = (run.to_string(), key.clone());
            Box::new(move |cx| {
                runs.record_cleanup(
                    &run,
                    &key,
                    try_n,
                    bongos_workflow_model::record::CLEANUP_CANCELLED.to_string(),
                    cx,
                )
            })
        };
        let cleaning = self.cleanup(&facts.project, &lane, on_cancel, cx);
        let this = self.clone();
        let (run, key) = (run.to_string(), key.clone());
        cx.spawn(async move |cx| {
            let Some(outcome) = cleaning.await else {
                return Recheck::Still("the cleanup did not run to its end: a handover stopped it, or this process does not run the timers".to_string());
            };
            cx.update(|cx| this.after_run_cleanup(&run, &key, view, facts, outcome, cx))
        })
    }

    fn after_run_cleanup(
        &self,
        run: &str,
        key: &WaitKey,
        view: EnvWaitView,
        facts: RunFacts,
        outcome: HookOutcome,
        cx: &mut App,
    ) -> Recheck {
        let settings = settings(cx);
        let now = self.0.sources.now();
        let reading = self.run_reading(&facts, cx);
        let observation = reading.observation();
        let view = match &outcome {
            HookOutcome::NotDeclared => EnvWaitView {
                can_clean: false,
                ..view
            },
            HookOutcome::Done | HookOutcome::Failed(_) => {
                self.0
                    .runs
                    .record_cleanup(run, key, view.cleanups + 1, outcome_text(&outcome), cx);
                EnvWaitView {
                    cleanups: view.cleanups + 1,
                    ..view
                }
            }
        };
        match after_cleanup(&view, &observation, &settings, now) {
            EnvStep::Clear => Recheck::Clear,
            EnvStep::Ask(text) => {
                self.0.runs.ask(run, key, text.clone(), cx);
                Recheck::Still(text)
            }
            EnvStep::RecheckAt(_) | EnvStep::RunCleanup => Recheck::Still(reading.text()),
        }
    }

    /// Probes `lane` now: its mounts, floors and the profile's lane preflight. When they pass
    /// the lanes evaluate it again; else its row says what was found and when it is checked
    /// next. Resolves once that is recorded.
    pub fn probe_lane(&self, project: &str, lane: &LaneId, cx: &mut App) -> Task<()> {
        let reading = self.lane_reading(project, lane, cx);
        let verify = self
            .0
            .sources
            .preflight(project, PreflightScope::Lane(lane.clone()), cx);
        let this = self.clone();
        let project = project.to_string();
        let lane = lane.clone();
        cx.spawn(async move |cx| {
            let verified = verify.await;
            cx.update(|cx| {
                let mut problems = Vec::new();
                let text = reading.text();
                if !text.is_empty() {
                    problems.push(text);
                }
                if let Err(found) = verified {
                    problems.push(problems_text(&found));
                }
                let found = problems.join("; ");
                this.0
                    .lanes
                    .borrow_mut()
                    .insert((project.clone(), lane.to_string()), found.clone());
                if found.is_empty() {
                    this.0.sources.reevaluate(&project, &lane, cx);
                    return;
                }
                let next_check = rfc3339(this.0.sources.now() + settings(cx).recheck);
                if let Some(writer) = this.0.sources.writer(&project, cx) {
                    crate::lane_waits::note_probe(&writer, &lane, &found, &next_check);
                }
            })
        })
    }

    /// What the last probe of `lane` found, as a person is told.
    pub fn lane_status(&self, project: &str, lane: &str) -> String {
        match self
            .0
            .lanes
            .borrow()
            .get(&(project.to_string(), lane.to_string()))
        {
            Some(found) if !found.is_empty() => {
                format!("Lane {lane} still waits on the environment: {found}")
            }
            Some(_) => format!("Lane {lane} passed its probe; the lanes evaluate it again."),
            None => format!("Rechecked lane {lane}."),
        }
    }

    /// The step of a lane's environment wait after one more check (its `tries`-th): what its
    /// places read and, for a disk below its floor, the cleanup run before the lanes check it
    /// again. Resolves to what the row should say: the reading, and the text that hands it to a
    /// person when a run would be asked.
    pub fn lane_wait_checked(
        &self,
        project: &str,
        lane: &LaneId,
        tries: u32,
        cx: &mut App,
    ) -> Task<LaneCheck> {
        let reading = self.lane_reading(project, lane, cx);
        if !reading.mounts.is_empty() {
            let text = reading.text();
            return Task::ready(LaneCheck {
                reading: Some(text.clone()),
                ask: Some(text),
            });
        }
        let Some(miss) = reading.floor.clone() else {
            return Task::ready(LaneCheck::default());
        };
        let settings = settings(cx);
        let tries_allowed = settings.cleanup_tries.max(1);
        if tries > tries_allowed {
            return Task::ready(LaneCheck {
                reading: Some(reading.text()),
                ask: Some(floor_text(
                    &miss,
                    &format!("cleanup ran {tries_allowed} times"),
                )),
            });
        }
        if !Self::may_clean(project, cx) {
            // No cleanup runs here, so this check is no try: the row's count goes back down.
            if let Some(writer) = self.0.sources.writer(project, cx) {
                crate::lane_waits::uncount_try(&writer, lane);
            }
            return Task::ready(LaneCheck {
                reading: Some(format!(
                    "{}; no cleanup ran: this process does not run the timers of {project}",
                    reading.text()
                )),
                ask: None,
            });
        }
        // A cancelled cleanup is no try: the row's count goes back down.
        let on_cancel: Box<dyn FnOnce(&mut App)> = {
            let this = self.clone();
            let (project, lane) = (project.to_string(), lane.clone());
            Box::new(move |cx| {
                if let Some(writer) = this.0.sources.writer(&project, cx) {
                    crate::lane_waits::uncount_try(&writer, &lane);
                }
            })
        };
        let cleaning = self.cleanup(project, lane, on_cancel, cx);
        let this = self.clone();
        let project = project.to_string();
        let lane = lane.clone();
        cx.spawn(async move |cx| {
            let outcome = cleaning.await;
            cx.update(|cx| {
                let reading = this.lane_reading(&project, &lane, cx);
                let Some(miss) = reading.floor.clone() else {
                    this.0.sources.reevaluate(&project, &lane, cx);
                    return LaneCheck::default();
                };
                let ask = match outcome {
                    Some(HookOutcome::NotDeclared) => {
                        Some(floor_text(&miss, "no cleanup hook to run"))
                    }
                    // Stopped by a handover: no try was counted.
                    None => None,
                    _ if tries >= tries_allowed => Some(floor_text(
                        &miss,
                        &format!(
                            "cleanup ran {tries} {}",
                            if tries == 1 { "time" } else { "times" }
                        ),
                    )),
                    _ => None,
                };
                LaneCheck {
                    reading: Some(reading.text()),
                    ask,
                }
            })
        })
    }

    /// An environment alert (D19): a run's or a lane's wait is rechecked now through the
    /// participant, as `wait: probe now` does; a location's mounts and floor are read now.
    pub fn alert(&self, project: &str, alert: EnvAlert, cx: &mut App) -> Task<Result<String>> {
        let target = match alert.target {
            AlertTarget::Run(run) => ProbeTarget::Run(run),
            AlertTarget::Lane(lane) => ProbeTarget::Lane(lane),
            AlertTarget::Location(path) => {
                let floors = self.0.sources.floors(project, cx);
                let drives = self.0.sources.drives(project, cx);
                let reading = PlaceReading {
                    mounts: self.mount_problems(project, std::slice::from_ref(&path), cx),
                    floor: self.floor_miss(&path, Self::profile_floor(&path, &floors, &drives)),
                };
                let text = reading.text();
                let message = if text.is_empty() {
                    format!("{} is fine ({})", path.display(), alert.reason)
                } else {
                    log::warn!("unattended: {} ({}): {text}", path.display(), alert.reason);
                    text
                };
                return Task::ready(Ok(message));
            }
        };
        match crate::participant(cx) {
            Some(participant) => participant.probe_now(project, target, cx),
            None => Task::ready(Err(anyhow!("unattended runs are not running here"))),
        }
    }
}

/// What a lane's environment wait row says after a check.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaneCheck {
    pub reading: Option<String>,
    /// Set when a run would be asked: the lane is marked "needs you" (it is still rechecked).
    pub ask: Option<String>,
}

/// The problems of a refused preflight, one line each, with their hints.
pub fn problems_text(problems: &[Problem]) -> String {
    problems
        .iter()
        .map(|problem| match &problem.hint {
            Some(hint) => format!("{} ({hint})", problem.message),
            None => problem.message.clone(),
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn outcome_text(outcome: &HookOutcome) -> String {
    match outcome {
        HookOutcome::NotDeclared => "no cleanup hook".to_string(),
        HookOutcome::Done => "done".to_string(),
        HookOutcome::Failed(message) => format!("failed: {message}"),
    }
}

/// The program a node of `language` runs with.
fn interpreter(language: &str) -> &str {
    match language {
        "python" => "python3",
        other => other,
    }
}

/// Whether `location` is a directory this process can write in (a file is made and removed).
pub fn writable_location(location: &Path) -> Result<(), String> {
    let dir = location
        .ancestors()
        .find(|ancestor| ancestor.is_dir())
        .ok_or_else(|| format!("{} does not exist", location.display()))?;
    let probe = dir.join(format!(".bongos-write-probe-{}", std::process::id()));
    match std::fs::write(&probe, b"") {
        Ok(()) => {
            std::fs::remove_file(&probe).ok();
            Ok(())
        }
        Err(error) => Err(format!("{} is not writable: {error}", dir.display())),
    }
}

impl EnvironmentProbe for EnvironmentHandler {
    fn action_for(&self, failure: &Failure) -> WaitAction {
        action_for(failure.reason, None, &self.wait_settings())
    }

    fn wait_for(&self, due: &WaitDue<'_>) -> EnvWait {
        if due.failure.reason == FailureReason::UsageLimit
            && let Some(coordinator) = self.usage()
        {
            return coordinator.wait_for(due);
        }
        let mut wait = EnvWait::for_failure(
            due.failure,
            action_for(due.failure.reason, due.declared, &self.wait_settings()),
            due.now,
        );
        if wait.action != WaitAction::Ask {
            wait.next_check = Some(rfc3339(self.0.sources.now() + self.wait_settings().recheck));
        }
        wait
    }

    fn checks(&self, wait: &EnvWait) -> bool {
        match wait.reason {
            FailureReason::UsageLimit => wait.action != WaitAction::Ask && self.usage().is_some(),
            FailureReason::CheckNoVerdict | FailureReason::PoolUnavailable => false,
            _ => true,
        }
    }

    fn recheck(&self, run: &str, key: &WaitKey, wait: &EnvWait, cx: &mut App) -> Task<Recheck> {
        if wait.reason == FailureReason::UsageLimit {
            return match self.usage() {
                Some(coordinator) => {
                    let waits = UsageWaits::with_log(coordinator, self.0.runs.clone());
                    let checking = waits.recheck(run, key, wait, cx);
                    self.held_for_pools(run, key, checking, cx)
                }
                None => Task::ready(Recheck::Still("no usage coordinator here".to_string())),
            };
        }
        let checking = self.recheck_run(run, key, wait, cx);
        self.held_for_pools(run, key, checking, cx)
    }
}

impl EnvironmentHandler {
    /// A recheck that found the environment fine clears the wait only once the pools the run
    /// let go while it waited are held again; meanwhile it reads "waiting for pool <name>".
    fn held_for_pools(
        &self,
        run: &str,
        key: &WaitKey,
        checking: Task<Recheck>,
        cx: &mut App,
    ) -> Task<Recheck> {
        let project = self.0.runs.facts(run, key, cx).map(|facts| facts.project);
        let (Some(project), Some(keeper)) = (project, crate::wait_keeping::keeper(cx)) else {
            return checking;
        };
        let run = run.to_string();
        let key = key.clone();
        cx.spawn(async move |cx| match checking.await {
            Recheck::Clear => cx.update(|cx| match keeper.before_clear(&project, &run, &key, cx) {
                Some(waiting) => Recheck::Still(waiting),
                None => Recheck::Clear,
            }),
            still => {
                keeper.not_clear(&run, &key);
                still
            }
        })
    }

    /// The settings as last read: the engine asks for a wait with itself locked and no app at
    /// hand, so the handler keeps a copy, refreshed at each install.
    fn wait_settings(&self) -> EnvSettings {
        self.0.settings.get()
    }

    fn usage(&self) -> Option<crate::usage_waits::UsageCoordinator> {
        self.0.usage.borrow().clone()
    }

    /// Takes the settings and the usage coordinator of `cx` for the engine's locked calls.
    pub fn refresh(&self, cx: &App) {
        self.0.settings.set(settings(cx));
        *self.0.usage.borrow_mut() = usage_waits::coordinator(cx);
    }
}

/// Holds a node before its process starts while a drive its run worktree is on is not mounted,
/// or that disk, or a lane location with a floor, is below its floor (D3).
pub struct EnvGate;

impl NodeStartGate for EnvGate {
    fn before_node(&self, run: &str, key: &NodeKey, _node: &Node, cx: &mut App) -> Task<NodeGo> {
        if !crate::is_enabled(cx) {
            return Task::ready(NodeGo::Go);
        }
        let Some(handler) = handler(cx) else {
            return Task::ready(NodeGo::Go);
        };
        Task::ready(handler.gate(run, key, cx))
    }
}

impl EnvironmentHandler {
    /// The start gate's answer for `key` of `run`: the mounts of its worktree and the floors of
    /// its worktree and of the lane's locations.
    pub fn gate(&self, run: &str, key: &NodeKey, cx: &App) -> NodeGo {
        let wait_key = Some(key.clone());
        let Some(facts) = self.0.runs.facts(run, &wait_key, cx) else {
            return NodeGo::Go;
        };
        let worktree_only = RunFacts {
            lane_dirs: BTreeMap::new(),
            lane: None,
            ..facts.clone()
        };
        let mut reading = self.run_reading(&worktree_only, cx);
        if reading.floor.is_none() {
            // The lane's floor locations (its target, say) count before each node too.
            reading.floor = self.run_reading(&facts, cx).floor;
        }
        if !reading.mounts.is_empty() {
            return NodeGo::Wait(Failure::new(
                FailureReason::MountMissing,
                Some(key.clone()),
                reading.mounts.join("; "),
            ));
        }
        match reading.floor {
            Some(_) => NodeGo::Wait(Failure::new(
                FailureReason::DiskBelowFloor,
                Some(key.clone()),
                reading.text(),
            )),
            None => NodeGo::Go,
        }
    }
}

/// The workflow engine's runs.
pub struct EngineRunLog;

impl RunLog for EngineRunLog {
    fn facts(&self, run: &str, key: &WaitKey, cx: &App) -> Option<RunFacts> {
        let engine = cx.try_global::<WorkflowEngine>()?.clone();
        let project = engine.run_project_id(run)?;
        let lifecycle = engine.lifecycle();
        let record = lifecycle.record(run)?;
        let lane = record
            .lane
            .as_ref()
            .and_then(|lane| LaneId::parse(&lane.id));
        let worktree = lifecycle
            .worktree(run)
            .map(|worktree| {
                if worktree.path.as_os_str().is_empty() {
                    worktree.run_dir.clone()
                } else {
                    worktree.path.clone()
                }
            })
            .filter(|path| !path.as_os_str().is_empty())
            .or_else(|| lifecycle.run_dir(run).map(Path::to_path_buf));
        let lane_dirs = record.lane_dirs.clone();
        let cleanups = lifecycle
            .state(run)
            .and_then(|state| state.env_cleanups.get(key).copied())
            .unwrap_or(0);
        let node = key.as_ref().and_then(|key| {
            let definition = lifecycle.runtime().definition(run)?;
            let node = definition.node(&key.node)?;
            Some((
                node.kind.value == NodeKind::Agent,
                node.language.clone(),
                bongos_workflow::lifecycle::agent_of(definition, node),
            ))
        });
        Some(RunFacts {
            project,
            lane,
            worktree,
            lane_dirs,
            cleanups,
            agent: node.as_ref().is_some_and(|(agent, _, _)| *agent),
            language: node.and_then(|(_, language, _)| language),
        })
    }

    fn record_cleanup(&self, run: &str, key: &WaitKey, try_n: u32, outcome: String, cx: &mut App) {
        let Some(engine) = cx.try_global::<WorkflowEngine>().cloned() else {
            return;
        };
        if let Err(refusal) = engine.record_cleanup(&run.to_string(), key, try_n, outcome, cx) {
            log::warn!("unattended: recording a cleanup of run {run}: {refusal}");
        }
    }

    fn ask(&self, run: &str, key: &WaitKey, text: String, cx: &mut App) {
        let Some(engine) = cx.try_global::<WorkflowEngine>().cloned() else {
            return;
        };
        if let Err(refusal) = engine.ask_wait(&run.to_string(), key, text, cx) {
            log::warn!("unattended: run {run}: {refusal}");
        }
    }

    fn usage_facts(&self, run: &str, key: &WaitKey, cx: &App) -> Option<UsageFacts> {
        let engine = cx.try_global::<WorkflowEngine>()?;
        let lifecycle = engine.lifecycle();
        let state = lifecycle.state(run)?;
        let runner = key
            .as_ref()
            .and_then(|key| state.usage_limits.get(key))
            .map_or(RUNNER_NAME.to_string(), |stop| stop.runner.clone());
        Some(UsageFacts {
            waited_before: state.usage_wait_seconds,
            runner,
        })
    }

    fn record_usage_probe(&self, run: &str, ok: bool, cost_usd: f64, cx: &mut App) {
        let Some(engine) = cx.try_global::<WorkflowEngine>().cloned() else {
            return;
        };
        if let Err(refusal) = engine.record_usage_probe(&run.to_string(), ok, cost_usd, cx) {
            log::warn!("unattended: recording the usage probe of run {run}: {refusal}");
        }
    }
}

/// The agent a node of `definition` runs, for the usage gate.
pub fn node_agent(run: &str, node: &Node, cx: &App) -> AgentKind {
    if let Some(agent) = node.settings.agent {
        return agent;
    }
    cx.try_global::<WorkflowEngine>()
        .and_then(|engine| {
            engine
                .lifecycle()
                .runtime()
                .definition(run)
                .and_then(|definition| definition.defaults.agent)
        })
        .unwrap_or(AgentKind::Claude)
}

/// The system, the active project profile, the lanes and the hooks of this process.
pub struct SystemSources;

pub(crate) fn repo_writer(project: &str, cx: &App) -> Option<Arc<StateWriter>> {
    OpenProjectRepos::listed(cx)
        .into_iter()
        .map(|loaded| loaded.repo().clone())
        .find(|repo| repo.location().id == project)
        .and_then(|repo| repo.state().and_then(|state| state.writer()).cloned())
}

impl EnvSources for SystemSources {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }

    fn free_bytes(&self, path: &Path) -> Option<u64> {
        bongos_project_profile::machine_facts::fake_free_bytes()
            .or_else(|| bongos_workflow::worktrees::disk_free_bytes(path))
    }

    fn mounts(&self) -> &dyn MountTable {
        &SystemMounts
    }

    fn drives(&self, project: &str, cx: &App) -> Vec<ProfileDrive> {
        ProjectProfiles::try_global(cx)
            .map(|profiles| profiles.expected_drives(project))
            .unwrap_or_default()
    }

    fn floors(&self, project: &str, cx: &App) -> Vec<ProfileFloor> {
        ProjectProfiles::try_global(cx)
            .map(|profiles| profiles.location_floors(project))
            .unwrap_or_default()
    }

    fn lane_locations(&self, project: &str, lane: &LaneId, cx: &App) -> Vec<(String, PathBuf)> {
        let Some(profiles) = ProjectProfiles::try_global(cx) else {
            return Vec::new();
        };
        let prefix = format!("{lane}:");
        let mut out: Vec<(String, PathBuf)> = Vec::new();
        let floors = profiles
            .location_floors(project)
            .into_iter()
            .map(|floor| (floor.name, floor.path));
        for (name, path) in floors.chain(profiles.sample_locations(project)) {
            if let Some(name) = name.strip_prefix(&prefix)
                && !out.iter().any(|(known, _)| known == name)
            {
                out.push((name.to_string(), path));
            }
        }
        out
    }

    fn lane_floor(&self, project: &str, lane: &LaneId, name: &str, cx: &App) -> Option<u64> {
        LaneProfiles::source(cx)?.floor(project, lane, name)
    }

    fn run_floor(&self, cx: &App) -> Option<u64> {
        WorkflowsSettings::try_get(cx)
            .map(|settings| settings.min_free_disk_mb.saturating_mul(1024 * 1024))
            .filter(|floor| *floor > 0)
    }

    fn preflight(
        &self,
        project: &str,
        scope: PreflightScope,
        cx: &mut App,
    ) -> Task<Result<(), Vec<Problem>>> {
        match ProjectProfiles::try_global(cx).cloned() {
            Some(profiles) => profiles.preflight(project, scope, cx),
            None => Task::ready(Ok(())),
        }
    }

    fn writer(&self, project: &str, cx: &App) -> Option<Arc<StateWriter>> {
        repo_writer(project, cx)
    }

    fn run_cleanup(&self, project: &str, lane: &LaneId, cx: &mut App) -> Task<HookOutcome> {
        match bongos_pools::hooks(cx) {
            Some(hooks) => hooks.run(project, lane, CLEANUP_POINT, cx),
            None => Task::ready(HookOutcome::NotDeclared),
        }
    }

    fn reevaluate(&self, project: &str, lane: &LaneId, cx: &mut App) {
        let lanes = cx
            .try_global::<bongos_lanes::WindowLanes>()
            .and_then(|lanes| lanes.0.clone())
            .filter(|lanes| lanes.parts.host.project_id() == project);
        match lanes {
            Some(lanes) => lanes.reevaluate(lane, cx),
            None => log::debug!("unattended: no lanes of {project} run here to evaluate {lane}"),
        }
    }

    fn agent_ready(&self, cx: &App) -> Result<(), String> {
        let engine = cx
            .try_global::<WorkflowEngine>()
            .ok_or_else(|| "no workflow engine runs here".to_string())?;
        match engine.runner_inputs().snapshot().claude {
            Some(Ok(_)) => Ok(()),
            Some(Err(error)) => Err(error.to_string()),
            None => Err(format!("{RUNNER_NAME} was not checked yet")),
        }
    }

    fn on_path(&self, program: &str) -> bool {
        let Some(path) = std::env::var_os("PATH") else {
            return false;
        };
        std::env::split_paths(&path).any(|dir| dir.join(program).is_file())
    }

    fn network_probe(&self, cx: &mut App) -> Task<bool> {
        match usage_waits::coordinator(cx) {
            Some(coordinator) => {
                let probing = coordinator.prober().probe(RUNNER_NAME, cx);
                cx.background_spawn(async move { probing.await.ok })
            }
            None => Task::ready(false),
        }
    }
}
