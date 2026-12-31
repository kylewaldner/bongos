//! A lane job's start and end. The start runs after the transaction that reserved the job's run
//! id: the project profile's `verify_lane` checks the machine (a failure clears the job like a
//! `before_job` refusal, leaving the lane waiting with the problems), the job's trees and
//! environment are prepared, the job hooks' `before_job` are awaited (when
//! any hook is registered), then the run is started. A refusal is cleared in a second
//! transaction: one of the machine leaves the lane waiting, any other halts the lane and its
//! task. The end of a job comes from its run's status changes. Under a remote authority with
//! `github_lanes.enabled` on, a running job pushes a work-in-progress snapshot of its tree (its
//! lane tree, or the fresh run worktree the engine made, [`crate::job_trees::job_work`]) every
//! `push_interval_minutes` (`start_snapshots`), and a job's end takes a last snapshot and
//! pushes its task branch before the lane's claim on the task may be released
//! (`push_then_release`).
//!
//! A job that went through the job hooks is kept in [`Dispatcher`]'s `hooked` list until every
//! hook owed an `after_job` got it; its lane is not evaluated meanwhile, and the dispatcher's run
//! does not end, except on a stop of every lane when each such job's run started and its lane is
//! halted or paused: the lane keeps the job, and the next dispatcher started takes it over. A pass, or the hooks' answer, drops a job whose run has not started when its lane
//! no longer holds it, was asked to stop or left the lane count: the pending `before_job` future
//! is dropped, `after_job` hears [`HookEnd::StoppedBeforeStart`], and then the job is cleared. A
//! started job is settled as soon as a status change of its run leaves its lane without it.
//!
//! A job a pick extension assigned (its work is `AssignedWork::Extension`) is settled by the pick
//! extensions first: every path that clears it before its run started tells them
//! [`JobChange::NotStarted`], a refused start [`JobChange::Refused`], and a status change of its
//! run [`JobChange::Lifecycle`], each in the transaction that records the change. Only when no
//! extension answers does the default handling below apply.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::Result;
use bongos_lanes_model::{
    AssignedWork, Author, JobEnd, JobEndInput, JobRecord, LaneId, LaneRecord, LaneState, LaneTable,
    LanesState, OwnerRecord, OwnerState, PickGraph, RunSubject, TaskId, Transition, WaitReason,
    WorkAheadState, lane_after_retry, owner_after_job_end, short_run, stop_at_job_boundary,
};
use bongos_project_repo::{CommitId, SharedWrites, StateTx};
use bongos_work_engine::branch_sync::{self, RunWork, SnapshotGate, SyncTarget};
use bongos_work_model::HistoryEntry;
use bongos_workflow::lifecycle::RefusalKind;
use bongos_workflow::{RunStatus, StartRequest, StartSubject, WorkflowEvent};
use bongos_workflow_model::InputValue;
use bongos_workflow_model::record::{EndState, LaneRef, Lifecycle, StartedBy};
use gpui::{App, AppContext as _, Task};

use crate::dispatcher::{
    AheadLanding, Dispatcher, JobSetup, PendingJob, RefreshFirst, environment_refusal, held_task,
};
use crate::hooks::{BeforeJob, JobEnd as HookEnd, JobHookCx, JobHooks, after_job_of};
use crate::job_trees::{CurrentJobTrees, CurrentRunWork, JobTrees};
use crate::pick_extension::{
    JobChange, LaneAfterJob, PickExtension, PickExtensions, extension_before_start,
    extension_job_changed, lane_after_run, lane_after_unstarted, with_parts,
};
use crate::prepare::problems_reason;
use crate::profile::LaneProfiles;
use crate::staleness::{Staleness, StalenessCheck};
use crate::store::{
    put_lane, put_owner, read_state, read_state_in, read_work_ahead, release_ended_work_ahead,
    works_ahead,
};
use crate::task_trees::LaneTaskTrees;

/// The wait of a local lane while it starts the worktree of a leaf worked ahead of its parent.
const WORK_AHEAD_STARTS_TASK: &str = "starting the worktree of a task worked ahead of its parent";

/// The wait of a lane on a runner while it starts its task's worktree; the hosted job's driver
/// reads it in the lanes' status, so such a lane does not count as idle.
pub(crate) use bongos_hosted::job::RUNNER_STARTS_TASK;

/// How long a lane on a runner waits before it tries again a start of its task that was refused
/// for now (the Work tree still loading, a failed fetch).
const RUNNER_START_RETRY: std::time::Duration = std::time::Duration::from_secs(5);

/// How many times a lane on a runner starts its task when each start is refused for now; the last
/// such refusal is kept as one for good.
pub(crate) const RUNNER_START_TRIES: u32 = 3;

/// The tasks a lane on a runner is starting, and those it started (or whose start failed for
/// good), in this process, with why a start failed for good and how often one was refused for now.
#[derive(Default)]
pub(crate) struct RunnerTaskStarts {
    starting: std::collections::BTreeSet<String>,
    done: std::collections::BTreeSet<String>,
    refused: std::collections::BTreeMap<String, String>,
    tries: std::collections::BTreeMap<String, u32>,
}

impl gpui::Global for RunnerTaskStarts {}

/// What a lane on a runner does about a task with no worktree here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RunnerStart {
    /// Start it now.
    Begin,
    /// A start of it is under way; the lane waits for it.
    Starting,
    /// It was started, or its start failed for good, in this process: the lane waits for a person.
    Done,
}

impl RunnerTaskStarts {
    /// Whether `task` is started now; a start that begins is under way until [`Self::finish`].
    pub(crate) fn begin(&mut self, task: &str) -> RunnerStart {
        if self.done.contains(task) {
            RunnerStart::Done
        } else if self.starting.insert(task.to_string()) {
            RunnerStart::Begin
        } else {
            RunnerStart::Starting
        }
    }

    /// Records the end of the start of `task`: a success or a refusal for good is remembered (it
    /// is not tried again in this process), with the refusal's message ([`Self::refusal`]). A
    /// refusal for now lets the next [`Self::begin`] try again, up to [`RUNNER_START_TRIES`]
    /// starts in all; the last is kept as a refusal for good. Whether it is tried again.
    pub(crate) fn finish(
        &mut self,
        task: &str,
        refused: Option<&bongos_work_engine::worktrees_engine::StartRefused>,
    ) -> bool {
        self.starting.remove(task);
        let again = refused.is_some_and(transient_start_refusal) && {
            let tries = self.tries.entry(task.to_string()).or_default();
            *tries += 1;
            *tries < RUNNER_START_TRIES
        };
        if !again {
            self.tries.remove(task);
            self.done.insert(task.to_string());
            if let Some(refused) = refused {
                self.refused.insert(task.to_string(), refused.to_string());
            }
        }
        again
    }

    /// Why the start of `task` was refused for good in this process; `None` while it may still
    /// start, or once it started.
    pub(crate) fn refusal(&self, task: &str) -> Option<&str> {
        self.refused.get(task).map(String::as_str)
    }
}

/// Whether a refused start of a task may go through later with nothing changed by a person: the
/// Work tree was still loading, or the branch sync failed for an environment reason (a fetch).
pub(crate) fn transient_start_refusal(
    refused: &bongos_work_engine::worktrees_engine::StartRefused,
) -> bool {
    refused.message.contains("still loading")
        || refused.reason.is_some_and(|reason| {
            reason.class() == bongos_workflow_model::FailureClass::Environment
        })
}

/// The task a lane starts itself when its job has no task worktree on an engine with a runner
/// label, and only for a job of a task. (`start_task_on_runner` also starts a
/// leaf worked ahead of its parent, on any engine.)
pub(crate) fn runner_task_to_start<'a>(
    runner: Option<&str>,
    subject: &'a RunSubject,
) -> Option<&'a TaskId> {
    runner?;
    match subject {
        RunSubject::Task(task) => Some(task),
        _ => None,
    }
}

/// The entity a lane's start of its task on a runner runs in.
struct RunnerTaskStarter;

/// Who the history entries of lanes are written by.
pub const HISTORY_BY: &str = "lanes";

/// How a refused start is cleared.
enum Cleared {
    Wait(WaitReason),
    Halt(String),
}

/// Whether a cleared job reached the run engine, which refused it, or never did.
#[derive(Clone, Copy)]
enum ClearedAt {
    /// Before the run engine: trees not prepared, a hook refused, the state unreadable.
    NotStarted,
    /// The run engine refused the start.
    Refused,
}

/// The reason an extension hears for a job dropped before its run started.
pub const DROPPED_BEFORE_START: &str = "dropped before its run started";

/// What a lane halts with when its job's staleness script fails, before the failure.
pub const STALENESS_FAILED: &str = "staleness script failed: ";

impl Cleared {
    fn text(&self) -> String {
        match self {
            Cleared::Wait(reason) => reason.to_string(),
            Cleared::Halt(text) => text.clone(),
        }
    }
}

/// A job that went through the job hooks, until its `after_job` resolved.
pub(crate) struct HookedJob {
    job: JobRecord,
    hcx: JobHookCx,
    phase: HookPhase,
}

enum HookPhase {
    /// `before_job` is pending; dropping the task drops the pending hook's future.
    Before(Task<()>),
    /// `before_job` resolved and the start is being decided.
    Deciding,
    /// The run started; the last state its status changes reported.
    Started(Lifecycle),
    /// `after_job` is running.
    After,
}

/// What clears a job once its hooks' `after_job` resolved.
type Then = Box<dyn FnOnce(&Dispatcher, &mut App)>;

impl Dispatcher {
    /// Checks the machine for the lane (the project profile's `verify_lane`), prepares the job's
    /// trees and environment, runs the staleness script of a prepared task's first job, then
    /// starts its run. A failing verify clears the job as a `before_job` refusal does: the lane
    /// waits with the problems and nothing of the job is prepared.
    pub(crate) fn start_job(&self, pending: PendingJob, cx: &mut App) {
        let host = self.parts().host.clone();
        let verify = LaneProfiles::source(cx)
            .map(|profile| profile.verify_lane(&self.0.config.project, &pending.lane, cx));
        // With no verify the preparation starts at once, as it always did.
        let preparing = match verify {
            None => {
                if !self.still_holds(&pending) {
                    return;
                }
                Ok(host.prepare_job(&pending.lane, &pending.job, cx))
            }
            Some(verify) => Err(verify),
        };
        let weak = self.downgrade();
        let project = self.0.config.project.clone();
        cx.spawn(async move |cx| {
            let setup = match preparing {
                Ok(setup) => setup.await,
                Err(verify) => match verify.await {
                    Ok(()) => {
                        // Checked again before the trees are reset: the lane may have let go.
                        let holds = cx.update(|_| {
                            weak.upgrade()
                                .is_some_and(|inner| Dispatcher(inner).still_holds(&pending))
                        });
                        if !holds {
                            return;
                        }
                        let setup =
                            cx.update(|cx| host.prepare_job(&pending.lane, &pending.job, cx));
                        setup.await
                    }
                    Err(problems) => Err(problems_reason(&problems)),
                },
            };
            // An extension job's extension checks it a last time (and may write its own start)
            // before the run is asked for; a refusal clears the job as not started.
            let setup = match setup {
                Ok(setup) => {
                    let gate = cx.update(|cx| {
                        let extensions = PickExtensions::extensions(cx);
                        extension_before_start(
                            &extensions,
                            &project,
                            &pending.lane,
                            &pending.job,
                            cx,
                        )
                    });
                    match gate {
                        Some(gate) => gate.await.map(|()| setup).map_err(WaitReason::Other),
                        None => Ok(setup),
                    }
                }
                Err(reason) => Err(reason),
            };
            let staleness = match (&setup, &pending.refresh) {
                (Ok(setup), Some(refresh)) => {
                    let check = staleness_check(&pending, refresh, setup);
                    let answer = cx.update(|cx| host.staleness(check, cx));
                    Some(answer.await)
                }
                _ => None,
            };
            if let Some(inner) = weak.upgrade() {
                cx.update(|cx| Dispatcher(inner).finish_start(pending, setup, staleness, cx));
            }
        })
        .detach();
    }

    /// Whether the lane still holds the job's run, so its trees may be reset for it. A state that
    /// cannot be read counts as held here; the start reads it again and waits on the error.
    fn still_holds(&self, pending: &PendingJob) -> bool {
        let holds = self
            .parts()
            .writer
            .read(read_state)
            .map(|state| lane_holds(&state, &pending.lane, &pending.job.run_id))
            .unwrap_or(true);
        if !holds {
            log::info!(
                "lanes: {} no longer holds run {}, not preparing it",
                pending.lane,
                pending.job.run_id
            );
        }
        holds
    }

    fn finish_start(
        &self,
        mut pending: PendingJob,
        setup: Result<JobSetup, WaitReason>,
        staleness: Option<Result<Staleness, String>>,
        cx: &mut App,
    ) {
        if setup.is_ok()
            && let Some(answer) = staleness
        {
            match self.apply_staleness(&mut pending, answer) {
                Ok(true) => {}
                Ok(false) => return,
                Err(cleared) => {
                    self.clear_start(&pending, &cleared, ClearedAt::NotStarted, cx);
                    return;
                }
            }
        }
        let cleared = match setup {
            Err(reason) => Some((Cleared::Wait(reason), ClearedAt::NotStarted)),
            Ok(setup) => {
                let holds = self
                    .parts()
                    .writer
                    .read(read_state)
                    .map(|state| lane_holds(&state, &pending.lane, &pending.job.run_id));
                match holds {
                    Ok(true) if !JobHooks::hooks(cx).is_empty() => {
                        self.begin_hooks(pending, setup, cx);
                        return;
                    }
                    Ok(true) => self
                        .start_run(&pending, setup, cx)
                        .map(|cleared| (cleared, ClearedAt::Refused)),
                    Ok(false) => {
                        log::info!(
                            "lanes: {} no longer holds run {}, not starting it",
                            pending.lane,
                            pending.job.run_id
                        );
                        return;
                    }
                    // The job cannot be started, so it is cleared and the lane waits.
                    Err(error) => {
                        log::error!("lanes: reading the state before a start: {error:#}");
                        Some((
                            Cleared::Wait(WaitReason::Other(format!(
                                "reading the state before a start: {error:#}"
                            ))),
                            ClearedAt::NotStarted,
                        ))
                    }
                }
            }
        };
        if let Some((cleared, at)) = cleared {
            self.clear_start(&pending, &cleared, at, cx);
        }
    }

    /// Applies a staleness script's answer to a job its lane still holds: the owner is marked
    /// refreshed, and on `stale` the job runs the rule's refresh workflow instead. Returns
    /// whether the job is still to start, or how to clear it when the script failed.
    fn apply_staleness(
        &self,
        pending: &mut PendingJob,
        answer: Result<Staleness, String>,
    ) -> Result<bool, Cleared> {
        let Some(refresh) = pending.refresh.clone() else {
            return Ok(true);
        };
        let staleness =
            answer.map_err(|text| Cleared::Halt(format!("{STALENESS_FAILED}{text}")))?;
        let now = self.parts().host.now();
        let result = self
            .parts()
            .writer
            .transact(|tx| record_staleness(tx, pending, &refresh, staleness, &now));
        match result {
            Ok(false) => {
                log::info!(
                    "lanes: {} no longer holds run {}, not starting it",
                    pending.lane,
                    pending.job.run_id
                );
                Ok(false)
            }
            Ok(true) => {
                if staleness == Staleness::Stale {
                    pending.job.workflow = refresh.refresh.workflow;
                }
                Ok(true)
            }
            Err(error) => {
                log::error!(
                    "lanes: recording the staleness of {}: {error:#}",
                    refresh.task
                );
                Err(Cleared::Wait(WaitReason::Other(format!(
                    "recording the staleness answer: {error:#}"
                ))))
            }
        }
    }

    /// Clears a job whose start was refused, then evaluates.
    fn clear_start(&self, pending: &PendingJob, cleared: &Cleared, at: ClearedAt, cx: &mut App) {
        let now = self.parts().host.now();
        let extensions = PickExtensions::extensions(cx);
        let result = with_parts(self.parts(), || {
            self.parts().writer.transact(|tx| {
                clear_job(tx, pending, cleared, at, &extensions, &now)?;
                // A refused start lets go of the leaf it worked ahead, in this transaction.
                release_ended_work_ahead(tx, &|_| false)?;
                Ok(())
            })
        });
        if let Err(error) = result {
            log::error!(
                "lanes: clearing the refused job of {}: {error:#}",
                pending.lane
            );
        }
        self.schedule(false, cx);
    }

    /// Awaits the job hooks' `before_job`, then starts the run unless a hook refused or the job
    /// was dropped meanwhile.
    fn begin_hooks(&self, pending: PendingJob, setup: JobSetup, cx: &mut App) {
        let hcx = JobHookCx::new(
            pending.lane.clone(),
            pending.job.run_id.clone(),
            self.parts().host.project_id(),
            self.parts().writer.clone(),
        );
        let decision = JobHooks::before_job(&pending.lane, &pending.job, hcx.clone(), cx);
        let weak = self.downgrade();
        let lane = pending.lane.clone();
        let job = pending.job.clone();
        let task = cx.spawn(async move |cx| {
            let decision = decision.await;
            if let Some(inner) = weak.upgrade() {
                cx.update(|cx| Dispatcher(inner).hooks_decided(pending, setup, decision, cx));
            }
        });
        self.0.hooked.borrow_mut().insert(
            lane,
            HookedJob {
                job,
                hcx,
                phase: HookPhase::Before(task),
            },
        );
    }

    /// Every hook's `before_job` resolved (or one refused).
    fn hooks_decided(
        &self,
        pending: PendingJob,
        setup: JobSetup,
        decision: BeforeJob,
        cx: &mut App,
    ) {
        let (before, again) = {
            let mut hooked = self.0.hooked.borrow_mut();
            let Some(entry) = hooked
                .get_mut(&pending.lane)
                .filter(|entry| entry.job.run_id == pending.job.run_id)
            else {
                return;
            };
            entry.hcx.finish();
            let again = entry.hcx.picks_again();
            (
                std::mem::replace(&mut entry.phase, HookPhase::Deciding),
                again,
            )
        };
        // This runs inside that task, at its end; it is let finish rather than cancelled.
        if let HookPhase::Before(task) = before {
            task.detach();
        }

        let state = self.parts().writer.read(read_state);
        // A job dropped meanwhile is dropped whatever the hooks decided; a hook that refused is
        // not owed an `after_job` either way.
        if let Ok(state) = &state
            && self.drops(state, &pending.lane, &pending.job.run_id)
        {
            self.drop_hooked(&pending.lane, cx);
            return;
        }

        if let BeforeJob::Refuse { reason } = decision {
            if again {
                self.0.waits.borrow_mut().mark_due(pending.lane.clone());
            }
            let cleared = Cleared::Wait(reason);
            let at = ClearedAt::NotStarted;
            if self.owes_after_job(&pending.lane) {
                // An earlier hook said `Go`; it hears that the job did not start.
                self.settle_then_clear(pending, HookEnd::StoppedBeforeStart, cleared, at, cx);
            } else {
                self.0.hooked.borrow_mut().remove(&pending.lane);
                self.clear_start(&pending, &cleared, at, cx);
            }
            return;
        }

        if let Err(error) = state {
            log::error!("lanes: reading the state before a start: {error:#}");
            let cleared = Cleared::Wait(WaitReason::Other(format!(
                "reading the state before a start: {error:#}"
            )));
            let at = ClearedAt::NotStarted;
            self.settle_then_clear(pending, HookEnd::StoppedBeforeStart, cleared, at, cx);
            return;
        }
        if let Err(error) = self
            .parts()
            .writer
            .transact(|tx| resume_waiting(tx, &pending.lane, &pending.job.run_id))
        {
            log::error!("lanes: showing {} running: {error:#}", pending.lane);
        }
        match self.start_run(&pending, setup, cx) {
            None => {
                if let Some(entry) = self.0.hooked.borrow_mut().get_mut(&pending.lane) {
                    entry.phase = HookPhase::Started(Lifecycle::Created);
                }
            }
            Some(cleared) => {
                let reason = cleared.text();
                let end = HookEnd::Refused { reason };
                self.settle_then_clear(pending, end, cleared, ClearedAt::Refused, cx);
            }
        }
    }

    /// Tells the hooks owed an `after_job` that the job ended with `end`, then clears the job.
    fn settle_then_clear(
        &self,
        pending: PendingJob,
        end: HookEnd,
        cleared: Cleared,
        at: ClearedAt,
        cx: &mut App,
    ) {
        let lane = pending.lane.clone();
        self.settle(
            &lane,
            end,
            Some(Box::new(move |this, cx| {
                this.clear_start(&pending, &cleared, at, cx)
            })),
            cx,
        );
    }

    fn owes_after_job(&self, lane: &LaneId) -> bool {
        self.0
            .hooked
            .borrow()
            .get(lane)
            .is_some_and(|entry| entry.hcx.owes())
    }

    /// Whether the job `run_id` of `lane`, not started yet, is dropped: the lane no longer holds
    /// it, a stop was asked for, or the lane left the lane count.
    fn drops(&self, state: &LanesState, lane: &LaneId, run_id: &str) -> bool {
        let Some(record) = state.lanes.get(lane) else {
            return true;
        };
        !lane_holds(state, lane, run_id)
            || record.stop_requested.is_some()
            || !self.lane_exists(lane)
    }

    /// Drops a job whose run has not started: a pending `before_job` future is dropped, the hooks
    /// owed an `after_job` hear [`HookEnd::StoppedBeforeStart`], then the job is cleared.
    fn drop_hooked(&self, lane: &LaneId, cx: &mut App) {
        let (before, run_id) = {
            let mut hooked = self.0.hooked.borrow_mut();
            let Some(entry) = hooked.get_mut(lane) else {
                return;
            };
            entry.hcx.finish();
            let before = std::mem::replace(&mut entry.phase, HookPhase::Deciding);
            (before, entry.job.run_id.clone())
        };
        drop(before);
        log::info!("lanes: {lane} dropped run {run_id} before it started");
        let lane_id = lane.clone();
        self.settle(
            lane,
            HookEnd::StoppedBeforeStart,
            Some(Box::new(move |this, cx| {
                let now = this.parts().host.now();
                let extensions = PickExtensions::extensions(cx);
                let result = with_parts(this.parts(), || {
                    this.parts().writer.transact(|tx| {
                        drop_job(tx, &lane_id, &run_id, &extensions, &now)?;
                        release_ended_work_ahead(tx, &|_| false)?;
                        Ok(())
                    })
                });
                if let Err(error) = result {
                    log::error!("lanes: clearing the dropped job of {lane_id}: {error:#}");
                }
                this.schedule(false, cx);
            })),
            cx,
        );
    }

    /// Calls `after_job` of every hook owed one for `lane`'s job, then `then`; the lane is
    /// evaluated again only after both.
    fn settle(&self, lane: &LaneId, end: HookEnd, then: Option<Then>, cx: &mut App) {
        let (owed, job) = {
            let mut hooked = self.0.hooked.borrow_mut();
            let Some(entry) = hooked.get_mut(lane) else {
                return;
            };
            entry.phase = HookPhase::After;
            (entry.hcx.take_owed(), entry.job.clone())
        };
        let done = after_job_of(owed, lane, &job, &end, cx);
        let weak = self.downgrade();
        let lane = lane.clone();
        cx.spawn(async move |cx| {
            done.await;
            let Some(inner) = weak.upgrade() else {
                return;
            };
            cx.update(|cx| {
                let this = Dispatcher(inner);
                if let Some(then) = then {
                    then(&this, cx);
                }
                let mut hooked = this.0.hooked.borrow_mut();
                if hooked
                    .get(&lane)
                    .is_some_and(|entry| entry.job.run_id == job.run_id)
                {
                    hooked.remove(&lane);
                }
                drop(hooked);
                this.schedule(false, cx);
            });
        })
        .detach();
    }

    /// At the start of a pass: drops the jobs still in `before_job` that `state` no longer lets
    /// start, and ends the hooked jobs whose lane no longer holds their run.
    pub(crate) fn sweep_hooked(&self, state: &LanesState, cx: &mut App) {
        let mut dropped = Vec::new();
        let mut ended = Vec::new();
        for (lane, entry) in self.0.hooked.borrow().iter() {
            match &entry.phase {
                HookPhase::Before(_) => {
                    if self.drops(state, lane, &entry.job.run_id) {
                        dropped.push(lane.clone());
                    }
                }
                HookPhase::Started(lifecycle) => {
                    if !lane_holds(state, lane, &entry.job.run_id) {
                        ended.push((lane.clone(), *lifecycle));
                    }
                }
                HookPhase::Deciding | HookPhase::After => {}
            }
        }
        for lane in dropped {
            self.drop_hooked(&lane, cx);
        }
        for (lane, lifecycle) in ended {
            self.settle(&lane, HookEnd::Lifecycle(lifecycle), None, cx);
        }
    }

    /// Whether every job still in the job hooks lets a stop of every lane end the dispatcher's
    /// run: each one's run started and its lane, at rest (halted or paused), still holds it. Such
    /// a lane keeps its job, state and task through the end; the job is settled when its run
    /// ends, by this dispatcher or by the next one this handle starts, which takes it over
    /// ([`Dispatcher::take_over_hooked`]).
    pub(crate) fn hooked_jobs_at_rest(&self, state: &LanesState) -> bool {
        self.0.hooked.borrow().iter().all(|(lane, entry)| {
            matches!(entry.phase, HookPhase::Started(_))
                && lane_holds(state, lane, &entry.job.run_id)
                && state.lanes.get(lane).is_some_and(|record| {
                    matches!(record.state, LaneState::Halted | LaneState::Paused)
                })
        })
    }

    /// Takes over the started jobs still in `previous`'s job hooks, a dispatcher whose run ended
    /// with them (see [`Dispatcher::hooked_jobs_at_rest`]), so their `after_job` comes when their
    /// runs end and their lanes are not evaluated before.
    pub(crate) fn take_over_hooked(&self, previous: &Dispatcher) {
        if Rc::ptr_eq(&self.0, &previous.0) {
            return;
        }
        let mut theirs = previous.0.hooked.borrow_mut();
        let started: Vec<LaneId> = theirs
            .iter()
            .filter(|(_, entry)| matches!(entry.phase, HookPhase::Started(_)))
            .map(|(lane, _)| lane.clone())
            .collect();
        let mut ours = self.0.hooked.borrow_mut();
        for lane in started {
            if let Some(entry) = theirs.remove(&lane) {
                log::info!(
                    "lanes: {lane} keeps run {} in its job hooks through the restart",
                    entry.job.run_id
                );
                ours.insert(lane, entry);
            }
        }
    }

    /// Settles the hooked job of `run` once its lane no longer holds it. It does not wait for a
    /// pass, since none runs once the dispatcher's run ended.
    fn settle_if_ended(&self, run: &str, cx: &mut App) {
        let started = self
            .0
            .hooked
            .borrow()
            .iter()
            .find_map(|(lane, entry)| match entry.phase {
                HookPhase::Started(lifecycle) if entry.job.run_id == run => {
                    Some((lane.clone(), lifecycle))
                }
                _ => None,
            });
        let Some((lane, lifecycle)) = started else {
            return;
        };
        match self.parts().writer.read(read_state) {
            Ok(state) if !lane_holds(&state, &lane, run) => {
                self.settle(&lane, HookEnd::Lifecycle(lifecycle), None, cx);
            }
            Ok(_) => {}
            // The next pass's sweep settles it.
            Err(error) => log::error!("lanes: reading the state after run {run}: {error:#}"),
        }
    }

    /// Records the state a hooked job's run reported.
    fn note_lifecycle(&self, run: &str, status: RunStatus) {
        for entry in self.0.hooked.borrow_mut().values_mut() {
            if entry.job.run_id == run
                && let HookPhase::Started(lifecycle) = &mut entry.phase
            {
                *lifecycle = lifecycle_of(status);
            }
        }
    }

    /// Starts the run of a job its lane still holds; returns how to clear a refusal.
    fn start_run(&self, pending: &PendingJob, setup: JobSetup, cx: &mut App) -> Option<Cleared> {
        let setup = match self.extension_tree(pending, setup, cx) {
            Ok(setup) => setup,
            Err(cleared) => return Some(cleared),
        };
        let trees = setup.trees.clone();
        let lane_trees = setup.lane_trees.clone();
        let request = self.start_request(pending, setup);
        // The lane's earlier job (one that failed keeps its entries) or a refused start must never
        // lend its work to this job: both entries are forgotten before any is set.
        CurrentRunWork::clear(&pending.lane, cx);
        let started = self.parts().engine.start(request, cx);
        match started {
            Ok(_) => {
                if let Some(trees) = trees {
                    self.start_snapshots(pending, run_work(&trees), cx);
                    CurrentJobTrees::set(pending.lane.clone(), trees, cx);
                } else {
                    CurrentJobTrees::clear(&pending.lane, cx);
                    // A job in a fresh run worktree: its snapshots and give-back push that tree.
                    // A start still waiting on its preflight has none yet: no tree is recorded
                    // and no snapshot runs, rather than the lane's earlier one being used.
                    if let Some(work) = self.parts().engine.run_worktree(&pending.job.run_id) {
                        CurrentRunWork::set(pending.lane.clone(), work.clone(), cx);
                        self.start_snapshots(pending, Some(work), cx);
                    } else {
                        log::info!(
                            "lanes: the run {} has no worktree yet; its work is not snapshot",
                            pending.job.run_id
                        );
                    }
                }
                if let (Some(setup), Some(task_trees)) = (lane_trees, LaneTaskTrees::global(cx)) {
                    task_trees.set_lane(&self.0.config.project, pending.lane.clone(), setup);
                }
                None
            }
            Err(refusal)
                if refusal.kind == RefusalKind::NoTaskWorktree
                    && self.start_task_on_runner(pending, cx) =>
            {
                // The hosted driver reads the runner's wait; a local lane starting a leaf worked
                // ahead of its parent says what it does instead.
                let reason = if crate::engine_scope::EngineScope::current(cx)
                    .runner
                    .is_some()
                {
                    RUNNER_STARTS_TASK
                } else {
                    WORK_AHEAD_STARTS_TASK
                };
                Some(Cleared::Wait(WaitReason::Environment(reason.to_string())))
            }
            // A runner's own start of the task was refused for good: no person starts it there,
            // so the lane halts with why rather than waiting for a worktree nobody makes.
            Err(refusal)
                if refusal.kind == RefusalKind::NoTaskWorktree
                    && self.runner_start_refusal(pending, cx).is_some() =>
            {
                let message = self.runner_start_refusal(pending, cx).unwrap_or_default();
                Some(Cleared::Halt(format!(
                    "the task could not be started on this runner: {message}"
                )))
            }
            Err(refusal) if environment_refusal(refusal.kind) => {
                Some(Cleared::Wait(WaitReason::Environment(refusal.to_string())))
            }
            Err(refusal) => Some(Cleared::Halt(refusal.to_string())),
        }
    }

    /// Why this engine's own start of the task of `pending` was refused for good, on an engine
    /// with a runner label; `None` elsewhere, or when no start of it was refused for good.
    fn runner_start_refusal(&self, pending: &PendingJob, cx: &App) -> Option<String> {
        let runner = crate::engine_scope::EngineScope::current(cx).runner;
        let task = runner_task_to_start(runner.as_deref(), &pending.job.subject)?;
        cx.try_global::<RunnerTaskStarts>()?
            .refusal(&task.0)
            .map(str::to_string)
    }

    /// On an engine with a runner label nobody starts a task by hand, and nobody can start a leaf
    /// worked ahead of its parent, so the lane starts the task of `pending` itself (its worktree,
    /// cut from the fetched remote), as `task: start` would, and its lane is evaluated again once
    /// that is done. True when a start began now or is under way; false when the lane waits for a
    /// person.
    fn start_task_on_runner(&self, pending: &PendingJob, cx: &mut App) -> bool {
        let runner = crate::engine_scope::EngineScope::current(cx).runner;
        let records = self.parts().writer.read(read_work_ahead).ok();
        let ahead = |task: &TaskId| {
            records
                .as_ref()
                .and_then(|records| records.get(task))
                .filter(|record| record.state == WorkAheadState::Active)
        };
        let task = match runner_task_to_start(runner.as_deref(), &pending.job.subject) {
            Some(task) => task,
            // A leaf a lane works ahead of its parent waits on that parent, so no person can
            // start it by hand: its lane starts it, on any engine.
            None => match &pending.job.subject {
                RunSubject::Task(task) if ahead(task).is_some() => task,
                _ => return false,
            },
        };
        if bongos_work_engine::WorkStore::global(cx).is_none() {
            return false;
        }
        // Once per task in this process: a start that did not give the task a worktree here for
        // good (it waits for a person's approval, or failed for a reason a retry does not fix) is
        // not tried again: the lane waits for a person, or on a runner halts with the refusal. A
        // refusal for now is tried again after a wait, up to `RUNNER_START_TRIES` starts.
        match cx.default_global::<RunnerTaskStarts>().begin(&task.0) {
            RunnerStart::Begin => {}
            RunnerStart::Starting => return true,
            RunnerStart::Done => return false,
        }
        let ctx = bongos_work_model::commands::Context::new(
            format!("lane:{}", pending.lane),
            bongos_work_model::now(),
        );
        let id = task.0.clone();
        // A leaf worked ahead of its parent starts with that parent named, from its active record.
        let work_ahead_parent = ahead(task).map(|record| record.parent.0.clone());
        // The start reads the work store, so it runs in an entity of its own, kept until it ends.
        let starter = cx.new(|_| RunnerTaskStarter);
        let starting = starter.update(cx, |_, cx| {
            bongos_work_engine::start_task_headless(&id, work_ahead_parent, ctx, cx)
        });
        let lane = pending.lane.clone();
        let weak = self.downgrade();
        cx.spawn(async move |cx| {
            let started = starting.await;
            drop(starter);
            let again = cx.update(|cx| {
                if let Err(refused) = &started {
                    log::warn!("lanes: {lane} could not start its task on this runner: {refused}");
                }
                cx.default_global::<RunnerTaskStarts>()
                    .finish(&id, started.as_ref().err())
            });
            if again {
                cx.background_executor().timer(RUNNER_START_RETRY).await;
            }
            cx.update(|cx| {
                if let Some(inner) = weak.upgrade() {
                    Dispatcher(inner).reevaluate(&lane, cx);
                }
            });
        })
        .detach();
        true
    }

    /// `setup` with the tree an extension job names: a fresh run worktree of its repository from
    /// its base, merged into its `merge_into` at success. A job with a task takes it too when the
    /// tree names a repository, base or merge target (a branch group's job on its group branch,
    /// which the run engine starts in a run branch cut from the remote group branch); one that
    /// names no tree keeps `setup`, and so does a job with a task whose tree names nothing. A
    /// repository the project does not have refuses the start, and so does an entry that names no
    /// repository in a project with several (the lane setup would be refused there).
    fn extension_tree(
        &self,
        pending: &PendingJob,
        mut setup: JobSetup,
        cx: &App,
    ) -> Result<JobSetup, Cleared> {
        let AssignedWork::Extension {
            task,
            tree: Some(tree),
            ..
        } = &pending.work
        else {
            return Ok(setup);
        };
        if task.is_some() && tree.repo.is_none() && tree.base.is_none() && tree.merge_into.is_none()
        {
            return Ok(setup);
        }
        match self
            .parts()
            .host
            .project_repository(tree.repo.as_deref(), cx)
        {
            Some(repo) => {
                setup.tree = bongos_workflow::RunTree::Fresh {
                    repo: Some(repo),
                    base: tree.base.clone(),
                    merge_into: tree.merge_into.clone(),
                };
                setup.trees = None;
                setup.lane_trees = None;
                Ok(setup)
            }
            None if tree.repo.is_none()
                && tree.base.is_none()
                && tree.merge_into.is_none()
                && self.parts().host.repository_count(cx) <= 1 =>
            {
                Ok(setup)
            }
            None => Err(Cleared::Halt(match &tree.repo {
                Some(repo) => format!("the project has no repository {repo}"),
                None if tree.base.is_none() && tree.merge_into.is_none() => {
                    "the job names no repository, and the project has more than one; name its \
                     repo"
                        .to_string()
                }
                None => "the job names a base or a merge_into but no repository, and the \
                         project has more than one"
                    .to_string(),
            })),
        }
    }

    /// The work-ahead hook of the run for `work`: set only for a leaf with an active work-ahead
    /// record, which runs this program as the hook; `None` for every other start.
    fn work_ahead_hook(
        &self,
        work: &AssignedWork,
    ) -> Option<bongos_workflow::runner_claude::WorkAheadHook> {
        let AssignedWork::Leaf { task, .. } = work else {
            return None;
        };
        let records = match self.parts().writer.read(read_work_ahead) {
            Ok(records) => records,
            Err(error) => {
                log::warn!(
                    "lanes: reading the work-ahead records for the hook of {}: {error:#}",
                    task.0
                );
                return None;
            }
        };
        records
            .get(task)
            .filter(|record| record.state == WorkAheadState::Active)?;
        let program = match std::env::current_exe() {
            Ok(program) => program,
            Err(error) => {
                log::warn!(
                    "lanes: finding this program for the work-ahead hook of {}: {error}",
                    task.0
                );
                return None;
            }
        };
        Some(bongos_workflow::runner_claude::WorkAheadHook { program })
    }

    fn start_request(&self, pending: &PendingJob, setup: JobSetup) -> StartRequest {
        let config = &self.0.config;
        let subject = match &pending.work {
            AssignedWork::Leaf { task, todo_index } => StartSubject::Task {
                id: task.0.clone(),
                todo_index: *todo_index,
            },
            AssignedWork::Extension {
                task: Some(task), ..
            } => StartSubject::Task {
                id: task.0.clone(),
                todo_index: None,
            },
            AssignedWork::Extension { task: None, .. } => StartSubject::Project {
                id: config.project.clone(),
            },
        };
        // The start's override first, then what the extension stated (a queue item's choice),
        // then the lane kind's and the project's.
        let unattended = match (config.unattended, pending.unattended) {
            (None, Some(stated)) => stated,
            _ => self.job_unattended(&pending.lane),
        };
        StartRequest {
            subject,
            workflow: Some(pending.job.workflow.clone()),
            overrides: pending
                .inputs
                .iter()
                .map(|(name, value)| (name.clone(), InputValue::Text(value.clone())))
                .collect(),
            started_by: StartedBy::Lane,
            run_id: Some(pending.job.run_id.clone()),
            parent: Some(config.run_id.clone()),
            lane: Some(LaneRef {
                id: pending.lane.to_string(),
                kind: pending.lane.kind.clone(),
            }),
            lane_dirs: setup.lane_dirs,
            tree: setup.tree,
            trees: setup
                .trees
                .as_ref()
                .map(JobTrees::run_trees)
                .unwrap_or_default(),
            env: setup.env,
            unattended: Some(unattended),
            origin: None,
            definition_commit: pending.job.definition_commit.clone().map(CommitId),
            queue: false,
            test_mode: false,
            pass_limits: Vec::new(),
            node_tiers: Vec::new(),
            work_ahead: self.work_ahead_hook(&pending.work),
        }
    }

    /// A run's status changed: ends, failures and retries of lane jobs change their lanes and
    /// owners; then the lanes are evaluated, since a run's end may free an instance.
    pub fn on_workflow_event(&self, event: &WorkflowEvent, cx: &mut App) {
        let WorkflowEvent::Changed { run, state, .. } = event;
        self.retry_owed_closes(cx);
        self.note_lifecycle(run, *state);
        if *state == RunStatus::Succeeded && self.is_ahead_job(run) {
            self.await_ahead_landing(run, cx);
            return;
        }
        self.apply_job_change(run, *state, None, cx);
    }

    /// Whether `run` is the job of a running ahead lane that no pick extension assigned: its
    /// success waits for the landings it asked for.
    fn is_ahead_job(&self, run: &str) -> bool {
        // On an error the change is applied at once, which reads the state again and logs it.
        self.ahead_job_runs()
            .is_ok_and(|runs| runs.iter().any(|ahead| ahead == run))
    }

    /// The runs of the running ahead lanes' jobs that no pick extension assigned.
    fn ahead_job_runs(&self) -> Result<Vec<String>> {
        let table = self.table();
        let state = self.parts().writer.read(read_state)?;
        Ok(state
            .lanes
            .values()
            .filter(|lane| {
                lane.state == LaneState::Running && lane_kind_is_ahead(&table, &lane.id())
            })
            .filter_map(|lane| lane.job.as_ref())
            .filter(|job| job.extension.is_none())
            .map(|job| job.run_id.clone())
            .collect())
    }

    /// Waits again for the landings of every ahead job whose run already succeeded. A dispatcher
    /// that starts (the app restarted, or the lanes were started again) hears no event of a
    /// success that came before it, and the earlier dispatcher's wait went with it.
    pub(crate) fn resume_ahead_landings(&self, cx: &mut App) {
        let runs = match self.ahead_job_runs() {
            Ok(runs) => runs,
            Err(error) => {
                log::error!("lanes: reading the ahead jobs to wait on: {error:#}");
                return;
            }
        };
        for run in runs {
            if self.parts().engine.run_status(&run) == Some(RunStatus::Succeeded) {
                self.await_ahead_landing(&run, cx);
            }
        }
    }

    /// An ahead job's run succeeded: its lane keeps the job and its owner stays `Ahead` until
    /// every landing the run asked for resolved; then the end is applied with what they came to.
    /// One wait per run; the dispatcher holds it, so dropping the dispatcher ends it.
    fn await_ahead_landing(&self, run: &str, cx: &mut App) {
        if self.0.ahead_landings.borrow().contains_key(run) {
            return;
        }
        let landing = self.parts().host.ahead_landing(run, cx);
        let weak = self.downgrade();
        let key = run.to_string();
        let run = key.clone();
        let wait = cx.spawn(async move |cx| {
            let landing = landing.await;
            let Some(inner) = weak.upgrade() else {
                return;
            };
            // This task is running: detached, not dropped.
            if let Some(wait) = inner.ahead_landings.borrow_mut().remove(&run) {
                wait.detach();
            }
            cx.update(|cx| {
                Dispatcher(inner).apply_job_change(&run, RunStatus::Succeeded, Some(landing), cx)
            });
        });
        self.0.ahead_landings.borrow_mut().insert(key, wait);
    }

    /// Cancels `run`, which an extension asked to close ([`LaneAfterJob::CloseRun`]). The run
    /// engine's cancel takes no note, so `note` is only logged. A cancel that fails is owed: it is
    /// tried again at the next run change this dispatcher hears, and a dispatcher that starts
    /// closes every failed extension run its lanes still hold
    /// ([`Dispatcher::close_failed_extension_runs`]).
    pub(crate) fn close_run(&self, run: &str, note: String, cx: &mut App) {
        log::info!("lanes: cancelling run {run}: {note}");
        let engine = self.parts().engine.clone();
        match engine.cancel_run(run, cx) {
            Ok(()) => {
                self.0.owed_closes.borrow_mut().remove(run);
            }
            Err(error) => {
                log::error!("lanes: cancelling run {run} ({note}): {error}; tried again later");
                self.0
                    .owed_closes
                    .borrow_mut()
                    .insert(run.to_string(), note);
            }
        }
    }

    /// Tries again every close that failed, of a run that is still failed.
    fn retry_owed_closes(&self, cx: &mut App) {
        let owed = std::mem::take(&mut *self.0.owed_closes.borrow_mut());
        for (run, note) in owed {
            if self.parts().engine.run_status(&run) == Some(RunStatus::Failed) {
                self.close_run(&run, note, cx);
            }
        }
    }

    /// Applies the failure of every failed run that a running lane's extension job still holds,
    /// so its extension closes it (a close that failed, or one a crash cut off). A dispatcher
    /// that starts hears no event of a failure that came before it.
    pub(crate) fn close_failed_extension_runs(&self, cx: &mut App) {
        let runs: Vec<String> = match self.parts().writer.read(read_state) {
            Ok(state) => state
                .lanes
                .values()
                .filter(|lane| lane.state == LaneState::Running)
                .filter_map(|lane| lane.job.as_ref())
                .filter(|job| job.extension.is_some())
                .map(|job| job.run_id.clone())
                .collect(),
            Err(error) => {
                log::error!("lanes: reading the failed extension jobs to close: {error:#}");
                return;
            }
        };
        for run in runs {
            if self.parts().engine.run_status(&run) == Some(RunStatus::Failed) {
                self.apply_job_change(&run, RunStatus::Failed, None, cx);
            }
        }
    }

    /// Applies `run`'s status change to its lane and owner, then evaluates. `landing` is what an
    /// ahead job's landings came to; `None` for any other change.
    fn apply_job_change(
        &self,
        run: &str,
        state: RunStatus,
        landing: Option<AheadLanding>,
        cx: &mut App,
    ) {
        let graph = self.graph(cx);
        let now = self.parts().host.now();
        let table = self.table();
        let master = self.verified();
        let extensions = PickExtensions::extensions(cx);
        let close = RefCell::new(None);
        let ended = matches!(
            state,
            RunStatus::Succeeded | RunStatus::Failed | RunStatus::Halted | RunStatus::Cancelled
        );
        // Read before the change clears the job, so its end knows the task to give back.
        let synced = if ended {
            self.branch_to_push(run, state, cx)
        } else {
            None
        };
        // The job's timed snapshots end with it; its end's last snapshot waits for one in flight.
        let snapshots = if ended {
            self.0.snapshots.borrow_mut().remove(run)
        } else {
            None
        };
        let mut synced = synced;
        if let Some((timer, gate)) = snapshots {
            // Never dropped: a timed snapshot in flight finishes, and the closed gate ends it.
            timer.detach();
            match synced.as_mut() {
                Some(synced) => synced.gate = Some(gate),
                // Nothing to give back (the setting went off, or the job's task is gone): the
                // timed snapshots still stop, after any in flight.
                None => cx
                    .background_spawn(async move { gate.close().await })
                    .detach(),
            }
        }
        let result = with_parts(self.parts(), || {
            self.parts().writer.transact(|tx| {
                let end = JobChangeInput {
                    graph: graph.as_ref(),
                    table: &table,
                    master: &master,
                    landing: landing.as_ref(),
                    now: &now,
                    close: &close,
                };
                let lane = job_changed(tx, run, state, &end, &extensions)?;
                // A job's end clears the lane and run of the record of the leaf it worked
                // ahead; the record stays.
                release_ended_work_ahead(tx, &|_| false)?;
                Ok(lane)
            })
        });
        if result.is_ok()
            && let Some(note) = close.into_inner()
        {
            // After this change is applied, so the cancel's own change comes as a new one.
            let weak = self.downgrade();
            let run = run.to_string();
            cx.defer(move |cx| {
                if let Some(inner) = weak.upgrade() {
                    Dispatcher(inner).close_run(&run, note, cx);
                }
            });
        }
        match result {
            Ok(Some(lane)) => {
                if matches!(state, RunStatus::Succeeded | RunStatus::Cancelled) {
                    CurrentJobTrees::clear(&lane, cx);
                    CurrentRunWork::clear(&lane, cx);
                }
                if ended {
                    self.parts().host.snapshot_after_job(&lane, run, state, cx);
                    // Before `schedule` below, so no pass releases the claim ahead of the push.
                    if let Some(synced) = synced {
                        self.push_then_release(synced, cx);
                    }
                }
            }
            // A job whose end leaves its lane with no change to make (a paused or stopped lane)
            // still gives its work back.
            Ok(None) => {
                if let Some(synced) = synced {
                    self.push_then_release(synced, cx);
                }
            }
            Err(error) => {
                log::error!("lanes: the change of run {run}: {error:#}");
                // The job's work is given back even when its end could not be written.
                if let Some(synced) = synced {
                    self.push_then_release(synced, cx);
                }
            }
        }
        self.settle_if_ended(run, cx);
        self.schedule(false, cx);
    }

    /// The task branch the job of `run` gives back at its end: under a remote authority with
    /// `github_lanes.enabled` on, the branch of the job's task in a repository with a URL
    /// ([`branch_sync::task_target`]). `None` otherwise, and nothing is read then.
    fn branch_to_push(&self, run: &str, status: RunStatus, cx: &App) -> Option<GiveBack> {
        if !self.syncs_branches(cx) {
            return None;
        }
        let state = self.parts().writer.read(read_state).ok()?;
        let (lane, task) = state.lanes.iter().find_map(|(lane, record)| {
            let job = record.job.as_ref().filter(|job| job.run_id == run)?;
            match &job.subject {
                RunSubject::Task(task) => Some((lane.clone(), task.clone())),
                RunSubject::Other(_) => None,
            }
        })?;
        let (target, branch) = self.parts().host.task_sync_target(&task, cx)?;
        // Read before the job's trees are forgotten at its end.
        let work = crate::job_trees::job_work(&lane, cx);
        Some(GiveBack {
            lane,
            task: task.clone(),
            target,
            gate: None,
            ending: branch_sync::GiveBack {
                task_id: task.0,
                branch,
                work,
                succeeded: status == RunStatus::Succeeded,
                guard: give_back_guard(run, self.parts().engine.run_dir(run).as_deref()),
            },
        })
    }

    /// Whether task branches sync with their remote: under a remote authority with
    /// `github_lanes.enabled` on.
    fn syncs_branches(&self, cx: &App) -> bool {
        let remote =
            self.parts().host.authority().is_some_and(|authority| {
                matches!(authority.system.shared(), SharedWrites::Remote(_))
            });
        remote && branch_sync::enabled(cx)
    }

    /// Starts the timed work-in-progress snapshots of `pending`'s job, whose work is `work` (its
    /// primary lane tree, or the fresh run worktree the engine made), when its task branch syncs
    /// with its remote: every `push_interval_minutes`
    /// ([`crate::dispatcher::LanesHost::snapshot_interval`]) that tree is snapshot and force-pushed to the
    /// task's snapshot ref ([`branch_sync::snapshot_every`]). A snapshot that fails is dropped.
    /// They stop at the job's end, whose last snapshot comes after any in flight.
    fn start_snapshots(&self, pending: &PendingJob, work: Option<RunWork>, cx: &mut App) {
        let RunSubject::Task(task) = &pending.job.subject else {
            return;
        };
        if !self.syncs_branches(cx) {
            return;
        }
        let (Some((target, _)), Some(work)) = (self.parts().host.task_sync_target(task, cx), work)
        else {
            return;
        };
        let interval = self.parts().host.snapshot_interval(cx);
        let gate = SnapshotGate::default();
        let task_id = task.0.clone();
        // Read at each tick: the run's writes grow while it runs.
        let run_dir = self.parts().engine.run_dir(&pending.job.run_id);
        if run_dir.is_none() {
            log::warn!(
                "lanes: the run {} has no directory; its snapshots guard no documents",
                pending.job.run_id
            );
        }
        let timer = cx.spawn({
            let gate = gate.clone();
            async move |cx| {
                let interval = interval.await;
                let executor = cx.background_executor().clone();
                let ticks = futures::stream::unfold(executor, move |executor| async move {
                    executor.timer(interval).await;
                    Some(((), executor))
                });
                cx.background_spawn(async move {
                    branch_sync::snapshot_every(
                        ticks,
                        &gate,
                        &target,
                        &task_id,
                        &work,
                        || snapshot_guard_of(run_dir.as_deref()),
                        |pushed| {
                            if let Ok(commit) = pushed {
                                log::info!("lanes: pushed the snapshot {commit} of {task_id}");
                            }
                        },
                    )
                    .await;
                })
                .await;
            }
        });
        self.0
            .snapshots
            .borrow_mut()
            .insert(pending.job.run_id.clone(), (timer, gate));
    }

    /// Pushes the task branch of a job that ended (a lane stop ends its job the same way), and
    /// only then lets the lane's claim on the task be released: the claim is held back from the
    /// passes' releases (marked releasing) until the push answered, so a process that dies in
    /// between leaves the work pushed and the claim held. The push is never forced; a failure,
    /// after its one retry, is written to the task's history with its reason, and the branch
    /// stays as it is.
    fn push_then_release(&self, give_back: GiveBack, cx: &mut App) {
        let GiveBack {
            lane,
            task,
            target,
            gate,
            ending,
        } = give_back;
        let branch = ending.branch.clone();
        let key = (task.clone(), lane.clone());
        // A release already in flight is not this push's to hold back.
        let holds = self.0.releasing.borrow_mut().insert(key.clone());
        let pushing = cx.background_spawn(async move {
            if let Some(gate) = gate {
                gate.close().await;
            }
            branch_sync::give_back(&target, &ending).await
        });
        let weak = self.downgrade();
        cx.spawn(async move |cx| {
            let pushed = pushing.await;
            let Some(inner) = weak.upgrade() else {
                return;
            };
            cx.update(|cx| {
                let this = Dispatcher(inner);
                let given = match pushed {
                    Ok(_) => {
                        log::info!("lanes: {lane} gave back {branch} of {task}");
                        Ok(())
                    }
                    Err(error) => {
                        log::error!(
                            "lanes: {lane} could not give back {branch} of {task}: {error}"
                        );
                        let now = this.parts().host.now();
                        let event = format!("push of {branch} failed: {error}");
                        if let Err(error) = this
                            .parts()
                            .writer
                            .transact(|tx| append_history(tx, &task, &event, &now))
                        {
                            log::error!("lanes: recording the failed push of {task}: {error:#}");
                        }
                        Err(error.to_string())
                    }
                };
                if holds {
                    this.0.releasing.borrow_mut().remove(&key);
                }
                this.parts().host.branch_given_back(&lane, &task, given, cx);
                this.schedule(false, cx);
            });
        })
        .detach();
    }
}

/// A task branch to push at the end of its lane's job, after a last snapshot of its work.
struct GiveBack {
    lane: LaneId,
    task: TaskId,
    target: SyncTarget,
    /// The gate of the job's timed snapshots, closed before the last one.
    gate: Option<SnapshotGate>,
    ending: branch_sync::GiveBack,
}

/// What a snapshot of the work of the run whose record is in `run_dir` must not hold: its
/// documents view and the documents it wrote. Empty for a run the engine knows no directory of.
pub(crate) fn snapshot_guard_of(run_dir: Option<&std::path::Path>) -> branch_sync::SnapshotGuard {
    run_dir
        .map(bongos_workflow::documents_view::snapshot_guard)
        .unwrap_or_default()
}

/// [`snapshot_guard_of`] for the last snapshot of the run `run`'s give-back. A run the engine
/// knows no directory of guards no documents: that is logged, so a give-back that may carry a
/// document the run wrote is never silent.
pub(crate) fn give_back_guard(
    run: &str,
    run_dir: Option<&std::path::Path>,
) -> branch_sync::SnapshotGuard {
    if run_dir.is_none() {
        log::warn!(
            "lanes: the run {run} has no directory; its give-back snapshot guards no documents"
        );
    }
    snapshot_guard_of(run_dir)
}

/// The primary tree of a job's `trees` and the run branch it was reset onto, to snapshot.
pub(crate) fn run_work(trees: &JobTrees) -> Option<RunWork> {
    Some(RunWork {
        worktree: trees.primary().to_path_buf(),
        run_branch: trees.branch(trees.primary_repo())?.to_string(),
    })
}

/// Whether lanes of `kind` prepare ahead of their task's turn.
fn lane_kind_is_ahead(table: &LaneTable, lane: &LaneId) -> bool {
    table
        .kinds
        .iter()
        .any(|kind| kind.name == lane.kind && kind.ahead.is_some())
}

/// What lane leaves its job and the job's task with when the landing its ahead run asked for was
/// refused: both halt with the reason.
fn halted_by_landing(
    owner: &OwnerRecord,
    lane: &LaneRecord,
    run: &str,
    reason: &str,
    now: &str,
) -> Transition {
    let text = format!("landing refused: {reason}");
    let mut lane = lane.clone();
    lane.state = LaneState::Halted;
    lane.job = None;
    lane.reason = Some(WaitReason::Failed(text.clone()));
    lane.jobs_done += 1;
    let mut owner = owner.clone();
    owner.state = OwnerState::Halted;
    owner.reason = Some(text.clone());
    owner.by = Author::System;
    owner.since = now.to_string();
    Transition {
        owner,
        lane,
        history: Some(format!("run {} succeeded, but its {text}", short_run(run))),
    }
}

/// Clears a job whose start was refused, when the lane still holds it. An extension job's
/// extensions hear the change first and, when one answers, decide the lane instead.
fn clear_job(
    tx: &mut StateTx,
    pending: &PendingJob,
    cleared: &Cleared,
    at: ClearedAt,
    extensions: &[Arc<dyn PickExtension>],
    now: &str,
) -> Result<()> {
    let state = read_state_in(tx)?;
    let Some(lane) = state.lanes.get(&pending.lane) else {
        return Ok(());
    };
    let Some(job) = lane
        .job
        .as_ref()
        .filter(|job| job.run_id == pending.job.run_id)
    else {
        return Ok(());
    };
    let reason = cleared.text();
    let change = match at {
        ClearedAt::NotStarted => JobChange::NotStarted { reason },
        ClearedAt::Refused => JobChange::Refused { reason },
    };
    if let Some(after) = extension_job_changed(extensions, tx, &pending.lane, job, change) {
        return lane_after_unstarted(tx, &pending.lane, &job.run_id, after, now);
    }
    // A job working a leaf ahead runs under no owner record of its lane: none is halted.
    let owner = if works_ahead(tx, &pending.lane, &pending.job.run_id)? {
        None
    } else {
        job_owner(&state, lane)
    };
    let mut lane = lane.clone();
    lane.job = None;
    match cleared {
        Cleared::Wait(reason) => {
            lane.state = LaneState::Waiting;
            lane.reason = Some(reason.clone());
        }
        Cleared::Halt(text) => {
            lane.state = LaneState::Halted;
            lane.reason = Some(WaitReason::Failed(text.clone()));
            if let Some((task, owner)) = &owner {
                let mut owner = owner.clone();
                owner.state = OwnerState::Halted;
                owner.reason = Some(text.clone());
                owner.by = Author::System;
                owner.since = now.to_string();
                put_owner(tx, task, &owner)?;
                append_history(tx, task, &format!("start refused: {text}"), now)?;
            }
        }
    }
    put_lane(tx, &lane)
}

/// The staleness check of `pending`'s job in the trees and environment of `setup`.
fn staleness_check(
    pending: &PendingJob,
    refresh: &RefreshFirst,
    setup: &JobSetup,
) -> StalenessCheck {
    let tree = match (&setup.trees, &setup.tree) {
        (Some(trees), _) => Some(trees.primary().to_path_buf()),
        (None, bongos_workflow::RunTree::Lane { path, .. }) => Some(path.clone()),
        (None, _) => None,
    };
    StalenessCheck {
        lane: pending.lane.clone(),
        task: refresh.task.clone(),
        prepared_commit: refresh.prepared_commit.clone(),
        script: refresh.refresh.staleness.clone(),
        definition_commit: pending.job.definition_commit.clone(),
        tree,
        env: setup.env.clone(),
    }
}

/// Records a staleness answer for a job `pending.lane` still holds: the owner is refreshed, and
/// on `stale` the lane's job runs the refresh workflow, noted in the task's history. Returns
/// whether the lane still holds the job.
fn record_staleness(
    tx: &mut StateTx,
    pending: &PendingJob,
    refresh: &RefreshFirst,
    staleness: Staleness,
    now: &str,
) -> Result<bool> {
    let state = read_state_in(tx)?;
    if !lane_holds(&state, &pending.lane, &pending.job.run_id) {
        return Ok(false);
    }
    if let Some(owner) = state.owners.get(&refresh.task) {
        let mut owner = owner.clone();
        owner.refreshed = true;
        put_owner(tx, &refresh.task, &owner)?;
    }
    let event = match staleness {
        Staleness::Stale => {
            let mut lane = state.lanes[&pending.lane].clone();
            if let Some(job) = &mut lane.job {
                job.workflow = refresh.refresh.workflow.clone();
            }
            put_lane(tx, &lane)?;
            format!(
                "staleness script says stale; {} runs {} first",
                pending.lane, refresh.refresh.workflow
            )
        }
        Staleness::Fresh => "staleness script says fresh".to_string(),
    };
    append_history(tx, &refresh.task, &event, now)?;
    Ok(true)
}

/// Shows a lane that a hook's `set_wait` showed waiting as running again, when it still holds
/// the job about to start. A requested pause keeps its reason.
fn resume_waiting(tx: &mut StateTx, lane: &LaneId, run_id: &str) -> Result<()> {
    let state = read_state_in(tx)?;
    if !lane_holds(&state, lane, run_id) {
        return Ok(());
    }
    let record = &state.lanes[lane];
    if record.state != LaneState::Waiting {
        return Ok(());
    }
    let mut updated = record.clone();
    updated.state = LaneState::Running;
    if !updated.pause_requested {
        updated.reason = None;
    }
    put_lane(tx, &updated)
}

/// Clears a job dropped before its run started, when the lane still holds it. The lane is idle
/// again, or stopped with its owner when a stop was asked for; the owner record stays. An
/// extension job's extensions hear [`JobChange::NotStarted`] first and, when one answers, decide
/// the lane instead.
fn drop_job(
    tx: &mut StateTx,
    lane: &LaneId,
    run_id: &str,
    extensions: &[Arc<dyn PickExtension>],
    now: &str,
) -> Result<()> {
    let state = read_state_in(tx)?;
    if !lane_holds(&state, lane, run_id) {
        return Ok(());
    }
    if let Some(job) = &state.lanes[lane].job {
        let change = JobChange::NotStarted {
            reason: DROPPED_BEFORE_START.to_string(),
        };
        if let Some(after) = extension_job_changed(extensions, tx, lane, job, change) {
            return lane_after_unstarted(tx, lane, run_id, after, now);
        }
    }
    let mut updated = state.lanes[lane].clone();
    updated.job = None;
    updated.state = LaneState::Idle;
    updated.reason = None;
    let held = held_task(&state, lane);
    let (updated, owner) = stop_at_job_boundary(&updated, held.map(|(_, owner)| owner), now);
    put_lane(tx, &updated)?;
    if let (Some((task, before)), Some(owner)) = (held, owner)
        && *before != owner
    {
        put_owner(tx, task, &owner)?;
    }
    Ok(())
}

/// The lifecycle a run status reports.
fn lifecycle_of(status: RunStatus) -> Lifecycle {
    match status {
        RunStatus::Queued => Lifecycle::Queued,
        RunStatus::Running | RunStatus::WaitingOnYou => Lifecycle::Running,
        RunStatus::Pausing | RunStatus::Paused => Lifecycle::Paused,
        RunStatus::Halted => Lifecycle::Halted,
        RunStatus::Succeeded => Lifecycle::Ended(EndState::Succeeded),
        RunStatus::Failed => Lifecycle::Ended(EndState::Failed),
        RunStatus::Cancelled => Lifecycle::Cancelled,
    }
}

/// What a run's status change is applied with.
struct JobChangeInput<'a> {
    graph: Option<&'a PickGraph>,
    table: &'a LaneTable,
    /// The verified commit, which an ahead job's success leaves its task prepared at when its
    /// run landed nothing it waited for.
    master: &'a str,
    /// What an ahead job's landings came to, once resolved.
    landing: Option<&'a AheadLanding>,
    now: &'a str,
    /// Set to why, when an extension asked for the run to be closed ([`LaneAfterJob::CloseRun`]).
    close: &'a RefCell<Option<String>>,
}

/// Applies a run's status change to the lane whose job it is. Returns that lane.
fn job_changed(
    tx: &mut StateTx,
    run: &str,
    status: RunStatus,
    input: &JobChangeInput<'_>,
    extensions: &[Arc<dyn PickExtension>],
) -> Result<Option<LaneId>> {
    let JobChangeInput {
        graph,
        table,
        master,
        landing,
        now,
        close,
    } = *input;
    let state = read_state_in(tx)?;
    let Some(lane) = state
        .lanes
        .values()
        .find(|lane| lane.job.as_ref().is_some_and(|job| job.run_id == run))
        .cloned()
    else {
        return Ok(None);
    };
    let id = lane.id();
    // A job working a leaf ahead of its parent changes no owner record: the lane works the leaf
    // without taking its top-level task.
    let held = if works_ahead(tx, &id, run)? {
        None
    } else {
        job_owner(&state, &lane)
    };
    let short = short_run(run);
    let outcome = match status {
        RunStatus::Succeeded => JobEnd::Succeeded,
        RunStatus::Failed => JobEnd::Failed(format!("run {short} failed")),
        RunStatus::Halted => JobEnd::Halted(format!("run {short} halted")),
        RunStatus::Cancelled => JobEnd::Cancelled,
        RunStatus::Queued
        | RunStatus::Running
        | RunStatus::Pausing
        | RunStatus::Paused
        | RunStatus::WaitingOnYou => {
            let live = matches!(status, RunStatus::Queued | RunStatus::Running);
            if live && lane.state == LaneState::Halted {
                match &held {
                    Some((task, owner)) => {
                        if let Some(transition) = lane_after_retry(owner, &lane, now) {
                            put_lane(tx, &transition.lane)?;
                            put_owner(tx, task, &transition.owner)?;
                            if let Some(history) = &transition.history {
                                append_history(tx, task, history, now)?;
                            }
                        }
                    }
                    // A job with no owner resumes its lane on retry; no owner is written.
                    None => {
                        let mut resumed = lane;
                        resumed.state = LaneState::Running;
                        resumed.reason = None;
                        put_lane(tx, &resumed)?;
                    }
                }
            }
            return Ok(Some(id));
        }
    };
    // An end applies once. The lane holds this run (it was found by it), so a duplicate end after
    // the job was cleared never gets here. A running lane takes any end; a lane halted by this
    // run's failure takes only a cancel, since its failure was already applied.
    let applies = match lane.state {
        LaneState::Running => true,
        LaneState::Halted => matches!(outcome, JobEnd::Cancelled),
        LaneState::Idle | LaneState::Paused | LaneState::Waiting | LaneState::Stopped => false,
    };
    if !applies {
        return Ok(None);
    }
    if let Some(job) = &lane.job {
        let change = JobChange::Lifecycle(lifecycle_of(status));
        if let Some(after) = extension_job_changed(extensions, tx, &id, job, change) {
            *close.borrow_mut() = match &after {
                LaneAfterJob::CloseRun(note) => Some(note.clone()),
                _ => None,
            };
            lane_after_run(tx, &id, run, after, status, now)?;
            return Ok(Some(id));
        }
    }
    let lane_kind_is_ahead = lane_kind_is_ahead(table, &id);
    let all_leaves_finished = match (&held, graph) {
        (Some((task, _)), Some(graph)) => all_finished(graph, task),
        _ => false,
    };
    let owner = held
        .as_ref()
        .map(|(_, owner)| owner.clone())
        .unwrap_or_else(|| placeholder_owner(now));
    let succeeded = outcome == JobEnd::Succeeded;
    let transition = match landing {
        Some(AheadLanding::Refused(reason)) if succeeded && lane_kind_is_ahead => {
            halted_by_landing(&owner, &lane, run, reason, now)
        }
        _ => {
            // An ahead job's success leaves its task prepared at the commit its landings
            // reached, else at the verified commit.
            let prepared_commit = match landing {
                Some(AheadLanding::Landed { commit }) => commit.clone(),
                _ => master.to_string(),
            };
            let input = JobEndInput {
                outcome,
                lane_kind_is_ahead,
                all_leaves_finished,
                checks_owed: false,
                prepared_commit: lane_kind_is_ahead.then_some(prepared_commit),
                now,
            };
            owner_after_job_end(&owner, &lane, &input)
        }
    };
    let (lane_after, owner_after) = if transition.lane.state == LaneState::Idle {
        stop_at_job_boundary(&transition.lane, Some(&transition.owner), now)
    } else {
        (transition.lane.clone(), Some(transition.owner.clone()))
    };
    let mut lane_after = lane_after;
    if lane.pause_requested {
        match lane_after.state {
            // The pause is applied by the next pass; it keeps who asked for it.
            LaneState::Idle => lane_after.reason = lane.reason,
            LaneState::Paused | LaneState::Stopped => lane_after.pause_requested = false,
            LaneState::Running | LaneState::Halted | LaneState::Waiting => {}
        }
    }
    put_lane(tx, &lane_after)?;
    if let (Some((task, before)), Some(owner_after)) = (&held, owner_after) {
        if *before != owner_after {
            put_owner(tx, task, &owner_after)?;
        }
        if let Some(history) = &transition.history {
            append_history(tx, task, history, now)?;
        }
    }
    Ok(Some(id))
}

/// Whether `lane` still holds the job with `run_id`.
fn lane_holds(state: &LanesState, lane: &LaneId, run_id: &str) -> bool {
    state
        .lanes
        .get(lane)
        .and_then(|lane| lane.job.as_ref())
        .is_some_and(|job| job.run_id == run_id)
}

/// The task of a lane's job and its owner record; none for a job with no task. Owner records
/// are kept per top-level task, so a job on a leaf below one has the owner record that names its
/// lane.
pub(crate) fn job_owner(state: &LanesState, lane: &LaneRecord) -> Option<(TaskId, OwnerRecord)> {
    let RunSubject::Task(task) = &lane.job.as_ref()?.subject else {
        return None;
    };
    if let Some(owner) = state.owners.get(task) {
        return Some((task.clone(), owner.clone()));
    }
    let (task, owner) = held_task(state, &lane.id())?;
    Some((task.clone(), owner.clone()))
}

/// Whether every leaf under `task` is finished; `false` when the graph does not have it.
fn all_finished(graph: &PickGraph, task: &TaskId) -> bool {
    if graph.task(task).is_none() {
        return false;
    }
    graph
        .leaves_under(task)
        .iter()
        .all(|leaf| leaf.is_finished())
}

/// The owner a job with no task is ended against; it is never written.
fn placeholder_owner(now: &str) -> OwnerRecord {
    OwnerRecord {
        lane: None,
        state: OwnerState::Active,
        since: now.to_string(),
        by: Author::System,
        reason: None,
        prepared_commit: None,
        refreshed: false,
    }
}

pub(crate) fn append_history(
    tx: &mut StateTx,
    task: &TaskId,
    event: &str,
    now: &str,
) -> Result<()> {
    append_history_by(tx, task, event, HISTORY_BY, now)
}

/// Appends `event` to the task's history, written by `by`.
pub(crate) fn append_history_by(
    tx: &mut StateTx,
    task: &TaskId,
    event: &str,
    by: &str,
    now: &str,
) -> Result<()> {
    let at = now
        .parse()
        .map_err(|error| anyhow::anyhow!("the time {now} is not a timestamp: {error}"))?;
    tx.append_history(
        &task.0,
        HistoryEntry {
            at,
            by: by.to_string(),
            event: event.to_string(),
            detail: None,
            extra: Default::default(),
        },
    )
}
