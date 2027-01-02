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
//!
//! A wait that resolves `Wait` is put to the registered [`ArrivalClassifiers`], the first that
//! answers deciding; with none (as this crate ships) it waits on work. A wait that cannot arrive
//! (`resolve`'s closed set, or a classifier's `CannotArrive`) stays parked and is never failed:
//! `PrereqCannotArrive` is appended to the run log unless its last one for the wait says the
//! same, and a person gets one notice (the `notified/` row of the wait keeps it to one, across
//! restarts too). A classifier's `NeedsYou` gets the notice and appends nothing. How each wait
//! stands now is kept here, in memory: a later `Wait` shows the wait as waiting on work again with
//! no event, and after a restart the run log's last `PrereqCannotArrive` stands until the first
//! re-evaluation. A person ends such a wait by answering it (the host command `wait` `Unblock`,
//! which clears it `by: Person`), by recovering the target, or by cancelling the run.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;

use bongos_lanes_model::{LaneId, LanesState, OwnerState};
use bongos_unattended_model::prereq::{
    Arrival, ArrivalFacts, CannotArrive, PrereqWaitInfo, Resolved, TargetRun, arrival_text,
    resolve, target_goal,
};
use bongos_work_model::store::WorkTree;
use bongos_workflow::{PrereqGoals, WorkflowEngine};
use bongos_workflow_model::{Attention, NodeKey, PrereqPoint, PrereqWait, RunState};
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
    /// Records in `run`'s log that its prerequisite at `key` cannot arrive, for `why`, unless
    /// the log's last record for the wait says the same: whether it appended, or why it did not.
    fn cannot_arrive(
        &self,
        run: &str,
        key: &NodeKey,
        why: &CannotArrive,
        cx: &mut App,
    ) -> Result<bool, String>;
    /// One live run, wherever its project.
    fn run(&self, run: &str, cx: &App) -> Option<RunFacts>;
}

/// Decides how a parked step's prerequisite stands where [`resolve`] says it can still arrive:
/// `None` leaves it to the next classifier (and with none, it waits on work).
pub trait ArrivalClassifier {
    fn classify(&self, wait: &PrereqWaitInfo, cx: &App) -> Option<Arrival>;
}

/// The arrival classifiers of this process, asked in the order they were registered.
#[derive(Default, Clone)]
pub struct ArrivalClassifiers(Vec<Rc<dyn ArrivalClassifier>>);

impl Global for ArrivalClassifiers {}

impl ArrivalClassifiers {
    /// Adds `classifier`, asked after those registered before it.
    pub fn register(classifier: Rc<dyn ArrivalClassifier>, cx: &mut App) {
        cx.default_global::<Self>().0.push(classifier);
    }

    /// The first answer of a registered classifier about `wait`; `None` with none registered.
    pub fn classify(wait: &PrereqWaitInfo, cx: &App) -> Option<Arrival> {
        let classifiers = cx.try_global::<Self>()?;
        classifiers
            .0
            .iter()
            .find_map(|classifier| classifier.classify(wait, cx))
    }
}

struct Inner {
    sources: Rc<dyn PrereqSources>,
    /// The waits whose clear is under way (pools being asked for again), by run and key: a
    /// second trigger meanwhile starts no second clear.
    clearing: RefCell<BTreeSet<(String, NodeKey)>>,
    /// How each open wait stood at its last re-evaluation, by run and key, with its project.
    arrivals: RefCell<BTreeMap<(String, NodeKey), (String, Arrival)>>,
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
            arrivals: RefCell::default(),
        }))
    }

    /// How `run`'s wait at `key` (`state` being the run's) stands: as the last re-evaluation
    /// found, else as the run log last said (`PrereqCannotArrive`), else waiting on work.
    ///
    /// With the wait graph on, the log's `Other` latch is the graph's own past verdict and is
    /// not read as truth: the wait's arrival comes from the graph's classifier instead (53's own
    /// variants still count), so a broken cycle reads will arrive after a restart too.
    pub fn arrival(&self, run: &str, key: &NodeKey, state: &RunState, cx: &App) -> Arrival {
        if let Some((_, arrival)) = self
            .0
            .arrivals
            .borrow()
            .get(&(run.to_string(), key.clone()))
        {
            return arrival.clone();
        }
        let graph = crate::wait_graph_runs::enabled(cx);
        match state.prereq_cannot_arrive.get(key) {
            Some(why) if !(graph && matches!(why, CannotArrive::Other { .. })) => {
                Arrival::CannotArrive(why.clone())
            }
            _ if graph => state
                .prereq_waits
                .get(key)
                .and_then(|wait| {
                    let info = PrereqWaitInfo::new(run, "", key, wait, Arrival::WillWait);
                    ArrivalClassifiers::classify(&info, cx)
                })
                .unwrap_or(Arrival::WillWait),
            _ => Arrival::WillWait,
        }
    }

    /// The open waits of `facts`' run, with how each stands.
    pub fn infos(&self, facts: &RunFacts, cx: &App) -> Vec<PrereqWaitInfo> {
        facts
            .state
            .prereq_waits
            .iter()
            .map(|(key, wait)| {
                PrereqWaitInfo::new(
                    &facts.run,
                    &facts.task,
                    key,
                    wait,
                    self.arrival(&facts.run, key, &facts.state, cx),
                )
            })
            .collect()
    }

    /// What `facts`' run waits on: a person first (and a wait whose prerequisite cannot arrive
    /// or that a classifier hands to a person waits on one), then the environment, then work.
    pub fn attention(&self, facts: &RunFacts, cx: &App) -> Option<Attention> {
        // Halted for an approval given in a verified window elsewhere: that first.
        if let Some(halted) = crate::deferred_approvals::shown_attention(&facts.run, cx) {
            return Some(halted);
        }
        let base = facts.state.attention();
        if let Some(Attention::WaitingOnYou(_)) = base {
            return base;
        }
        let person = facts.state.prereq_waits.iter().find_map(|(key, wait)| {
            let arrival = self.arrival(&facts.run, key, &facts.state, cx);
            arrival.needs_a_person().then(|| arrival.attention(wait))
        });
        person.or(base)
    }

    /// The sources this reads.
    pub fn sources(&self) -> &Rc<dyn PrereqSources> {
        &self.0.sources
    }

    /// Over the work store, the engine and the state stores of this process.
    pub fn system() -> Self {
        Self::new(Rc::new(SystemPrereqSources))
    }

    /// Resolves every open wait of `project`'s runs again; the task resolves once every clear it
    /// began is recorded.
    pub fn reevaluate_project(&self, project: &str, cx: &mut App) -> Task<()> {
        self.reevaluate(project, |_, _| true, true, cx)
    }

    /// Resolves every open wait of `project`'s runs again at a publish of the wait graph: as
    /// [`Self::reevaluate_project`], but without poking the graph, which would publish again.
    pub fn reevaluate_published(&self, project: &str, cx: &mut App) -> Task<()> {
        self.reevaluate(project, |_, _| true, false, cx)
    }

    /// Resolves the open waits of `run` again.
    pub fn reevaluate_run(&self, project: &str, run: &str, cx: &mut App) -> Task<()> {
        self.reevaluate(project, |facts, _| facts.run == run, true, cx)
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
            true,
            cx,
        )
    }

    fn reevaluate(
        &self,
        project: &str,
        pick: impl Fn(&RunFacts, &WorkTree) -> bool,
        poke: bool,
        cx: &mut App,
    ) -> Task<()> {
        if poke {
            crate::wait_graph_runs::poke(project, cx);
        }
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
        self.forget_gone(project, &runs);
        let mut reached = Vec::new();
        let mut decided = Vec::new();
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
                let arrival = match resolve(wait, &tree, &facts.task, &arrival) {
                    Resolved::Reached => {
                        reached.push((facts.run.clone(), key.clone(), arrival_text(wait, &tree)));
                        continue;
                    }
                    Resolved::Wait(_) => {
                        let info = PrereqWaitInfo::new(
                            &facts.run,
                            &facts.task,
                            key,
                            wait,
                            Arrival::WillWait,
                        );
                        ArrivalClassifiers::classify(&info, cx).unwrap_or(Arrival::WillWait)
                    }
                    Resolved::CannotArrive(why) => Arrival::CannotArrive(why),
                };
                decided.push((facts.run.clone(), key.clone(), wait.clone(), arrival));
            }
        }
        for (run, key, wait, arrival) in decided {
            self.settle(project, &run, &key, &wait, arrival, cx);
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

    /// Forgets how the waits of `project` stood that are no longer open in `runs`.
    fn forget_gone(&self, project: &str, runs: &[RunFacts]) {
        let open: BTreeSet<(String, NodeKey)> = runs
            .iter()
            .flat_map(|facts| {
                facts
                    .state
                    .prereq_waits
                    .keys()
                    .map(|key| (facts.run.clone(), key.clone()))
            })
            .collect();
        self.0
            .arrivals
            .borrow_mut()
            .retain(|id, (of, _)| of != project || open.contains(id));
    }

    /// Records how `run`'s wait at `key` stands now. One that cannot arrive is appended to the
    /// run log (unless its last record says the same); one that needs a person gets its one
    /// notice. A write that fails leaves both to the next trigger; the wait itself never changes
    /// for it.
    fn settle(
        &self,
        project: &str,
        run: &str,
        key: &NodeKey,
        wait: &PrereqWait,
        arrival: Arrival,
        cx: &mut App,
    ) {
        if let Arrival::CannotArrive(why) = &arrival {
            match self.0.sources.cannot_arrive(run, key, why, cx) {
                Ok(true) => log::info!(
                    "unattended: the prerequisite of run {run} at {key} cannot arrive: {}",
                    why.reason(&wait.target_name())
                ),
                Ok(false) => {}
                Err(refused) => {
                    log::warn!(
                        "unattended: recording that the prerequisite of run {run} at {key} \
                         cannot arrive: {refused}"
                    );
                    return;
                }
            }
        }
        if arrival.needs_a_person()
            && let Some(keeper) = crate::wait_keeping::keeper(cx)
        {
            let text = arrival.attention(wait);
            keeper.notice_person(
                project,
                run,
                &Some(key.clone()),
                &wait.since,
                text.text(),
                cx,
            );
        }
        self.0.arrivals.borrow_mut().insert(
            (run.to_string(), key.clone()),
            (project.to_string(), arrival),
        );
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
        .read(|view| view.record(run).map(|record| record.task_id.clone()))
        .unwrap_or_default();
    waits.reevaluate_run(&project, run, cx).detach();
    if !task.is_empty() {
        waits
            .reevaluate_touching(&project, &BTreeSet::from([task]), false, cx)
            .detach();
    }
}

/// `run` as `engine` has it loaded.
fn run_facts(engine: &WorkflowEngine, run: String) -> Option<RunFacts> {
    engine.read(|view| {
        let record = view.record(&run)?;
        Some(RunFacts {
            task: record.task_id.clone(),
            created: record.created.clone(),
            lane: record.lane.as_ref().map(|lane| lane.id.clone()),
            state: view.state(&run)?,
            run: run.clone(),
        })
    })
}

/// What one run waits on, for a watcher that must not take a wait for a stall.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitInfo {
    /// A step parked on a prerequisite (the first, by key, when several are).
    Prerequisite {
        key: NodeKey,
        target: String,
        point: PrereqPoint,
        since: String,
        arrival: Arrival,
    },
    /// Any other wait: on a person or the environment.
    Other(Attention),
}

/// What other features read of unattended runs.
#[derive(Clone)]
pub struct UnattendedRuns(PrereqWaits);

impl UnattendedRuns {
    /// This process's, once unattended runs turned on.
    pub fn global(cx: &App) -> Option<Self> {
        prereq_waits(cx).map(Self)
    }

    pub fn new(waits: PrereqWaits) -> Self {
        Self(waits)
    }

    /// The prerequisite waits this reads.
    pub(crate) fn waits(&self) -> &PrereqWaits {
        &self.0
    }

    /// What `run` waits on, if anything: a prerequisite first, else what its attention says.
    pub fn waiting(&self, run: &str, cx: &App) -> Option<WaitInfo> {
        let facts = self.0.sources().run(run, cx)?;
        if let Some((key, wait)) = facts.state.prereq_waits.iter().next() {
            return Some(WaitInfo::Prerequisite {
                key: key.clone(),
                target: wait.target_ref(),
                point: wait.point,
                since: wait.since.clone(),
                arrival: self.0.arrival(&facts.run, key, &facts.state, cx),
            });
        }
        facts.state.attention().map(WaitInfo::Other)
    }

    /// Every step of `project`'s live runs parked on a prerequisite, with how each stands.
    pub fn prerequisite_waits(&self, project: &str, cx: &App) -> Vec<PrereqWaitInfo> {
        self.0
            .sources()
            .runs(project, cx)
            .iter()
            .flat_map(|facts| self.0.infos(facts, cx))
            .collect()
    }

    /// What `run` waits on, with how its prerequisite waits stand now (see
    /// [`PrereqWaits::attention`]).
    pub fn attention(&self, run: &str, cx: &App) -> Option<Attention> {
        self.0.attention(&self.0.sources().run(run, cx)?, cx)
    }
}

/// The work store, the engine and the state stores of this process.
pub struct SystemPrereqSources;

impl PrereqSources for SystemPrereqSources {
    fn tree(&self, cx: &App) -> Option<Arc<WorkTree>> {
        bongos_work_engine::WorkStore::global(cx).and_then(|store| store.read(cx).snapshot())
    }

    fn runs(&self, project: &str, cx: &App) -> Vec<RunFacts> {
        let (Some(engine), Some(repo)) = (
            cx.try_global::<WorkflowEngine>(),
            crate::engine_waits::repo_of(project, cx),
        ) else {
            return Vec::new();
        };
        let runs = engine.live_runs_under(&repo.location().files);
        runs.into_iter()
            .filter_map(|run| run_facts(engine, run))
            .collect()
    }

    fn run(&self, run: &str, cx: &App) -> Option<RunFacts> {
        run_facts(cx.try_global::<WorkflowEngine>()?, run.to_string())
    }

    fn cannot_arrive(
        &self,
        run: &str,
        key: &NodeKey,
        why: &CannotArrive,
        cx: &mut App,
    ) -> Result<bool, String> {
        let engine = cx
            .try_global::<WorkflowEngine>()
            .cloned()
            .ok_or_else(|| "no workflow engine runs here".to_string())?;
        engine
            .record_prereq_cannot_arrive(&run.to_string(), key, why, cx)
            .map_err(|refusal| refusal.to_string())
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
