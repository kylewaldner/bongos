//! Steps parked on a prerequisite (feature 53): the writer re-evaluates each open wait and clears
//! it once its target arrives.
//!
//! The engine parks a step whose result reports `bongos_prerequisite` (no process, no session,
//! no run slot; not a failure). Here, in the writer and only where the unattended participant
//! runs a project's timers, every open wait is resolved again
//! ([`bongos_unattended_model::prereq::resolve`]) over the work tree and the facts of owner
//! records and the target's runs:
//! - when a run changes (the parked run itself, so a target that is already there reruns the
//!   step at once, and a run of a target),
//! - when the project's state store changes a task under a target or the `lanes` namespace,
//! - at every recheck tick (`wait.recheck_seconds`) and at `wait: probe now`,
//! - and as the participant starts, before any timer.
//!
//! A wait that resolves `Reached` asks for its released pools again and, once they are held,
//! clears: the step resumes its agent session told "The prerequisite <goal> has reached <point>;
//! its result is <result>. Continue." (or reruns with that text, or from its start for a program
//! node). A re-evaluation that cannot read the work tree keeps the wait for the next trigger.
//! What is done about a wait that cannot arrive is not decided here.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;

use bongos_lanes_model::{LaneId, LanesState, OwnerState};
use bongos_unattended_model::prereq::{
    ArrivalFacts, Resolved, TargetRun, arrival_text, resolve, target_goal,
};
use bongos_work_model::store::WorkTree;
use bongos_workflow::{PrereqGoals, WorkflowEngine};
use bongos_workflow_model::{NodeKey, PrereqWait, RunState};
use futures::StreamExt as _;
use gpui::{App, AppContext as _, Global, Task};

/// The `max_prereq_reports` a run takes until the settings are read.
pub const DEFAULT_MAX_REPORTS: u32 = 3;

/// One run as the re-evaluation reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct RunFacts {
    pub run: String,
    /// The run's task id; empty for a run with no task.
    pub task: String,
    /// When the run was created (RFC 3339), which tells a task's latest run.
    pub created: String,
    /// The run's lane, for a lane job.
    pub lane: Option<String>,
    pub state: RunState,
}

/// What the re-evaluation reads and does; [`SystemPrereqSources`] in the app, fakes in tests.
pub trait PrereqSources {
    /// The work tree (the verified tree joined with state); `None` when it cannot be read now.
    fn tree(&self, cx: &App) -> Option<Arc<WorkTree>>;
    /// The live runs of `project`.
    fn runs(&self, project: &str, cx: &App) -> Vec<RunFacts>;
    /// The project's lanes and owners; `None` when there are none to read.
    fn lanes(&self, project: &str, cx: &App) -> Option<LanesState>;
    /// `unattended.max_prereq_reports`.
    fn max_reports(&self, cx: &App) -> u32;
    /// Ends the wait of `run` at `key`, the step told `text`; `Err` says why it did not.
    fn clear(&self, run: &str, key: &NodeKey, text: &str, cx: &mut App) -> Result<(), String>;
}

struct Inner {
    sources: Rc<dyn PrereqSources>,
    /// The waits whose clear is under way (pools being asked for again), by run and key: a
    /// second trigger meanwhile starts no second clear.
    clearing: RefCell<BTreeSet<(String, NodeKey)>>,
}

/// The writer's re-evaluation of prerequisite waits (see the module documentation).
#[derive(Clone)]
pub struct PrereqWaits(Rc<Inner>);

struct Installed(PrereqWaits);

impl Global for Installed {}

/// The prerequisite waits of this process, once unattended runs turned on.
pub fn prereq_waits(cx: &App) -> Option<PrereqWaits> {
    cx.try_global::<Installed>()
        .map(|installed| installed.0.clone())
}

/// Makes `waits` this process's.
pub fn install(waits: PrereqWaits, cx: &mut App) {
    cx.set_global(Installed(waits));
}

/// Names a prerequisite's target in its wait as the wait starts, from the work tree.
pub fn register(cx: &mut App) {
    PrereqGoals::set(
        |_run, report, cx| {
            SystemPrereqSources
                .tree(cx)
                .map(|tree| target_goal(&tree, &report.target, report.todo.as_deref()))
                .unwrap_or_default()
        },
        cx,
    );
}

impl PrereqWaits {
    pub fn new(sources: Rc<dyn PrereqSources>) -> Self {
        Self(Rc::new(Inner {
            sources,
            clearing: RefCell::default(),
        }))
    }

    /// Over the work store, the engine and the state stores of this process.
    pub fn system() -> Self {
        Self::new(Rc::new(SystemPrereqSources))
    }

    /// Resolves every open wait of `project`'s runs again; the task resolves once every clear it
    /// began is recorded.
    pub fn reevaluate_project(&self, project: &str, cx: &mut App) -> Task<()> {
        self.reevaluate(project, |_, _| true, cx)
    }

    /// Resolves the open waits of `run` again.
    pub fn reevaluate_run(&self, project: &str, run: &str, cx: &mut App) -> Task<()> {
        self.reevaluate(project, |facts, _| facts.run == run, cx)
    }

    /// Resolves again the open waits of `project` whose target subtree holds one of `tasks`,
    /// every one when `lanes` (an owner or lane changed), and those of a run of one of `tasks`.
    pub fn reevaluate_touching(
        &self,
        project: &str,
        tasks: &BTreeSet<String>,
        lanes: bool,
        cx: &mut App,
    ) -> Task<()> {
        if !lanes && tasks.is_empty() {
            return Task::ready(());
        }
        self.reevaluate(
            project,
            |facts, tree| {
                lanes
                    || tasks.contains(&facts.task)
                    || facts.state.prereq_waits.values().any(|wait| {
                        tasks
                            .iter()
                            .any(|task| tree.is_ancestor(&wait.target, task))
                    })
            },
            cx,
        )
    }

    fn reevaluate(
        &self,
        project: &str,
        pick: impl Fn(&RunFacts, &WorkTree) -> bool,
        cx: &mut App,
    ) -> Task<()> {
        let runs = self.0.sources.runs(project, cx);
        if !runs.iter().any(|run| !run.state.prereq_waits.is_empty()) {
            return Task::ready(());
        }
        let Some(tree) = self.0.sources.tree(cx) else {
            log::warn!(
                "unattended: the work tree cannot be read; the prerequisite waits of {project} \
                 are kept and resolved again at the next trigger"
            );
            return Task::ready(());
        };
        let lanes = self.0.sources.lanes(project, cx).unwrap_or_default();
        let max_reports = self.0.sources.max_reports(cx);
        let target_runs = target_runs(&runs);
        let mut reached = Vec::new();
        for facts in &runs {
            if facts.state.prereq_waits.is_empty() || !pick(facts, &tree) {
                continue;
            }
            let base = ArrivalFacts {
                halted_owners: halted_owners(&lanes),
                lane_top: facts
                    .lane
                    .as_deref()
                    .and_then(LaneId::parse)
                    .and_then(|lane| lanes.task_of(&lane))
                    .map(|task| task.0.clone()),
                runs: target_runs.clone(),
                reports: 0,
                max_reports,
            };
            for (key, wait) in &facts.state.prereq_waits {
                let arrival = ArrivalFacts {
                    reports: facts.state.prereq_reports.get(key).copied().unwrap_or(0),
                    ..base.clone()
                };
                match resolve(wait, &tree, &facts.task, &arrival) {
                    Resolved::Reached => {
                        reached.push((facts.run.clone(), key.clone(), arrival_text(wait, &tree)))
                    }
                    Resolved::Wait(_) => {}
                    Resolved::CannotArrive(why) => log::debug!(
                        "unattended: the prerequisite of run {} at {key} cannot arrive: {why:?}",
                        facts.run
                    ),
                }
            }
        }
        let clears: Vec<Task<()>> = reached
            .into_iter()
            .map(|(run, key, text)| self.clear(project, &run, &key, text, cx))
            .collect();
        cx.background_spawn(async move {
            for clear in clears {
                clear.await;
            }
        })
    }

    /// Clears the wait of `run` at `key` whose target arrived: its released pools are asked for
    /// again and awaited, then the wait clears with `text`. A clear already under way is not
    /// begun twice; one whose pools are refused keeps the wait for the next trigger.
    fn clear(
        &self,
        project: &str,
        run: &str,
        key: &NodeKey,
        text: String,
        cx: &mut App,
    ) -> Task<()> {
        let id = (run.to_string(), key.clone());
        if !self.0.clearing.borrow_mut().insert(id.clone()) {
            return Task::ready(());
        }
        let reacquired = match crate::wait_keeping::keeper(cx) {
            Some(keeper) => keeper.reacquire_now(project, run, &Some(key.clone()), cx),
            None => Task::ready(Ok(())),
        };
        let this = self.clone();
        let run = run.to_string();
        let key = key.clone();
        // The clear goes on whoever waits for it; the returned task only reports its end.
        let (done, finished) = futures::channel::oneshot::channel::<()>();
        cx.spawn(async move |cx| {
            let reacquired = reacquired.await;
            cx.update(|cx| {
                this.0.clearing.borrow_mut().remove(&id);
                match reacquired {
                    Ok(()) => {
                        if let Err(why) = this.0.sources.clear(&run, &key, &text, cx) {
                            log::debug!("unattended: run {run} at {key}: {why}");
                        } else {
                            log::info!("unattended: run {run} at {key}: {text}");
                        }
                    }
                    Err(why) => log::warn!(
                        "unattended: the pools of run {run} at {key} were not held again ({why}); \
                         its prerequisite wait stays until the next trigger"
                    ),
                }
            });
            done.send(()).ok();
        })
        .detach();
        cx.background_spawn(async move {
            finished.await.ok();
        })
    }
}

/// The top-level tasks with a halted owner, with the lane named there.
fn halted_owners(lanes: &LanesState) -> BTreeMap<String, String> {
    lanes
        .owners
        .iter()
        .filter(|(_, owner)| owner.state == OwnerState::Halted)
        .map(|(task, owner)| {
            (
                task.0.clone(),
                owner
                    .lane
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_default(),
            )
        })
        .collect()
}

/// The runs of each task, the latest (by creation) marked.
fn target_runs(runs: &[RunFacts]) -> BTreeMap<String, Vec<TargetRun>> {
    let mut latest: BTreeMap<&str, &str> = BTreeMap::new();
    for facts in runs.iter().filter(|facts| !facts.task.is_empty()) {
        let newest = latest.entry(&facts.task).or_insert(&facts.created);
        if facts.created.as_str() > *newest {
            *newest = &facts.created;
        }
    }
    let mut by_task: BTreeMap<String, Vec<TargetRun>> = BTreeMap::new();
    for facts in runs.iter().filter(|facts| !facts.task.is_empty()) {
        by_task
            .entry(facts.task.clone())
            .or_default()
            .push(TargetRun {
                run: facts.run.clone(),
                latest: latest.get(facts.task.as_str()) == Some(&facts.created.as_str()),
                halted: facts.state.halted,
                blocked: facts
                    .state
                    .blocked
                    .values()
                    .next()
                    .map(|stop| stop.id.clone()),
                waits_on: facts
                    .state
                    .prereq_waits
                    .values()
                    .map(|wait: &PrereqWait| wait.target.clone())
                    .collect(),
            });
    }
    by_task
}

/// Follows `project`'s state store while the writer participant runs its timers: a change of a
/// task or of the `lanes` namespace resolves again the waits it may concern. Ends when dropped
/// (at a drain).
pub(crate) fn watch_state(project: &str, cx: &mut App) -> Option<Task<()>> {
    let writer = crate::env::repo_writer(project, cx)?;
    let mut events = writer.subscribe();
    let project = project.to_string();
    Some(cx.spawn(async move |cx| {
        while let Some(event) = events.next().await {
            let bongos_project_repo::StateEvent::Changed {
                task_ids,
                namespaces,
                ..
            } = event;
            let tasks: BTreeSet<String> = task_ids.into_iter().collect();
            let lanes = namespaces
                .iter()
                .any(|namespace| namespace == bongos_lanes::LANES_NAMESPACE);
            cx.update(|cx| {
                if let Some(waits) = prereq_waits(cx) {
                    waits
                        .reevaluate_touching(&project, &tasks, lanes, cx)
                        .detach();
                }
            });
        }
    }))
}

/// A run of this process's engine changed: the waits of that run, and those whose target holds
/// its task, are resolved again, where the participant runs the project's timers.
pub fn run_changed(run: &str, cx: &mut App) {
    let Some(waits) = prereq_waits(cx) else {
        return;
    };
    let Some(engine) = cx.try_global::<WorkflowEngine>().cloned() else {
        return;
    };
    let Some(project) = engine.run_project_id(run) else {
        return;
    };
    if !crate::participant(cx).is_some_and(|participant| participant.is_running(&project)) {
        return;
    }
    let task = engine
        .lifecycle()
        .record(run)
        .map(|record| record.task_id.clone())
        .unwrap_or_default();
    waits.reevaluate_run(&project, run, cx).detach();
    if !task.is_empty() {
        waits
            .reevaluate_touching(&project, &BTreeSet::from([task]), false, cx)
            .detach();
    }
}

/// The work store, the engine and the state stores of this process.
pub struct SystemPrereqSources;

impl PrereqSources for SystemPrereqSources {
    fn tree(&self, cx: &App) -> Option<Arc<WorkTree>> {
        bongos_work::WorkStore::global(cx).and_then(|store| store.read(cx).snapshot())
    }

    fn runs(&self, project: &str, cx: &App) -> Vec<RunFacts> {
        let (Some(engine), Some(repo)) = (
            cx.try_global::<WorkflowEngine>(),
            crate::engine_waits::repo_of(project, cx),
        ) else {
            return Vec::new();
        };
        let runs = engine.live_runs_under(&repo.location().files);
        let lifecycle = engine.lifecycle();
        runs.into_iter()
            .filter_map(|run| {
                let record = lifecycle.record(&run)?;
                Some(RunFacts {
                    task: record.task_id.clone(),
                    created: record.created.clone(),
                    lane: record.lane.as_ref().map(|lane| lane.id.clone()),
                    state: lifecycle.state(&run)?,
                    run,
                })
            })
            .collect()
    }

    fn lanes(&self, project: &str, cx: &App) -> Option<LanesState> {
        let writer = crate::env::repo_writer(project, cx)?;
        match writer.read(bongos_lanes::read_state) {
            Ok(state) => Some(state),
            Err(error) => {
                log::warn!("unattended: reading the lanes of {project}: {error:#}");
                None
            }
        }
    }

    fn max_reports(&self, cx: &App) -> u32 {
        use settings::Settings as _;
        crate::UnattendedRunsSettings::try_get(cx)
            .map_or(DEFAULT_MAX_REPORTS, |settings| settings.max_prereq_reports)
    }

    fn clear(&self, run: &str, key: &NodeKey, text: &str, cx: &mut App) -> Result<(), String> {
        let engine = cx
            .try_global::<WorkflowEngine>()
            .cloned()
            .ok_or_else(|| "no workflow engine runs here".to_string())?;
        engine
            .clear_prereq_wait(&run.to_string(), key, text, cx)
            .map_err(|refusal| refusal.to_string())
    }
}
