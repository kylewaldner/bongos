//! Pick extensions: other features (pools, queues, triggers) taking part in a lane's pick and
//! settling the jobs they assign. With none registered every call is a no-op and the picker
//! alone decides.
//!
//! In the transaction that evaluates a free lane, every registered [`PickExtension::before_pick`]
//! runs before the picker, and every [`PickExtension::after_pick`] after a pick that found
//! nothing; the first answer other than [`ExtensionPick::Pass`] decides. An assignment an
//! extension returns commits in that same transaction as the lane's job, so the extension's own
//! claim and the job commit together. Every change of an extension job (its work is
//! `AssignedWork::Extension`) goes to [`PickExtension::job_changed`] in the transaction that
//! records it, instead of the default end and refusal handling, whenever an extension answers.
//!
//! The tasks every extension holds ([`PickExtension::holds`]) join the options of each pick, read
//! in the lane's transaction after `before_pick`. An extension that fetches what its holds need
//! from elsewhere does so in [`PickExtension::refresh`], which each pass starts and never awaits.
//! A remote step a pick or a job change needs (a take, a settle) runs in
//! [`PickExtension::remote_steps`], which each pass starts after its lanes and never awaits.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;

use anyhow::Result;
use bongos_lanes_model::{
    Assignment, Author, InstanceUse, JobRecord, LaneId, LaneState, LaneTable, LanesState,
    OwnerState, PickGraph, PickOptions, TaskId, WaitReason, stop_at_job_boundary,
};
use bongos_project_repo::{StateRead, StateTx};
use bongos_workflow::RunStatus;
use bongos_workflow_model::record::Lifecycle;
use gpui::{App, Global, Task};

use crate::dispatch_job::job_owner;
use crate::dispatcher::{JobEngine, held_task};
use crate::store::{put_lane, put_owner, read_state, read_state_in};

/// What a pick extension answers for a free lane.
#[derive(Debug, Clone, PartialEq)]
pub enum ExtensionPick {
    /// This becomes the lane's job; its `work` is `AssignedWork::Extension`. With `run_id` set the
    /// job's run gets exactly that id.
    Assign(Assignment),
    /// The lane stops with [`bongos_lanes_model::StopCause::Extension`], showing the text.
    StopLane(String),
    /// The next extension, or the picker, decides.
    Pass,
    /// The lane takes nothing in this pass and its record is left as it is (the text is logged):
    /// the extension waits on a remote step for it ([`PickExtension::remote_steps`]), and the
    /// pass that step asks for once it lands decides.
    Wait(String),
    /// The extension could not write what its assignment needs (its own claim of the job): the
    /// lane's transaction fails with this text and nothing of it is written, the extension's
    /// earlier writes in it included. The lane is evaluated again at the next pass.
    Fail(String),
}

/// A change of an extension job, as [`PickExtension::job_changed`] hears it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobChange {
    /// The job's run ended or halted in this state.
    Lifecycle(Lifecycle),
    /// The run engine refused to start the job's run.
    Refused { reason: String },
    /// The job was cleared before it reached the run engine: a job hook refused it, its trees
    /// could not be prepared, it was dropped (a stop, a count or lane table change, a handover),
    /// or a crash came between the pick and the start.
    NotStarted { reason: String },
}

/// What becomes of the lane after a change of its extension job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaneAfterJob {
    /// The job is cleared and the lane is idle (or stopped, when a stop was asked for).
    Idle,
    /// The lane keeps the job and stays running while its run can still be retried (a failed or
    /// halted run): the extension expects another change of the same run. When the run cannot
    /// come back (it succeeded or was cancelled, was refused or never started) this is
    /// [`LaneAfterJob::Idle`].
    KeepRunning,
    /// As [`LaneAfterJob::KeepRunning`], and the dispatcher then cancels the job's run (a cancel
    /// closes a failed run), so the extension hears the run's `Cancelled` next. The text says
    /// why and is logged with the cancel.
    CloseRun(String),
    /// The lane halts with this text, and so does the job's own task (none for a job with no
    /// task; another task the lane holds is left alone). A run that can be retried stays the
    /// lane's job, so a retry resumes the lane.
    Halt(String),
}

/// One feature's part in the picks. Each default does nothing.
///
/// Every call runs inside the dispatcher's transaction: what an extension writes with `tx`
/// commits with the lane's records, or not at all.
pub trait PickExtension {
    /// Runs before the picker for a free lane. The first extension to answer other than
    /// [`ExtensionPick::Pass`] decides, and neither the later ones nor the picker are asked.
    fn before_pick(&self, _tx: &mut StateTx, _lane: &LaneId) -> ExtensionPick {
        ExtensionPick::Pass
    }

    /// Runs only after the picker found nothing for the lane (not after an assignment or a
    /// hold); the first answer other than [`ExtensionPick::Pass`] decides.
    fn after_pick(&self, _tx: &mut StateTx, _lane: &LaneId) -> ExtensionPick {
        ExtensionPick::Pass
    }

    /// Runs for every change of an extension job, in the transaction that records it. The first
    /// extension to return `Some` decides; when all return `None` the default handling applies.
    fn job_changed(
        &self,
        _tx: &mut StateTx,
        _lane: &LaneId,
        _job: &JobRecord,
        _change: JobChange,
    ) -> Option<LaneAfterJob> {
        None
    }

    /// Lines the dry run adds to its buffer for this extension (for example the pool or queue
    /// that would hold a lane), of project `project`, whose lanes `state` holds and run with
    /// `table`. Reads them only and writes nothing.
    fn explain(&self, _project: &str, _state: &LanesState, _table: &LaneTable) -> Vec<String> {
        Vec::new()
    }

    /// What each open fix of project `project` waits for, as the last pick planned it (a line
    /// each, like `fixes#3 waits: after Parser rework`), for the lanes status. Empty by default.
    fn fix_waits(&self, _project: &str) -> Vec<String> {
        Vec::new()
    }

    /// The tasks this extension holds from every lane of project `project` now, each with what a
    /// lane waiting on it shows, read from `read` (the lane's own transaction in a pick, so holds
    /// and pick see one state) and from the extension's own cache. Synchronous and never touches
    /// the network; [`Holds::NotReady`] says the cache has not seen what the holds need yet.
    fn holds(&self, _read: &StateRead, _project: &str, _graph: &PickGraph) -> Holds {
        Holds::Ready(BTreeMap::new())
    }

    /// Fetches what [`PickExtension::holds`] needs from elsewhere into the extension's own cache,
    /// and resolves `true` when the cache changed (a first landing counts, a success or a
    /// failure), else `false`. The dispatcher runs one at a time per extension and project and
    /// passes again when it resolves `true`; a dry run awaits it. The extension never holds its
    /// cache lock across an await.
    fn refresh(&self, _project: &str, _cx: &App) -> Task<bool> {
        Task::ready(false)
    }

    /// Starts the remote steps this extension's picks and job changes of project `project` asked
    /// for (a take, a settle), after every lane of a pass was evaluated and outside any
    /// transaction, with `read` the store as the pass left it. None is awaited here: each task
    /// resolves `true` when a lane should be evaluated again, and the dispatcher passes again
    /// then. The transactions never wait on the remote.
    fn remote_steps(&self, _read: &StateRead, _project: &str, _cx: &App) -> Vec<Task<bool>> {
        Vec::new()
    }

    /// A pass of project `project` starts; `follow_up` when it is one a landed
    /// [`PickExtension::remote_steps`] asked for (it starts no refresh), so the extension can
    /// keep what those steps found for it instead of asking the remote again.
    fn pass_starts(&self, _project: &str, _follow_up: bool) {}

    /// Runs for an extension job of this extension (of project `project`) once its trees are
    /// prepared and before its run is started, outside any transaction; `None` for a job it did
    /// not assign. The first
    /// extension to answer `Some` decides: an error clears the job as not started (the extension
    /// hears [`JobChange::NotStarted`] with the text), and the run is started only on `Ok`.
    fn before_start(
        &self,
        _project: &str,
        _lane: &LaneId,
        _job: &JobRecord,
        _cx: &mut App,
    ) -> Option<Task<Result<(), String>>> {
        None
    }

    /// The tasks of project `project` whose remote claim this engine keeps though no lane holds
    /// them any more, read from `read`: an extension job that ended and whose end the extension
    /// still owes the remote. While a task is here no pass releases its claim, so no other
    /// engine takes its work up before the end lands. Synchronous and never touches the network;
    /// an error keeps every claim of this engine.
    fn kept_claims(&self, _read: &StateRead, _project: &str) -> Result<BTreeSet<TaskId>> {
        Ok(BTreeSet::new())
    }

    /// The unit a hosted job was planned for (a fix item or task id), or `None` once there is
    /// none: the extension takes that unit first while it is still free, and behaves as it does
    /// without a plan when it is not. Set by [`PlannedPick::set`].
    fn set_planned_pick(&self, _pick: Option<&str>) {}
}

/// The unit the hosted pass planned for this process's one hosted job, held until the next job
/// sets it again. Every pick extension is told ([`PickExtension::set_planned_pick`]) and the
/// dispatcher's picks read it ([`bongos_lanes_model::pick_planned`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlannedPick(Option<String>);

impl Global for PlannedPick {}

impl PlannedPick {
    /// Sets the planned unit (`None` clears it) for the picks and every registered extension.
    pub fn set(pick: Option<String>, cx: &mut App) {
        for extension in PickExtensions::extensions(cx) {
            extension.set_planned_pick(pick.as_deref());
        }
        cx.set_global(PlannedPick(pick));
    }

    /// The planned unit, if one was set.
    pub fn current(cx: &App) -> Option<String> {
        cx.try_global::<Self>()
            .and_then(|planned| planned.0.clone())
    }
}

/// Every extension's [`PickExtension::kept_claims`] of project `project` in `read`.
pub(crate) fn extension_kept_claims(
    extensions: &[Arc<dyn PickExtension>],
    read: &StateRead,
    project: &str,
) -> Result<BTreeSet<TaskId>> {
    let mut kept = BTreeSet::new();
    for extension in extensions {
        kept.extend(extension.kept_claims(read, project)?);
    }
    Ok(kept)
}

/// What an extension holds from the lanes ([`PickExtension::holds`]).
#[derive(Debug, Clone, PartialEq)]
pub enum Holds {
    /// The held tasks, each with what a lane waiting on it shows.
    Ready(BTreeMap<TaskId, WaitReason>),
    /// The extension has not yet seen what its holds need: no lane picks until it has. The text
    /// says why and is the lanes' pick reason.
    NotReady(String),
}

impl Default for Holds {
    fn default() -> Self {
        Holds::Ready(BTreeMap::new())
    }
}

/// Every extension's holds merged (the first extension to hold a task gives its reason), or the
/// first extension's [`Holds::NotReady`].
pub(crate) fn extension_holds(
    extensions: &[Arc<dyn PickExtension>],
    read: &StateRead,
    project: &str,
    graph: &PickGraph,
) -> Holds {
    let mut merged = BTreeMap::new();
    for extension in extensions {
        match extension.holds(read, project, graph) {
            Holds::Ready(holds) => {
                for (task, reason) in holds {
                    merged.entry(task).or_insert(reason);
                }
            }
            not_ready @ Holds::NotReady(_) => return not_ready,
        }
    }
    Holds::Ready(merged)
}

/// Adds `holds` to the holds of `options`; one already there keeps its reason.
pub(crate) fn merge_holds(options: &mut PickOptions, holds: &BTreeMap<TaskId, WaitReason>) {
    for (task, reason) in holds {
        options
            .holds
            .entry(task.clone())
            .or_insert_with(|| reason.clone());
    }
}

/// The registered pick extensions, asked in the order they were registered, those registered
/// with [`PickExtensions::register_last`] after every other.
#[derive(Default)]
pub struct PickExtensions {
    extensions: Vec<Arc<dyn PickExtension>>,
    last: Vec<Arc<dyn PickExtension>>,
}

impl Global for PickExtensions {}

impl PickExtensions {
    pub fn register(extension: Arc<dyn PickExtension>, cx: &mut App) {
        cx.default_global::<Self>().extensions.push(extension);
    }

    /// Registers `extension` to be asked after every extension [`PickExtensions::register`]
    /// registered, also one registered later (a feature that registers its extension only once
    /// its setting turns on): it takes only a lane all of those passed on.
    pub fn register_last(extension: Arc<dyn PickExtension>, cx: &mut App) {
        cx.default_global::<Self>().last.push(extension);
    }

    /// Every registered extension, in the order they are asked.
    pub fn extensions(cx: &App) -> Vec<Arc<dyn PickExtension>> {
        cx.try_global::<Self>()
            .map(|extensions| {
                extensions
                    .extensions
                    .iter()
                    .chain(&extensions.last)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// The first answer of `extensions`' [`PickExtension::before_start`] for `job`; `None` when none
/// answers.
pub(crate) fn extension_before_start(
    extensions: &[Arc<dyn PickExtension>],
    project: &str,
    lane: &LaneId,
    job: &JobRecord,
    cx: &mut App,
) -> Option<Task<Result<(), String>>> {
    job.extension.as_ref()?;
    extensions
        .iter()
        .find_map(|extension| extension.before_start(project, lane, job, cx))
}

/// Where in a pick the extensions are asked.
#[derive(Clone, Copy)]
pub(crate) enum PickPoint {
    Before,
    After,
}

/// The first answer other than `Pass` of `extensions` at `point`.
pub(crate) fn extension_pick(
    extensions: &[Arc<dyn PickExtension>],
    point: PickPoint,
    tx: &mut StateTx,
    lane: &LaneId,
) -> ExtensionPick {
    for extension in extensions {
        let pick = match point {
            PickPoint::Before => extension.before_pick(tx, lane),
            PickPoint::After => extension.after_pick(tx, lane),
        };
        if pick != ExtensionPick::Pass {
            return pick;
        }
    }
    ExtensionPick::Pass
}

/// The first `Some` of `extensions` for a change of `job`; `None` for a job no extension
/// assigned.
pub(crate) fn extension_job_changed(
    extensions: &[Arc<dyn PickExtension>],
    tx: &mut StateTx,
    lane: &LaneId,
    job: &JobRecord,
    change: JobChange,
) -> Option<LaneAfterJob> {
    job.extension.as_ref()?;
    extensions
        .iter()
        .find_map(|extension| extension.job_changed(tx, lane, job, change.clone()))
}

thread_local! {
    /// The engines of the dispatcher transactions running now, innermost last.
    static ENGINES: RefCell<Vec<Rc<dyn JobEngine>>> = const { RefCell::new(Vec::new()) };
    /// The picks being made now, innermost last.
    static PICKS: RefCell<Vec<PickContext>> = const { RefCell::new(Vec::new()) };
    /// The projects of the dispatcher transactions running now, innermost last.
    static PROJECTS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    /// The extensions of the picks being made now, innermost last.
    static EXTENSIONS: RefCell<Vec<Vec<Arc<dyn PickExtension>>>> = const { RefCell::new(Vec::new()) };
}

/// Runs `f` with `extensions` as the ones [`pick_holds`] merges. The dispatcher sets them around
/// each lane's pick; a test of an extension sets them around its own calls.
pub fn with_pick_extensions<R>(
    extensions: Vec<Arc<dyn PickExtension>>,
    f: impl FnOnce() -> R,
) -> R {
    struct Pop;
    impl Drop for Pop {
        fn drop(&mut self) {
            EXTENSIONS.with(|extensions| extensions.borrow_mut().pop());
        }
    }
    EXTENSIONS.with(|stack| stack.borrow_mut().push(extensions));
    let _pop = Pop;
    f()
}

/// The holds of every extension of the pick being made now, merged as the picker merges them,
/// read from `read` (the lane's transaction): the same holds the picker applies to the lane's
/// pick. Outside a pick, or with no extensions known, nothing is held.
pub fn pick_holds(read: &StateRead) -> Holds {
    let Some(context) = pick_context() else {
        return Holds::default();
    };
    let extensions = EXTENSIONS.with(|stack| stack.borrow().last().cloned().unwrap_or_default());
    extension_holds(&extensions, read, &context.project, &context.graph)
}

/// The number of tasks run `run`'s landed graph edits created, as the run engine of the
/// dispatcher transaction running now knows it. `None` outside one, or for a run it does not
/// know.
pub fn run_created(run: &str) -> Option<u32> {
    ENGINES
        .with(|engines| engines.borrow().last().cloned())
        .and_then(|engine| engine.run_created(run))
}

/// Whether run `run` is running its node `node` now, as the run engine of the dispatcher
/// transaction running now knows it. `false` outside one.
pub fn run_at_node(run: &str, node: &str) -> bool {
    ENGINES
        .with(|engines| engines.borrow().last().cloned())
        .is_some_and(|engine| engine.running_nodes(run).iter().any(|name| name == node))
}

/// What a pick extension may read about the pick it is asked in, besides the transaction: the
/// project, the lane table the lanes run with, the task graph of the pick, and the definition
/// commit the lane's job would use.
#[derive(Clone)]
pub struct PickContext {
    pub project: String,
    pub table: Arc<LaneTable>,
    pub graph: Arc<PickGraph>,
    pub commit: Option<String>,
}

/// The pick being made now, inside [`PickExtension::before_pick`] or
/// [`PickExtension::after_pick`]; `None` anywhere else.
pub fn pick_context() -> Option<PickContext> {
    PICKS.with(|picks| picks.borrow().last().cloned())
}

/// Runs `f` with `context` as the pick [`pick_context`] answers. The dispatcher sets it around
/// each lane's pick; a test of an extension sets it around its own calls.
pub fn with_pick_context<R>(context: PickContext, f: impl FnOnce() -> R) -> R {
    struct Pop;
    impl Drop for Pop {
        fn drop(&mut self) {
            PICKS.with(|picks| picks.borrow_mut().pop());
        }
    }
    PICKS.with(|picks| picks.borrow_mut().push(context));
    let _pop = Pop;
    f()
}

/// The active run of task `task`, which keeps a second run off it (one active workflow per
/// task), as the run engine of the dispatcher transaction running now knows it. `None` outside
/// one.
pub fn task_active_run(task: &str) -> Option<String> {
    ENGINES
        .with(|engines| engines.borrow().last().cloned())
        .and_then(|engine| engine.active_run_of_task(task))
}

/// The failure run `run`'s last end recorded, as "<reason>: <detail>", when that end was a
/// failure (also once a cancel closed the failed run), as the run engine of the dispatcher
/// transaction running now knows it. `None` for a run that did not fail, or outside one.
pub fn run_failure(run: &str) -> Option<String> {
    ENGINES
        .with(|engines| engines.borrow().last().cloned())
        .and_then(|engine| engine.run_failure(run))
}

/// What run `run`'s last failed end tells of the attempt (its failure, declared diagnosis and
/// whether its branch has a commit of its own), as the run engine of the dispatcher transaction
/// running now knows it. `None` for a run that did not fail, or outside one.
pub fn run_attempt_facts(run: &str) -> Option<bongos_pools_model::AttemptFacts> {
    ENGINES
        .with(|engines| engines.borrow().last().cloned())
        .and_then(|engine| engine.run_attempt_facts(run))
}

/// Runs `f` with `engine` as the one [`instance_room`] asks about its runs.
pub(crate) fn with_engine<R>(engine: &Rc<dyn JobEngine>, f: impl FnOnce() -> R) -> R {
    struct Pop;
    impl Drop for Pop {
        fn drop(&mut self) {
            ENGINES.with(|engines| engines.borrow_mut().pop());
        }
    }
    ENGINES.with(|engines| engines.borrow_mut().push(engine.clone()));
    let _pop = Pop;
    f()
}

/// Runs `f` as a dispatcher transaction of the lanes `parts`: with their engine
/// ([`with_engine`]) and their project, which [`transaction_project`] answers.
pub(crate) fn with_parts<R>(parts: &crate::LanesParts, f: impl FnOnce() -> R) -> R {
    struct Pop;
    impl Drop for Pop {
        fn drop(&mut self) {
            PROJECTS.with(|projects| projects.borrow_mut().pop());
        }
    }
    PROJECTS.with(|projects| projects.borrow_mut().push(parts.host.project_id()));
    let _pop = Pop;
    with_engine(&parts.engine, f)
}

/// The project of the dispatcher transaction running now (a pick, or a change of a job the
/// extensions hear in [`PickExtension::job_changed`]); `None` outside one.
pub fn transaction_project() -> Option<String> {
    PROJECTS.with(|projects| projects.borrow().last().cloned())
}

/// The use of `workflow`'s instances: its limit, its active runs, and the lane jobs of it whose
/// reserved run has not started yet (a job still being prepared or in `before_job`).
pub(crate) fn instance_use(
    engine: &dyn JobEngine,
    state: &LanesState,
    workflow: &str,
) -> InstanceUse {
    let reserved = state
        .lanes
        .values()
        .filter_map(|lane| lane.job.as_ref())
        .filter(|job| job.workflow == workflow && !engine.knows(&job.run_id))
        .count() as u32;
    InstanceUse {
        limit: engine.instance_limit(workflow),
        active_runs: engine.active_runs_of(workflow),
        reserved,
    }
}

/// Whether one more run of the workflow definition `workflow` fits its `instances`: the active
/// runs of it, the reserved lane jobs of it not started yet, and the lane jobs assigned earlier in
/// the same transaction (they are lane jobs `tx` sees) are counted against the limit. The
/// dispatcher's own picks use the same count, so an extension applies the same limit.
///
/// Call it only inside a dispatcher's transaction (the calls to a [`PickExtension`]), where the
/// run engine is known. Called anywhere else it knows no limit: that is a caller's mistake, so it
/// logs an error naming the workflow and answers `Ok`, as with no limit.
pub fn instance_room(tx: &StateTx, workflow: &str) -> Result<(), WaitReason> {
    let Some(engine) = ENGINES.with(|engines| engines.borrow().last().cloned()) else {
        log::error!(
            "lanes: instance_room for {workflow} was called outside a dispatcher transaction, \
             so no instance limit was checked"
        );
        return Ok(());
    };
    let state = read_state(&tx.as_read())
        .map_err(|error| WaitReason::Other(format!("reading the lanes state: {error:#}")))?;
    instance_use(&*engine, &state, workflow).room(workflow, 0)
}

/// Applies an extension's answer for a job cleared before its run started (refused or not
/// started): the job is cleared, and the lane is idle, or halted with its task on
/// [`LaneAfterJob::Halt`]. A stop asked for applies at once. Does nothing when the lane no longer
/// holds the job.
pub(crate) fn lane_after_unstarted(
    tx: &mut StateTx,
    lane: &LaneId,
    run_id: &str,
    after: LaneAfterJob,
    now: &str,
) -> Result<()> {
    lane_after(tx, lane, run_id, after, false, false, now)
}

/// Applies an extension's answer for a run of its job that left the lane: `status` is the run's.
pub(crate) fn lane_after_run(
    tx: &mut StateTx,
    lane: &LaneId,
    run_id: &str,
    after: LaneAfterJob,
    status: RunStatus,
    now: &str,
) -> Result<()> {
    let retryable = matches!(status, RunStatus::Failed | RunStatus::Halted);
    let succeeded = status == RunStatus::Succeeded;
    lane_after(tx, lane, run_id, after, retryable, succeeded, now)
}

fn lane_after(
    tx: &mut StateTx,
    lane: &LaneId,
    run_id: &str,
    after: LaneAfterJob,
    retryable: bool,
    succeeded: bool,
    now: &str,
) -> Result<()> {
    // The extension may have written in this transaction; the records are read after it.
    let state = read_state_in(tx)?;
    let Some(record) = state.lanes.get(lane) else {
        return Ok(());
    };
    if record.job.as_ref().is_none_or(|job| job.run_id != run_id) {
        return Ok(());
    }
    let held = held_task(&state, lane);
    let mut updated = record.clone();
    let mut halted = None;
    match after {
        LaneAfterJob::KeepRunning | LaneAfterJob::CloseRun(_) if retryable => {
            updated.state = LaneState::Running;
            if !updated.pause_requested {
                updated.reason = None;
            }
        }
        LaneAfterJob::Idle | LaneAfterJob::KeepRunning | LaneAfterJob::CloseRun(_) => {
            updated.job = None;
            updated.state = LaneState::Idle;
            if !updated.pause_requested {
                updated.reason = None;
            }
            if succeeded {
                updated.jobs_done += 1;
            }
        }
        LaneAfterJob::Halt(text) => {
            if !retryable {
                updated.job = None;
            }
            updated.state = LaneState::Halted;
            updated.reason = Some(WaitReason::Failed(text.clone()));
            // Only the job's own task halts with the lane, as with the default handling: a lane
            // that still holds another task's owner (a free lane given a job with no task, or one
            // for another task) leaves that owner alone, so a retry of the job resumes the lane
            // and no owner is left halted with nothing to resume it.
            if let Some((task, mut owner)) = job_owner(&state, record) {
                owner.state = OwnerState::Halted;
                owner.reason = Some(text);
                owner.by = Author::System;
                owner.since = now.to_string();
                halted = Some((task, owner));
            }
        }
    }
    // A stop asked for applies to the task the lane holds, at the boundary (an idle lane only).
    let (mut updated, stopped) = stop_at_job_boundary(&updated, held.map(|(_, owner)| owner), now);
    if updated.state == LaneState::Stopped {
        updated.pause_requested = false;
    }
    if updated != *record {
        put_lane(tx, &updated)?;
    }
    if let (Some((task, before)), Some(owner)) = (held, stopped)
        && *before != owner
    {
        put_owner(tx, task, &owner)?;
    }
    if let Some((task, owner)) = halted
        && state.owners.get(&task) != Some(&owner)
    {
        put_owner(tx, &task, &owner)?;
    }
    Ok(())
}
