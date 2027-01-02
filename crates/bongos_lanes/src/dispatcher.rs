//! The dispatcher: lanes pick, start and end jobs in one loop.
//!
//! [`Lanes::start`] checks the project, starts the dispatcher's own run (a project run of the
//! dispatcher definition), records it, creates the lane records up to the effective counts and
//! evaluates. A pass ([`Dispatcher::evaluate`]) walks the lanes in index order; for each free lane
//! it takes a graph snapshot and opens one state transaction that reads the lanes state, picks,
//! writes the owner and lane records and reserves the job's run id. The transaction refuses to
//! write when the store's generation moved since the snapshot, and the lane is evaluated again.
//! Only after the commit is the run started ([`crate::dispatch_job`]); a refusal is cleared in a
//! second transaction. Because the choice, the area check, the instance count and the ownership
//! records are in one transaction of the one writer, a second lane freeing at the same time sees
//! the first one's records.
//!
//! Passes run on: a run's status change, a committed state transaction, a new verified commit, a
//! lane command, and every `lanes.reevaluate_interval`. Each pass first clears the `Done` owners
//! that may go ([`crate::done_owners`]), so a write of the checks' markers or done records, a
//! committed transaction like any other, re-checks them. A lane waiting on its environment is
//! looked at again only by the timer, a new verified commit or a lane command, so a write of this
//! loop never wakes the loop into retrying the same failing environment. Each pass ends by asking
//! the lane wait handlers about the waiting lanes ([`crate::lane_waits`]): a recheck they ask for
//! evaluates its lane again when it comes due, and a lane waiting on a person is not evaluated
//! again until `lanes: resume`.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use bongos_lanes_model::{
    AssignedWork, Assignment, Author, JobRecord, LaneId, LaneRecord, LaneState, LaneTable,
    LanesState, OwnerChange, OwnerRecord, OwnerState, PickBound, PickGraph, PickOptions,
    PickOutcome, Problem, Refresh, RunSubject, StampFile, StopCause, TaskId, TaskState, WaitReason,
    WorkAheadRecord, WorkAheadState, claim_candidates, owner_after_stop, pick, pick_planned,
    reconcile_counts, stop_at_job_boundary,
};
use bongos_project_repo::{
    CommitId, RepoEvent, RetryWaiter, SharedState, SharedWrites, StateRead, StateTx, StateWriter,
};
use bongos_project_repo_model::authority::{EngineId, RetryPolicy};
use bongos_work_engine::branch_sync::{self, SnapshotGate, SyncTarget};
use bongos_work_engine::pr_watch;
use bongos_workflow::lifecycle::RefusalKind;
use bongos_workflow::{
    Refusal, RunId, RunStatus, RunTree, StartRequest, WorkflowEngine, WorkflowEvent,
};
use bongos_workflow_model::record::{EndState, StartedBy};
use bongos_workflow_model::{EnvEdit, UnattendedChoice, UnattendedSource};
use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::{App, Global, Task};
use serde::{Deserialize, Serialize};

use crate::adopt::LeftWork;
use crate::dispatch_job::HookedJob;
use crate::job_trees::JobTrees;
use crate::lane_control::{BOUND_REASON, LaneEvents, RunEnd, paused_reason};
use crate::lane_waits::{WaitTracking, ask_in};
use crate::locations::table_lane_ids;
use crate::pick_extension::{
    ExtensionPick, Holds, JobChange, PickContext, PickExtension, PickExtensions, PickPoint,
    extension_holds, extension_job_changed, extension_kept_claims, extension_pick, instance_use,
    lane_after_unstarted, merge_holds, with_parts, with_pick_context, with_pick_extensions,
};
use crate::profile::LaneProfiles;
use crate::remote_claims::{ClaimOutcome, ClaimRequest, ExecutorWaiter, LanesAuthority, Skipped};
use crate::runs::LaneRuns;
use crate::staleness::{PinnedTree, Staleness, StalenessCheck};
use crate::store::{
    LANES_NAMESPACE, delete_lane, put_lane, put_owner, put_work_ahead, read_state, read_state_in,
    read_work_ahead, read_work_ahead_in,
};
use crate::task_trees::LaneTreeSetup;

/// The key of the dispatcher record in the lanes namespace.
pub const DISPATCHER_KEY: &str = "dispatcher";
/// The dispatcher definition run when the lane table names none.
pub const DEFAULT_DISPATCHER: &str = "lanes";
/// How many times one lane is evaluated again in a pass because the state moved under it.
const MAX_RESTARTS: usize = 8;

/// What `lanes: start` asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartLanes {
    pub bound: Option<PickBound>,
    /// A lane stops after this many jobs of this start.
    pub max_jobs: Option<u32>,
    /// Whether the lanes' runs run unattended; `None` leaves it to the lane kind or the project.
    pub unattended: Option<bool>,
    /// Limits this engine to one lane kind (`<kind>-1`), kept engine-wide after the start. A
    /// hosted engine must name one.
    pub only_kind: Option<String>,
    pub by: Author,
}

/// A bound as the dispatcher record keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordedBound {
    Until(TaskId),
    Within(TaskId),
}

impl From<&PickBound> for RecordedBound {
    fn from(bound: &PickBound) -> Self {
        match bound {
            PickBound::Until(task) => Self::Until(task.clone()),
            PickBound::Within(task) => Self::Within(task.clone()),
        }
    }
}

impl RecordedBound {
    /// The bound a pick applies.
    pub fn to_bound(&self) -> PickBound {
        match self {
            Self::Until(task) => PickBound::Until(task.clone()),
            Self::Within(task) => PickBound::Within(task.clone()),
        }
    }
}

/// The dispatcher's run and the host running it, under [`DISPATCHER_KEY`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatcherRecord {
    pub run_id: String,
    /// The process (engine host or window) running the dispatcher.
    pub host: String,
    pub started: String,
    pub by: Author,
    #[serde(default)]
    pub bound: Option<RecordedBound>,
    #[serde(default)]
    pub unattended: Option<UnattendedChoice>,
    #[serde(default)]
    pub definition_commit: Option<String>,
    /// The commit the lane table (counts, bindings, rules, the stamp) is read at.
    #[serde(default)]
    pub table_commit: Option<String>,
    /// Why a newer lane table was not adopted, while the definition policy says to wait.
    #[serde(default)]
    pub table_wait: Option<String>,
    /// Who asked every lane to stop.
    #[serde(default)]
    pub stopped_by: Option<Author>,
    /// How the run ended, once it did.
    #[serde(default)]
    pub ended: Option<RunEnd>,
}

/// Reads the dispatcher record in `tx`.
pub fn dispatcher_record(tx: &mut StateTx) -> Result<Option<DispatcherRecord>> {
    tx.kv(LANES_NAMESPACE)
        .get(DISPATCHER_KEY)?
        .map(|value| value.try_into().context("reading the dispatcher record"))
        .transpose()
}

/// Reads the dispatcher record in a read of the store.
pub fn read_dispatcher_record(read: &StateRead) -> Result<Option<DispatcherRecord>> {
    read.kv(LANES_NAMESPACE)
        .get(DISPATCHER_KEY)?
        .map(|value| value.try_into().context("reading the dispatcher record"))
        .transpose()
}

/// Writes the dispatcher record.
pub fn put_dispatcher(tx: &mut StateTx, record: &DispatcherRecord) -> Result<()> {
    let value = toml::Value::try_from(record).context("serializing the dispatcher record")?;
    tx.kv(LANES_NAMESPACE).put(DISPATCHER_KEY, value)
}

/// What a lane's job runs in, from the job's trees and the lane's environment.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct JobSetup {
    pub tree: RunTree,
    pub env: Vec<EnvEdit>,
    pub lane_dirs: BTreeMap<String, PathBuf>,
    /// The trees of the job, kept in [`crate::CurrentJobTrees`] once it starts.
    pub trees: Option<JobTrees>,
    /// What the lane's trees offer outside the job, from the same start; set in the app's
    /// [`crate::LaneTaskTrees`] once the run starts.
    pub lane_trees: Option<LaneTreeSetup>,
}

impl JobSetup {
    /// The setup of a job in `trees` (from [`crate::start_job_trees`]) with the repository's
    /// trusted git common directory, the lane's environment edits (from [`crate::tip_env`]) and
    /// named directories.
    pub fn in_lane_tree(
        trees: JobTrees,
        common_dir: PathBuf,
        env: Vec<EnvEdit>,
        lane_dirs: BTreeMap<String, PathBuf>,
    ) -> Self {
        Self {
            tree: RunTree::Lane {
                path: trees.primary().to_path_buf(),
                common_dir: Some(common_dir),
                base: None,
                start: None,
                merge_into: None,
            },
            env,
            lane_dirs,
            trees: Some(trees),
            lane_trees: None,
        }
    }

    /// This setup with what the lane's trees offer outside the job. `setup.second_checked`
    /// comes from the same start's [`crate::StartedTrees::second_checked`].
    pub fn with_lane_trees(mut self, setup: LaneTreeSetup) -> Self {
        self.lane_trees = Some(setup);
        self
    }
}

/// What the app tells the dispatcher about its project.
pub trait LanesHost {
    fn project_id(&self) -> String;

    /// Whether the project keeps its definitions in a project repository; only such a project
    /// has lanes.
    fn is_repository_project(&self) -> bool;

    /// Reads, off the main thread, what [`Self::lane_table`] and [`Self::stamp`] answer at
    /// `commit`. Every caller awaits it before asking either of them about a commit, so they
    /// never run git on the main thread.
    fn load_commit(&self, _commit: &str, _cx: &mut App) -> Task<()> {
        Task::ready(())
    }

    /// The lane table at the verified commit `commit`, once [`Self::load_commit`] read it.
    fn lane_table(&self, commit: &str) -> Result<LaneTable, String>;

    /// Resolves the locations of `lanes` and checks that no two overlap
    /// ([`crate::check_lanes`]).
    fn check_locations(
        &self,
        table: &LaneTable,
        lanes: &[LaneId],
        cx: &App,
    ) -> Result<(), Vec<Problem>>;

    /// A snapshot of the task graph with the host's live facts; `None` when the project is not
    /// loaded.
    fn graph(&self, cx: &App) -> Option<PickGraph>;

    /// This process, as a dispatcher record names its host.
    fn host_id(&self) -> String;

    /// Whether the host a dispatcher record names is alive.
    fn host_live(&self, host: &str) -> bool;

    /// The time now, RFC 3339.
    fn now(&self) -> String;

    /// The time between two timed passes.
    fn reevaluate_interval(&self, cx: &App) -> Duration {
        use settings::Settings as _;
        crate::LanesSettings::get_global(cx).reevaluate_interval
    }

    /// The repository's events; `None` when there is no repository to listen to.
    fn repo_events(&self) -> Option<mpsc::UnboundedReceiver<RepoEvent>> {
        None
    }

    /// Prepares the trees and environment of `job` on `lane`. An error is an environment wait:
    /// no space, a tree that cannot be made. With nothing to prepare a job runs in a fresh run
    /// worktree with no lane environment.
    fn prepare_job(
        &self,
        _lane: &LaneId,
        _job: &JobRecord,
        _cx: &mut App,
    ) -> Task<Result<JobSetup, WaitReason>> {
        Task::ready(Ok(JobSetup::default()))
    }

    /// The lane's persistent trees `job` ran in, each with what saving the work it left there
    /// needs (`lanes: adopt` saves it before cancelling the job's run). The request's `last` names
    /// `job`'s run. With no persistent tree (fresh run worktrees, kept by the run) there is none.
    /// Asked after [`Self::load_commit`] of the verified commit; any git it needs runs in the task.
    fn left_work(&self, _lane: &LaneId, _job: &JobRecord, _cx: &App) -> Task<Vec<LeftWork>> {
        Task::ready(Vec::new())
    }

    /// The recorded graph stamp (`lanes/stamp.toml`) at the verified commit `commit`; `None` when
    /// there is none, which turns the stamp check off. Asked after [`Self::load_commit`].
    fn stamp(&self, _commit: &str) -> Result<Option<StampFile>, String> {
        Ok(None)
    }

    /// A pinned, read-only copy of the project's files at `commit` (`ProjectRepo::materialize`),
    /// or at the verified commit when `None`. An error says why there is none.
    fn materialize(
        &self,
        _commit: Option<&str>,
        _cx: &mut App,
    ) -> Task<Result<PinnedTree, String>> {
        Task::ready(Err("this project has no repository to pin".to_string()))
    }

    /// Runs the staleness script of a prepared task's first job. By default the job's definitions
    /// commit is pinned ([`Self::materialize`]) and [`crate::run_staleness_script`] runs the script
    /// from that copy, with `lanes.staleness_timeout_seconds`. An error is the text the lane halts
    /// with, after "staleness script failed: ".
    fn staleness(&self, check: StalenessCheck, cx: &mut App) -> Task<Result<Staleness, String>> {
        use settings::Settings as _;
        let timeout = crate::LanesSettings::get_global(cx).staleness_timeout;
        let pinning = self.materialize(check.definition_commit.as_deref(), cx);
        cx.spawn(async move |cx| {
            let pinned = pinning
                .await
                .map_err(|error| format!("pinning the definitions: {error}"))?;
            cx.update(|cx| crate::run_staleness_script(check, pinned, timeout, cx))
                .await
        })
    }

    /// What the landings that `run`, an ahead lane's job that succeeded, asked for came to, once
    /// every one resolved (`ProjectRepo::landing_result`). Until then the job's owner stays
    /// `Ahead`. By default there is nothing to wait for.
    fn ahead_landing(&self, _run: &str, _cx: &mut App) -> Task<AheadLanding> {
        Task::ready(AheadLanding::Nothing)
    }

    /// Called after every job end (the job's run succeeded, failed, halted or was cancelled,
    /// `status`). The run engine already takes a job-end snapshot when it exports a run that
    /// succeeded, failed or was cancelled, so the app's host takes one here only for a halted
    /// run, which the engine does not snapshot.
    fn snapshot_after_job(&self, _lane: &LaneId, _run: &str, _status: RunStatus, _cx: &mut App) {}

    /// How long a running job waits between two work-in-progress snapshots of its run worktree,
    /// when its task branch syncs with its remote: the project's hosted
    /// `timing.push_interval_minutes`, at least a minute. By default the hosted settings' default.
    fn snapshot_interval(&self, _cx: &mut App) -> Task<Duration> {
        Task::ready(push_interval(
            bongos_hosted_model::Timing::default().push_interval_minutes,
        ))
    }

    /// Where the branch of `task` syncs, once the dispatcher knows task branches sync with their
    /// remote: the target of the task's repository and the task's branch
    /// ([`branch_sync::task_target`]). `None` for a task with no branch, or in a repository with
    /// no URL.
    fn task_sync_target(&self, task: &TaskId, cx: &App) -> Option<(SyncTarget, String)> {
        branch_sync::task_target(&task.0, true, cx)
    }

    /// Called once the end of `lane`'s job gave the branch of `task` back: `pushed` is what the
    /// push came to, its error's text on a failure (already written to the task's history).
    fn branch_given_back(
        &self,
        _lane: &LaneId,
        _task: &TaskId,
        _pushed: Result<(), String>,
        _cx: &mut App,
    ) {
    }

    /// The primary checkout of the project's repository `name`; with `None`, of its only
    /// repository. `None` when there is no such repository (or, with no name, not exactly one).
    fn project_repository(&self, _name: Option<&str>, _cx: &App) -> Option<PathBuf> {
        None
    }

    /// How many repositories the project has.
    fn repository_count(&self, _cx: &App) -> usize {
        0
    }

    /// The project's authority, when the app opened one for it (`ProjectRepo::authority`).
    /// The dispatcher matches on its [`SharedWrites`]: `InTransaction` (and `None`) writes a
    /// lane's claim in the lanes transaction; `Remote` swaps it on the remote first
    /// ([`crate::remote_claims`]).
    fn authority(&self) -> Option<LanesAuthority> {
        None
    }

    /// Waits between the tries of a remote claim.
    fn claim_waiter(&self, cx: &App) -> Arc<dyn RetryWaiter> {
        Arc::new(ExecutorWaiter::new(cx.background_executor().clone()))
    }
}

/// What the landings of an ahead job's run came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AheadLanding {
    /// The run asked for no landing that was still to resolve: its task is prepared at the
    /// verified commit.
    Nothing,
    /// Every landing it asked for landed; the last at `commit`, which its task is prepared at.
    Landed { commit: String },
    /// A landing did not land: the ahead lane and its task halt with this text.
    Refused(String),
}

/// The run engine as the dispatcher uses it: [`WorkflowEngine`] in the app.
pub trait JobEngine {
    fn start(&self, request: StartRequest, cx: &mut App) -> Result<RunId, Refusal>;
    /// [`JobEngine::start`] as a task a caller can await (a drain that waits for a start in
    /// flight). By default the start is made at once and the task is ready with its result.
    fn start_async(&self, request: StartRequest, cx: &mut App) -> Task<Result<RunId, Refusal>> {
        Task::ready(self.start(request, cx))
    }
    /// Whether a run with this id is loaded in the engine now.
    fn knows(&self, run: &str) -> bool;
    /// Whether a run with this id has a record on disk, loaded or not: `false` only for a run
    /// that never started. One the engine could not load (a damaged log, a duplicate) still has
    /// its record. When it cannot be told this is `true`, so a job is never taken for unstarted
    /// on doubt.
    fn has_record(&self, run: &str, cx: &App) -> bool;
    /// The status of a run the engine loaded; `None` for one it did not.
    fn run_status(&self, run: &str) -> Option<RunStatus>;
    /// The active runs of the workflow definition `workflow`.
    fn active_runs_of(&self, workflow: &str) -> Vec<RunId>;
    /// The definition's `instances`; `None` is unlimited.
    fn instance_limit(&self, workflow: &str) -> Option<u32>;
    /// The active run on task `task`, if one is. By default the engine knows of none.
    fn active_run_of_task(&self, _task: &str) -> Option<RunId> {
        None
    }
    /// The failure the run's last end recorded ("<reason>: <detail>"), when it ended failed,
    /// including after a cancel closed it. By default the engine knows of none.
    fn run_failure(&self, _run: &str) -> Option<String> {
        None
    }
    /// What the engine knows of the run's last failed end, for classifying the attempt: the
    /// failure reason and detail, the declared failure name, and whether the run branch has a
    /// commit of its own (`None` when unknown). `None` for a run that did not fail with a
    /// recorded failure. By default the engine knows of none.
    fn run_attempt_facts(&self, _run: &str) -> Option<bongos_pools_model::AttemptFacts> {
        None
    }
    /// The workflow definition the run runs. By default the engine knows of none.
    fn run_workflow(&self, _run: &str) -> Option<String> {
        None
    }
    /// The reason a cancel of the run named, when it named one (a cancel at the job time limit).
    /// By default the engine knows of none.
    fn cancel_reason(&self, _run: &str) -> Option<bongos_workflow_model::FailureReason> {
        None
    }
    /// The failing tests the run's checks nodes reported, one line each. By default the engine
    /// knows of none.
    fn failing_tests(&self, _run: &str) -> Vec<String> {
        Vec::new()
    }
    /// How many tasks the run's landed graph edits created; `None` for a run the engine does not
    /// know. By default the engine knows of none.
    fn run_created(&self, _run: &str) -> Option<u32> {
        None
    }
    /// The nodes the run is running now. By default the engine knows of none.
    fn running_nodes(&self, _run: &str) -> Vec<String> {
        Vec::new()
    }
    /// The project the run is in. By default the engine knows of none.
    fn run_project(&self, _run: &str) -> Option<String> {
        None
    }
    /// The fresh run worktree of the run's current attempt and its run branch, once made; `None`
    /// for one not made yet (a start that waits on its preflight), a run in no worktree, or one
    /// the engine does not know. By default the engine knows of none.
    fn run_worktree(&self, _run: &str) -> Option<bongos_work_engine::branch_sync::RunWork> {
        None
    }
    /// The directory of the run's record, where its documents view is kept. By default the
    /// engine knows of none.
    fn run_dir(&self, _run: &str) -> Option<std::path::PathBuf> {
        None
    }
    /// Calls `f` with every run status change from now on.
    fn observe(&self, f: Box<dyn Fn(&WorkflowEvent, &mut App)>, cx: &mut App);
    /// Ends the dispatcher's own run: cancelled when every lane was stopped on request, succeeded
    /// when every lane stopped for its bound. `note` says why.
    fn end_dispatcher(&self, run: &str, end: RunEnd, note: &str, cx: &mut App);
    /// Cancels the run of a lane's job (`lanes: adopt` closes out a halted job's failed run).
    fn cancel_run(&self, run: &str, cx: &mut App) -> Result<(), String>;
    /// Whether the run waits on a person because an interruption stopped it (a crash, a quit,
    /// "Interrupt them now"), and a resume would continue it.
    fn interrupted(&self, run: &str) -> bool;
    /// Resumes a run an interruption stopped.
    fn resume_run(&self, run: &str, cx: &mut App) -> Result<(), String>;
    /// Stops the processes of the run and records the nodes in flight interrupted (recovery
    /// closes a dead host's dispatcher run with this before it cancels it).
    fn interrupt_run(&self, run: &str, cx: &mut App);
    /// The record directories (absolute) of the run's node tries in flight now, in key order. By
    /// default the engine knows of none.
    fn running_tries(&self, _run: &str) -> Vec<std::path::PathBuf> {
        Vec::new()
    }
    /// The record directory of the run's current attempt. By default the engine knows of none.
    fn attempt_dir(&self, _run: &str) -> Option<std::path::PathBuf> {
        None
    }
    /// Halts the run: its processes stop and it waits for a person. By default refused.
    fn halt_run(&self, run: &str, _cx: &mut App) -> Result<(), String> {
        Err(format!("this engine cannot halt run {run}"))
    }
    /// Pauses the run: no new node starts, the running ones finish, then it reads Paused (its
    /// log records `Paused`). By default refused.
    fn pause_run(&self, run: &str, _cx: &mut App) -> Result<(), String> {
        Err(format!("this engine cannot pause run {run}"))
    }
    /// Gives the run its work-ahead hook when it has none (the hooks live in engine memory, so a
    /// run resumed after a restart lost it). By default nothing.
    fn restore_work_ahead_hook(
        &self,
        _run: &str,
        _hook: bongos_workflow::runner_claude::WorkAheadHook,
    ) {
    }
}

impl JobEngine for WorkflowEngine {
    fn start(&self, request: StartRequest, cx: &mut App) -> Result<RunId, Refusal> {
        WorkflowEngine::start(self, request, cx)
    }

    fn knows(&self, run: &str) -> bool {
        self.lifecycle().status(run).is_some()
    }

    fn has_record(&self, run: &str, cx: &App) -> bool {
        self.run_recorded(run, cx).unwrap_or(true)
    }

    fn run_status(&self, run: &str) -> Option<RunStatus> {
        self.lifecycle().status(run)
    }

    fn active_runs_of(&self, workflow: &str) -> Vec<RunId> {
        let lifecycle = self.lifecycle();
        lifecycle
            .lane_runs()
            .into_iter()
            .filter(|run| {
                lifecycle
                    .record(run)
                    .is_some_and(|record| record.workflow == workflow)
            })
            .collect()
    }

    fn instance_limit(&self, workflow: &str) -> Option<u32> {
        let resolved =
            bongos_workflow::definitions::find_definition(self.dirs(), Some(workflow)).ok()?;
        let text = std::fs::read_to_string(
            resolved
                .dir
                .join(bongos_workflow_model::layers::DEFINITION_FILE),
        )
        .ok()?;
        bongos_workflow_model::parse(&text).ok()?.instances
    }

    fn active_run_of_task(&self, task: &str) -> Option<RunId> {
        let lifecycle = self.lifecycle();
        lifecycle.lane_runs().into_iter().find(|run| {
            lifecycle
                .record(run)
                .is_some_and(|record| record.subject.task_id() == Some(task))
        })
    }

    fn run_failure(&self, run: &str) -> Option<String> {
        let state = self.lifecycle().state(run)?;
        match &state.ended {
            Some((EndState::Failed, failure)) => Some(match failure {
                Some(failure) if failure.detail.is_empty() => failure.reason.to_string(),
                Some(failure) => format!("{}: {}", failure.reason, failure.detail),
                None => "failed".to_string(),
            }),
            _ => None,
        }
    }

    fn run_attempt_facts(&self, run: &str) -> Option<bongos_pools_model::AttemptFacts> {
        let failure = match self.lifecycle().state(run)?.ended.as_ref()? {
            (EndState::Failed, Some(failure)) => failure.clone(),
            _ => return None,
        };
        let changed = JobEngine::run_worktree(self, run).and_then(|work| own_commit(&work));
        Some(attempt_facts(&failure, changed))
    }

    fn run_workflow(&self, run: &str) -> Option<String> {
        self.lifecycle()
            .record(run)
            .map(|record| record.workflow.clone())
    }

    fn cancel_reason(&self, run: &str) -> Option<bongos_workflow_model::FailureReason> {
        WorkflowEngine::cancel_reason(self, run)
    }

    fn failing_tests(&self, run: &str) -> Vec<String> {
        WorkflowEngine::failing_tests(self, run)
    }

    fn run_created(&self, run: &str) -> Option<u32> {
        let lifecycle = self.lifecycle();
        let events = lifecycle.runtime().events(run)?;
        let created = events
            .iter()
            .map(|event| match event {
                bongos_workflow_model::record::Event::GraphEditsLanded { created, .. } => {
                    created.len()
                }
                _ => 0,
            })
            .sum::<usize>();
        Some(u32::try_from(created).unwrap_or(u32::MAX))
    }

    fn running_nodes(&self, run: &str) -> Vec<String> {
        self.lifecycle()
            .state(run)
            .map(|state| state.running.keys().map(|key| key.node.clone()).collect())
            .unwrap_or_default()
    }

    fn run_project(&self, run: &str) -> Option<String> {
        self.run_project_id(run)
    }

    fn run_worktree(&self, run: &str) -> Option<bongos_work_engine::branch_sync::RunWork> {
        let lifecycle = self.lifecycle();
        let worktree = lifecycle.worktree(run)?;
        (!worktree.branch.is_empty() && !worktree.path.as_os_str().is_empty()).then(|| {
            bongos_work_engine::branch_sync::RunWork {
                worktree: worktree.path.clone(),
                run_branch: worktree.branch.clone(),
            }
        })
    }

    fn run_dir(&self, run: &str) -> Option<std::path::PathBuf> {
        self.lifecycle()
            .run_dir(run)
            .map(std::path::Path::to_path_buf)
    }

    fn observe(&self, f: Box<dyn Fn(&WorkflowEvent, &mut App)>, cx: &mut App) {
        WorkflowEngine::observe(cx, f);
    }

    fn end_dispatcher(&self, run: &str, end: RunEnd, note: &str, cx: &mut App) {
        match end {
            RunEnd::Cancelled => {
                // `WorkflowEngine::cancel` takes no note, so `note` (such as "host stopped") is
                // only logged here; the run's log does not carry it.
                log::info!("lanes: cancelling the dispatcher run {run}: {note}");
                if let Err(refusal) = self.cancel(&run.to_string(), cx) {
                    log::error!("lanes: cancelling the dispatcher run {run}: {refusal}");
                }
            }
            // The engine has no way to finish a run on its own yet; the run stays active.
            RunEnd::Succeeded => log::info!("lanes: the dispatcher run {run} is done: {note}"),
        }
    }

    fn cancel_run(&self, run: &str, cx: &mut App) -> Result<(), String> {
        WorkflowEngine::cancel(self, &run.to_string(), cx).map_err(|refusal| refusal.to_string())
    }

    fn interrupted(&self, run: &str) -> bool {
        self.lifecycle()
            .state(run)
            .is_some_and(|state| !state.interrupted.is_empty() && RunStatus::of(&state).is_active())
    }

    fn resume_run(&self, run: &str, cx: &mut App) -> Result<(), String> {
        WorkflowEngine::resume(self, &run.to_string(), cx).map_err(|refusal| refusal.to_string())
    }

    fn interrupt_run(&self, run: &str, cx: &mut App) {
        self.interrupt_runs(&[run.to_string()], cx);
    }

    fn running_tries(&self, run: &str) -> Vec<std::path::PathBuf> {
        let lifecycle = self.lifecycle();
        let (Some(attempt), Some(state)) =
            (lifecycle.current_attempt_dir(run), lifecycle.state(run))
        else {
            return Vec::new();
        };
        state
            .running
            .iter()
            .map(|(key, node)| bongos_workflow::run_view::try_dir(&attempt, key, node.try_number))
            .collect()
    }

    fn attempt_dir(&self, run: &str) -> Option<std::path::PathBuf> {
        self.lifecycle().current_attempt_dir(run)
    }

    fn halt_run(&self, run: &str, cx: &mut App) -> Result<(), String> {
        WorkflowEngine::halt(self, &run.to_string(), cx).map_err(|refusal| refusal.to_string())
    }

    fn pause_run(&self, run: &str, cx: &mut App) -> Result<(), String> {
        WorkflowEngine::pause(self, &run.to_string(), cx).map_err(|refusal| refusal.to_string())
    }

    fn restore_work_ahead_hook(
        &self,
        run: &str,
        hook: bongos_workflow::runner_claude::WorkAheadHook,
    ) {
        WorkflowEngine::restore_work_ahead_hook(self, &run.to_string(), hook);
    }
}

/// Which commit's definitions a lane's next job reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobCommit {
    Use(String),
    /// The lane stays idle with this reason.
    Wait(String),
    /// The lane stops first (a rollout).
    StopFirst(String),
}

/// Decides the definition commit of a lane's next job, and with `lane = None` the commit the
/// lane table is read at. A rollout registers its own; the default always uses the verified
/// commit `master`.
///
/// For a lane: `Use(c)` starts the job on `c`'s definitions, `Wait` leaves the lane idle with the
/// reason, `StopFirst` stops the lane. For the lane table: `Use(c)` adopts `c`, `Wait` keeps the
/// lane table read now and shows the reason in `status`; `StopFirst` is not a valid answer there
/// and counts as `Wait`.
pub trait JobDefinitionPolicy {
    fn commit_for_job(&self, _lane: Option<&LaneId>, master: &str) -> JobCommit {
        JobCommit::Use(master.to_string())
    }
}

/// The policy with no rollout: every job reads the verified commit.
pub struct VerifiedCommitPolicy;

impl JobDefinitionPolicy for VerifiedCommitPolicy {}

#[derive(Clone)]
struct PolicyGlobal(Rc<dyn JobDefinitionPolicy>);

impl Global for PolicyGlobal {}

/// The definition policy the app's lanes are made with.
pub struct JobDefinitionPolicies;

impl JobDefinitionPolicies {
    /// Replaces the policy of the lanes made from now on; the default is
    /// [`VerifiedCommitPolicy`].
    pub fn set(policy: Rc<dyn JobDefinitionPolicy>, cx: &mut App) {
        cx.set_global(PolicyGlobal(policy));
    }

    /// The policy set, or [`VerifiedCommitPolicy`].
    pub fn current(cx: &App) -> Rc<dyn JobDefinitionPolicy> {
        match cx.try_global::<PolicyGlobal>() {
            Some(policy) => policy.0.clone(),
            None => Rc::new(VerifiedCommitPolicy),
        }
    }

    /// Makes the policy of each project's lanes made from now on with `factory`, which wins over
    /// [`Self::set`]. The policy it makes may look up its project's rollout at each answer, so a
    /// rollout installed after the lanes were made still answers them.
    pub fn set_factory(factory: PolicyFactory, cx: &mut App) {
        cx.set_global(PolicyFactoryGlobal(factory));
    }

    /// The policy of the lanes of `project`: the factory's when one is set, else
    /// [`Self::current`].
    pub fn current_for(project: &str, cx: &App) -> Rc<dyn JobDefinitionPolicy> {
        match cx.try_global::<PolicyFactoryGlobal>() {
            Some(factory) => (factory.0)(project),
            None => Self::current(cx),
        }
    }
}

/// Makes the definition policy of the lanes of a project.
pub type PolicyFactory = Rc<dyn Fn(&str) -> Rc<dyn JobDefinitionPolicy>>;

#[derive(Clone)]
struct PolicyFactoryGlobal(PolicyFactory);

impl Global for PolicyFactoryGlobal {}

/// Everything a dispatcher runs over.
#[derive(Clone)]
pub struct LanesParts {
    pub host: Rc<dyn LanesHost>,
    pub engine: Rc<dyn JobEngine>,
    pub policy: Rc<dyn JobDefinitionPolicy>,
    pub writer: Arc<StateWriter>,
}

/// Why `lanes: start` refused.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum StartRefusal {
    #[error("lanes need a project with a project repository")]
    NotRepositoryProject,
    #[error("the project profile refused the dispatcher: {}", problems(.0))]
    Profile(Vec<Problem>),
    #[error("the project has no verified commit yet")]
    NoVerifiedCommit,
    #[error("the lane table cannot be read: {0}")]
    Table(String),
    #[error("the lane locations are not usable: {}", problems(.0))]
    Locations(Vec<Problem>),
    #[error("the dispatcher run did not start: {0}")]
    Engine(Refusal),
    #[error("the state store failed: {0}")]
    Store(String),
    #[error(
        "this engine is a hosted runner (runner label \"{0}\"), so it must start with an only-kind"
    )]
    HostedNeedsOnlyKind(String),
    #[error("only-kind \"{0}\" is not a kind of the lane table")]
    UnknownOnlyKind(String),
}

/// What a recorded failure tells of an attempt: its reason and detail, the declared failure name
/// (the detail of a `ProgramDeclared` failure), and whether the run branch has a commit of its own.
pub(crate) fn attempt_facts(
    failure: &bongos_workflow_model::Failure,
    changed: Option<bool>,
) -> bongos_pools_model::AttemptFacts {
    bongos_pools_model::AttemptFacts {
        reason: failure.reason,
        detail: failure.detail.clone(),
        declared: (failure.reason == bongos_workflow_model::FailureReason::ProgramDeclared)
            .then(|| failure.detail.clone()),
        changed,
    }
}

/// Whether `git rev-list --count` said the run branch has commits no other branch has.
pub(crate) fn own_commit_count(said: &str) -> Option<bool> {
    said.trim().parse::<u64>().ok().map(|count| count > 0)
}

/// Whether the run branch of `work` has a commit of its own: one that no other branch, local or
/// remote, has (the branch is cut from its base, so that is what it added since). `None` when git
/// cannot tell.
fn own_commit(work: &bongos_work_engine::branch_sync::RunWork) -> Option<bool> {
    let branch = work.run_branch.as_str();
    let own_ref = format!("--exclude={branch}");
    let remote_copy = format!("--exclude=*/{branch}");
    let said = futures::executor::block_on(bongos_workflow::worktrees::Git::new("git").run(
        &work.worktree,
        &[
            "rev-list",
            "--count",
            branch,
            "--not",
            &own_ref,
            "--branches",
            &remote_copy,
            "--remotes",
            "--",
        ],
    ))
    .ok()?;
    own_commit_count(&said)
}

/// The problems of a refusal, each with its hint, one after another.
fn problems(list: &[Problem]) -> String {
    list.iter()
        .map(
            |problem| match problem.hint.as_deref().filter(|hint| !hint.is_empty()) {
                Some(hint) => format!("{}; {hint}", problem.message),
                None => problem.message.clone(),
            },
        )
        .collect::<Vec<_>>()
        .join("; ")
}

fn store_error(error: anyhow::Error) -> StartRefusal {
    StartRefusal::Store(format!("{error:#}"))
}

/// What a start did.
pub struct LanesStarted {
    pub run_id: String,
    /// A live host already runs the dispatcher; this start attached to its run.
    pub attached: bool,
    /// The dispatcher this process runs; `None` when attached.
    pub dispatcher: Option<Dispatcher>,
    /// The bound the start asked for when it attached to a dispatcher that already runs: that
    /// run keeps the bound it started with, so this one is not applied, and is kept here for the
    /// caller to report.
    pub unapplied_bound: Option<PickBound>,
}

/// The lanes of one project.
pub struct Lanes {
    pub parts: LanesParts,
    pub(crate) events: LaneEvents,
    /// The dispatcher this handle last started, while it lives.
    pub(crate) started: Rc<RefCell<Weak<Inner>>>,
}

impl Lanes {
    pub fn new(parts: LanesParts) -> Self {
        Self {
            parts,
            events: LaneEvents::default(),
            started: Rc::default(),
        }
    }

    /// The live dispatcher this handle started, if any.
    pub(crate) fn dispatcher(&self) -> Option<Dispatcher> {
        self.started.borrow().upgrade().map(Dispatcher)
    }

    /// Asks the dispatcher this handle started to evaluate `lane` again, as a full pass would, in
    /// a pass of its own after the current one ([`Dispatcher::reevaluate`]). With no live
    /// dispatcher here nothing happens.
    pub fn reevaluate(&self, lane: &LaneId, cx: &mut App) {
        if let Some(dispatcher) = self.dispatcher() {
            dispatcher.reevaluate(lane, cx);
        }
    }

    /// Starts the lanes, or attaches to the dispatcher a live host runs.
    pub fn start(&self, request: StartLanes, cx: &mut App) -> Task<Result<LanesStarted>> {
        let parts = self.parts.clone();
        let events = self.events.clone();
        let started = self.started.clone();
        let host = parts.host.clone();
        if !host.is_repository_project() {
            return Task::ready(Err(StartRefusal::NotRepositoryProject.into()));
        }
        let project = host.project_id();
        let profile = LaneProfiles::source(cx);
        let verify = profile
            .as_ref()
            .map(|profile| profile.verify_dispatcher(&project, cx));
        cx.spawn(async move |cx| {
            if let Some(verify) = verify {
                verify.await.map_err(StartRefusal::Profile)?;
            }
            if let Ok(Some(commit)) = parts.writer.read(|read| read.verified_commit()) {
                let loading = cx.update(|cx| host.load_commit(&commit, cx));
                loading.await;
            }
            // A landed change to the lane files is not adopted until the roll applies it, so the
            // table the last dispatcher kept may be an older commit than the verified one: it is
            // read too, or the start is refused for a table "not read yet".
            let kept = parts
                .writer
                .read(read_dispatcher_record)
                .ok()
                .flatten()
                .and_then(|record| record.table_commit);
            if let Some(commit) = kept {
                let loading = cx.update(|cx| host.load_commit(&commit, cx));
                loading.await;
            }
            let previous = started.borrow().upgrade().map(Dispatcher);
            let result =
                cx.update(|cx| start_verified(parts, events, project, request, previous, cx));
            if let Ok(LanesStarted {
                dispatcher: Some(dispatcher),
                ..
            }) = &result
            {
                *started.borrow_mut() = dispatcher.downgrade();
            }
            result.map_err(Into::into)
        })
    }
}

fn start_verified(
    parts: LanesParts,
    events: LaneEvents,
    project: String,
    request: StartLanes,
    previous: Option<Dispatcher>,
    cx: &mut App,
) -> Result<LanesStarted, StartRefusal> {
    let host = parts.host.clone();
    let profile = LaneProfiles::source(cx);
    let verified = parts
        .writer
        .read(|read| read.verified_commit())
        .map_err(store_error)?
        .ok_or(StartRefusal::NoVerifiedCommit)?;
    let existing = parts
        .writer
        .transact(dispatcher_record)
        .map_err(store_error)?;
    let kept = existing
        .as_ref()
        .and_then(|record| record.table_commit.clone());
    let (table_commit, table_wait) =
        table_decision(parts.policy.as_ref(), kept.as_deref(), &verified);
    let table = host
        .lane_table(&table_commit)
        .map_err(StartRefusal::Table)?;
    crate::roots::LaneTables::set(project.clone(), Arc::new(table.clone()), cx);
    let mut scope = crate::EngineScope::current(cx);
    scope.only_kind = request.only_kind.clone().or(scope.only_kind);
    if let Some(only) = &scope.only_kind
        && !table.kinds.iter().any(|kind| &kind.name == only)
    {
        return Err(StartRefusal::UnknownOnlyKind(only.clone()));
    }
    if scope.only_kind.is_none()
        && scope.runs_a_hosted_kind_of(&table)
        && let Some(runner) = &scope.runner
    {
        return Err(StartRefusal::HostedNeedsOnlyKind(runner.clone()));
    }
    scope.clone().set(cx);
    let lanes = table_lane_ids(&table, &project, profile.as_deref(), &scope);
    host.check_locations(&table, &lanes, cx)
        .map_err(StartRefusal::Locations)?;

    if let Some(record) = existing
        && host.host_live(&record.host)
    {
        return Ok(LanesStarted {
            run_id: record.run_id,
            attached: true,
            dispatcher: None,
            unapplied_bound: request.bound,
        });
    }
    // Recovery (the run engine loaded the runs before): a dead host's dispatcher run is closed
    // before the new one starts.
    crate::recovery::close_dead_dispatcher(&parts, cx).map_err(store_error)?;

    let project_default = bongos_workflow::ProjectUnattended::choice(&project, cx);
    let unattended = request.unattended.map(|value| UnattendedChoice {
        value,
        source: UnattendedSource::Start,
    });
    let mut start = StartRequest::project(project.clone());
    start.workflow = Some(
        table
            .dispatcher
            .clone()
            .unwrap_or_else(|| DEFAULT_DISPATCHER.to_string()),
    );
    start.started_by = match request.by {
        Author::Person(_) => StartedBy::Person,
        Author::Lane(_) | Author::System => StartedBy::Host,
    };
    start.unattended = Some(unattended.unwrap_or(project_default));
    start.definition_commit = Some(CommitId(verified.clone()));
    let run_id = parts
        .engine
        .start(start, cx)
        .map_err(StartRefusal::Engine)?;

    let counts = effective_counts(&table, &project, profile.as_deref(), &scope);
    let stamp = read_stamp(host.as_ref(), &table_commit);
    let now = host.now();
    let record = DispatcherRecord {
        run_id: run_id.clone(),
        host: host.host_id(),
        started: now.clone(),
        by: request.by.clone(),
        bound: request.bound.as_ref().map(RecordedBound::from),
        unattended,
        definition_commit: Some(verified.clone()),
        table_commit: Some(table_commit.clone()),
        table_wait,
        stopped_by: None,
        ended: None,
    };
    let extensions = PickExtensions::extensions(cx);
    let app: &App = cx;
    with_parts(&parts, || {
        parts.writer.transact(|tx| {
            put_dispatcher(tx, &record)?;
            clear_unstarted(tx, &*parts.engine, &extensions, &now, app)?;
            crate::store::release_ended_work_ahead(tx, &|run| {
                crate::recovery::run_over(&*parts.engine, run)
            })?;
            reconcile(tx, &counts)
        })
    })
    .map_err(store_error)?;
    let policy = crate::recovery::interruption_policy(Some(&table), crate::recovery::setting(cx));
    // The dispatcher's run is recorded already: a failure here leaves the runs waiting on a
    // person, which the next start tries again.
    if let Err(error) = crate::recovery::apply_interruption_policy(&parts, policy, cx) {
        log::error!("lanes: the interruption policy at start: {error:#}");
    }

    let dispatcher = Dispatcher::new(DispatcherConfig {
        parts,
        project,
        run_id: run_id.clone(),
        table,
        counts,
        bound: request.bound,
        max_jobs: request.max_jobs,
        unattended,
        project_default,
        verified,
        table_commit,
        stamp,
        events,
    });
    // The jobs a halted or paused lane kept through the end of the last dispatcher's run.
    if let Some(previous) = previous {
        dispatcher.take_over_hooked(&previous);
    }
    dispatcher.run(cx);
    dispatcher.resume_ahead_landings(cx);
    dispatcher.close_failed_extension_runs(cx);
    dispatcher.evaluate(true, cx);
    Ok(LanesStarted {
        run_id,
        attached: false,
        dispatcher: Some(dispatcher),
        unapplied_bound: None,
    })
}

/// The options of a pick: the effective `counts`, the `bound`, the recorded `stamp`, and the use
/// of every workflow's instances that a pick may start (the table's rules, the graph's open todos
/// and the lane jobs of `state`), a lane job with a reserved run id that has not started counting
/// as one. The dispatcher and every dry run and pick read their options here.
///
/// With no run engine in this process (a read mode) no limit is known and every lane job of a
/// workflow counts as one of its runs.
pub(crate) fn pick_options_with(
    engine: Option<&dyn JobEngine>,
    state: &LanesState,
    graph: &PickGraph,
    table: &LaneTable,
    counts: BTreeMap<String, u32>,
    bound: Option<PickBound>,
    stamp: Option<StampFile>,
) -> PickOptions {
    let mut workflows: BTreeSet<String> = table
        .rules
        .iter()
        .filter_map(|rule| {
            rule.workflow
                .as_ref()
                .map(|workflow| workflow.value.clone())
        })
        .collect();
    workflows.extend(
        graph
            .leaves()
            .filter_map(|leaf| leaf.open_todo.as_ref()?.workflow.clone()),
    );
    workflows.extend(
        state
            .lanes
            .values()
            .filter_map(|lane| lane.job.as_ref().map(|job| job.workflow.clone())),
    );
    let instances = workflows
        .into_iter()
        .map(|workflow| {
            let usage = match engine {
                Some(engine) => instance_use(engine, state, &workflow),
                None => bongos_lanes_model::InstanceUse {
                    limit: None,
                    active_runs: state
                        .lanes
                        .values()
                        .filter_map(|lane| lane.job.as_ref())
                        .filter(|job| job.workflow == workflow)
                        .map(|job| job.run_id.clone())
                        .collect(),
                    reserved: 0,
                },
            };
            (workflow, usage)
        })
        .collect();
    PickOptions {
        counts,
        instances,
        assigned: BTreeMap::new(),
        bound,
        waiting_limit: None,
        stamp,
        claimed_elsewhere: BTreeMap::new(),
        hosted: None,
        holds: BTreeMap::new(),
        pipelining: false,
        work_ahead_held: BTreeMap::new(),
    }
}

/// The lane count of each kind of `table`: the profile's, else the table's. A hosted kind counts 0
/// on an engine whose runner label is absent or differs, and 1 on the one that has it. With
/// `scope.only_kind` that kind counts 1 and every other kind 0.
pub(crate) fn effective_counts(
    table: &LaneTable,
    project: &str,
    profile: Option<&dyn crate::LaneProfileSource>,
    scope: &crate::EngineScope,
) -> BTreeMap<String, u32> {
    table
        .kinds
        .iter()
        .map(|kind| {
            let count = scope.count_of(kind).unwrap_or_else(|| {
                profile
                    .and_then(|profile| profile.count(project, &kind.name))
                    .unwrap_or(kind.count)
            });
            (kind.name.clone(), count)
        })
        .collect()
}

/// The commit the lane table is read at, from the policy's answer for `lane = None`, and the
/// reason a newer one is not adopted. `current` is the commit read now; with none, `master` is
/// read, since there is nothing to keep.
fn table_decision(
    policy: &dyn JobDefinitionPolicy,
    current: Option<&str>,
    master: &str,
) -> (String, Option<String>) {
    let reason = match policy.commit_for_job(None, master) {
        JobCommit::Use(commit) => return (commit, None),
        JobCommit::Wait(reason) => reason,
        JobCommit::StopFirst(reason) => {
            log::warn!(
                "lanes: the definition policy answered stop first for the lane table, which \
                 counts as wait: {reason}"
            );
            reason
        }
    };
    match current {
        Some(current) => (current.to_string(), Some(reason)),
        None => {
            log::warn!(
                "lanes: the definition policy waits on the lane table ({reason}), but none was \
                 read yet, so {master}'s is"
            );
            (master.to_string(), None)
        }
    }
}

/// The recorded stamp at `commit`; one that cannot be read turns the check off, logged.
fn read_stamp(host: &dyn LanesHost, commit: &str) -> Option<StampFile> {
    host.stamp(commit).unwrap_or_else(|error| {
        log::error!(
            "lanes: the graph stamp at {commit} cannot be read, so it is not checked: {error}"
        );
        None
    })
}

/// The unattended choice of a run when nothing sets one.
pub const PROJECT_UNATTENDED: UnattendedChoice = UnattendedChoice {
    value: true,
    source: UnattendedSource::Project,
};

/// The reason an extension hears for a job a crash left with no run.
pub const NOT_STARTED_BEFORE_A_CRASH: &str = "not started before a crash";

/// Clears every lane job whose reserved run never started (a crash came between the pick and the
/// start): the lane is idle again and its owner record stays, so the same lane continues the
/// task. An extension job's extensions hear [`JobChange::NotStarted`] first and may decide the
/// lane instead. Only called when no live host runs a dispatcher, so no start is in flight.
///
/// A job is unstarted only when its run has no record on disk ([`JobEngine::has_record`]), never
/// merely because the engine did not load the run: a started run the engine skipped (a damaged
/// log) keeps its job, so an extension never hands out the same work twice.
pub(crate) fn clear_unstarted(
    tx: &mut StateTx,
    engine: &dyn JobEngine,
    extensions: &[Arc<dyn PickExtension>],
    now: &str,
    cx: &App,
) -> Result<Vec<LaneId>> {
    let state = read_state_in(tx)?;
    let mut cleared = Vec::new();
    for (id, lane) in &state.lanes {
        let Some(job) = &lane.job else {
            continue;
        };
        if engine.has_record(&job.run_id, cx) {
            continue;
        }
        log::info!("lanes: {id} reserved run {} that never started", job.run_id);
        cleared.push(id.clone());
        let change = JobChange::NotStarted {
            reason: NOT_STARTED_BEFORE_A_CRASH.to_string(),
        };
        if let Some(after) = extension_job_changed(extensions, tx, id, job, change) {
            lane_after_unstarted(tx, id, &job.run_id, after, now)?;
            continue;
        }
        let mut updated = lane.clone();
        updated.job = None;
        updated.state = LaneState::Idle;
        updated.reason = None;
        put_lane(tx, &updated)?;
    }
    Ok(cleared)
}

/// Creates the lane records up to `counts`, removes the free lanes above them and asks the
/// running ones above them to stop after their job.
fn reconcile(tx: &mut StateTx, counts: &BTreeMap<String, u32>) -> Result<()> {
    let state = read_state_in(tx)?;
    let plan = reconcile_counts(counts, &state);
    for id in &plan.create {
        put_lane(tx, &LaneRecord::new(id, LaneState::Idle))?;
    }
    for id in &plan.remove_now {
        delete_lane(tx, id)?;
    }
    for id in &plan.stop_after_job {
        if let Some(lane) = state.lanes.get(id) {
            let mut lane = lane.clone();
            lane.stop_requested = Some(StopCause::Count);
            put_lane(tx, &lane)?;
        }
    }
    // A new start makes a stopped lane idle again (it takes its own stopped task first) and
    // forgets a stop recorded on a halted or paused lane. A halted or paused lane stays as it is.
    for (id, lane) in &state.lanes {
        if plan.remove_now.contains(id) || plan.stop_after_job.contains(id) {
            continue;
        }
        let mut updated = lane.clone();
        if updated.stop_requested == Some(StopCause::Stop) {
            updated.stop_requested = None;
        }
        if updated.state == LaneState::Stopped {
            updated.state = LaneState::Idle;
            updated.reason = None;
            updated.stop_requested = None;
        }
        if updated != *lane {
            put_lane(tx, &updated)?;
        }
    }
    Ok(())
}

/// What a dispatcher is made from.
pub struct DispatcherConfig {
    pub parts: LanesParts,
    pub project: String,
    /// The dispatcher's own run, every job's parent.
    pub run_id: String,
    pub table: LaneTable,
    /// The effective lane count of each kind.
    pub counts: BTreeMap<String, u32>,
    pub bound: Option<PickBound>,
    pub max_jobs: Option<u32>,
    /// The start's unattended choice.
    pub unattended: Option<UnattendedChoice>,
    /// The project's default, read when the lanes started: what a job takes when nothing nearer
    /// states a value.
    pub project_default: UnattendedChoice,
    pub verified: String,
    /// The commit `table` was read at.
    pub table_commit: String,
    /// The recorded graph stamp at `table_commit`.
    pub stamp: Option<StampFile>,
    pub events: LaneEvents,
}

/// The loop of one project's lanes. Cheap to clone.
#[derive(Clone)]
pub struct Dispatcher(pub(crate) Rc<Inner>);

pub(crate) struct Inner {
    pub(crate) config: DispatcherConfig,
    table: RefCell<LaneTable>,
    table_commit: RefCell<String>,
    verified: RefCell<String>,
    /// The effective lane count of each kind, changed at a profile or table change.
    counts: RefCell<BTreeMap<String, u32>>,
    stamp: RefCell<Option<StampFile>>,
    /// Lanes held waiting because their locations overlap another lane's, with the reason.
    overlapping: RefCell<BTreeMap<LaneId, String>>,
    /// The work-ahead counters the last pick transaction wrote, for the dry run to show.
    pipeline_counters: RefCell<Option<bongos_lanes_model::Counters>>,
    /// A pass is running.
    passing: Cell<bool>,
    /// A pass was asked for while one ran: `Some(full)`.
    again: Cell<Option<bool>>,
    passes: Cell<usize>,
    restarts: Cell<usize>,
    /// The dispatcher's run ended; no pass runs any more.
    ended: Cell<bool>,
    /// Each lane's `jobs_done` when this dispatcher first saw it, for `max_jobs`.
    baseline: RefCell<BTreeMap<LaneId, u32>>,
    triggers: RefCell<Vec<Task<()>>>,
    subscriptions: RefCell<Vec<gpui::Subscription>>,
    /// The jobs that passed the job hooks, by lane, until their `after_job` resolved. A lane
    /// listed here is not evaluated, and the dispatcher's run does not end while any is listed,
    /// except on a stop of every lane when each one listed is a started run its halted or paused
    /// lane keeps ([`Dispatcher::hooked_jobs_at_rest`]); the next dispatcher the lanes handle
    /// starts takes those over.
    ///
    /// Dropping the dispatcher drops these as they are: a pending `before_job` future is dropped
    /// and no hook gets its `after_job`. Whoever holds the dispatcher keeps it until its run
    /// ended, which is after every job here was settled or kept by a lane at rest.
    pub(crate) hooked: RefCell<BTreeMap<LaneId, HookedJob>>,
    /// The ahead jobs whose run succeeded, by run, waiting for the landings it asked for.
    /// Dropping the dispatcher drops the waits; the next one waits again on its start.
    pub(crate) ahead_landings: RefCell<BTreeMap<String, Task<()>>>,
    /// The closes of failed runs an extension asked for whose cancel failed, by run, with why.
    pub(crate) owed_closes: RefCell<BTreeMap<String, String>>,
    /// The questions to the lane wait handlers and the rechecks they asked for.
    pub(crate) waits: RefCell<WaitTracking>,
    /// The picker's reasons at each idle lane's last pick, for `task: show blockers`.
    pick_reasons: RefCell<BTreeMap<LaneId, Vec<bongos_lanes_model::Waiting>>>,
    /// Lanes whose remote claim (or claim recovery) is in flight; such a lane is not evaluated.
    claims: RefCell<BTreeSet<LaneId>>,
    /// The task each lane won on the remote, until its claim is written to the store.
    claimed: RefCell<BTreeMap<LaneId, TaskId>>,
    /// The task each lane last failed to claim; a pass that is not full does not try it again.
    declined: RefCell<BTreeMap<LaneId, TaskId>>,
    /// The tasks a claim found held on the remote by another engine's lane (or that cannot be
    /// claimed), with what a lane waiting on it shows. The picker leaves them to their holders,
    /// so a lane that lost a task takes the next one; a full pass forgets them, so a claim
    /// released meanwhile is seen at the next claim.
    claimed_elsewhere: RefCell<BTreeMap<TaskId, WaitReason>>,
    /// Every candidate each lane's claim passed over, held by whichever engine (a claim retained
    /// by a lane of this engine too), with what the lane waiting on it shows. The lane's picks
    /// leave them until a full pass forgets them, so a lane that won a later candidate does not
    /// pick the one passed over again and claim once more.
    passed_over: RefCell<BTreeMap<LaneId, BTreeMap<TaskId, WaitReason>>>,
    /// Lanes whose remote claim was looked for since this dispatcher started (a lane of the
    /// store as it is first evaluated, a lane only an owner record still names at the first
    /// pass).
    recovered: RefCell<BTreeSet<LaneId>>,
    /// Remote claims whose release is in flight, or held back while the task branch is pushed at
    /// the job's end (see `dispatch_job`), so no release starts meanwhile.
    pub(crate) releasing: RefCell<BTreeSet<(TaskId, LaneId)>>,
    /// The timed work-in-progress snapshots of running jobs whose task branch syncs with its
    /// remote, by run, each with the gate its job's end closes (see `dispatch_job`).
    pub(crate) snapshots: RefCell<BTreeMap<String, (Task<()>, SnapshotGate)>>,
    /// The remote claims this engine holds, by task and lane, as far as it knows: added when a
    /// claim is won or found by a recovery, removed only once a release answered. Each pass
    /// releases those its lanes do not hold ([`crate::remote_claims::held_claims`]), so at rest
    /// this set is exactly what the lanes hold.
    ///
    /// It lives in memory and is filled at start by reading the remote refs of the lanes the
    /// store has and of the lanes owner records name, not by listing every ref: a claim of a
    /// lane that left the store, whose owner record was cleared and whose release failed before
    /// a restart, is not found again. Both its refs stay, so others see the task as claimed by
    /// that lane until a person breaks it.
    held: RefCell<BTreeSet<(TaskId, LaneId)>>,
    /// The leaves another engine's owner finished under each task a lane of this engine took
    /// over from a released claim: the graph counts them done (see [`Dispatcher::graph`]), so no
    /// lane does them again, and this engine's release of the task writes them back. Each comes
    /// with the todo names it had when its work finished; a task whose definition changed since
    /// (or that is gone, or released) is forgotten.
    taken_finished: RefCell<BTreeMap<TaskId, crate::remote_claims::FinishedLeaves>>,
    /// The pick extensions whose [`PickExtension::refresh`] is in flight, by address: set when a
    /// pass starts one, cleared when it resolves, so one runs at a time per extension.
    refreshing: RefCell<BTreeSet<usize>>,
    /// Set while the passes a landed [`PickExtension::remote_steps`] asked for run: they start
    /// no refresh, and the extensions hear they follow up their own steps.
    follow_up: Cell<bool>,
    /// The unit a hosted job was planned for ([`crate::pick_extension::PlannedPick`]): a lane's
    /// remote claim asks for its task first. Read at each pass.
    planned: RefCell<Option<String>>,
    /// The user setting `lanes.pipelining`, read at each pass: with the table's
    /// `[pipeline].enabled` the picker may work leaves ahead of their parent.
    pipelining: Cell<bool>,
    /// The remote work-ahead records this engine holds, by leaf and lane, as far as it knows:
    /// added when a claim is won or found by a recovery, removed once a release answered. Each
    /// pass releases those no local work-ahead record shows its lane working.
    held_ahead: RefCell<BTreeSet<(TaskId, LaneId)>>,
    /// The leaf each lane won a work-ahead record of, until its evaluation settled it.
    claimed_ahead: RefCell<BTreeMap<LaneId, TaskId>>,
    /// The remote work-ahead records whose release is in flight.
    releasing_ahead: RefCell<BTreeSet<(TaskId, LaneId)>>,
    /// The work-ahead records another engine holds on the remote, by leaf, which fill the
    /// picker's [`PickOptions::work_ahead_held`]: read again at each full pass, and added to when
    /// a claim finds one.
    ahead_elsewhere: RefCell<BTreeMap<TaskId, WorkAheadRecord>>,
    /// The project's work-ahead watcher, made at the first pass that finds a work-ahead record.
    work_ahead_watch: RefCell<Option<Rc<crate::work_ahead_watch::WorkAheadWatch>>>,
}

/// The key of `extension` in [`Inner::refreshing`].
fn extension_key(extension: &Arc<dyn PickExtension>) -> usize {
    Arc::as_ptr(extension) as *const () as usize
}

/// What one lane's transaction decided.
enum LaneStep {
    /// The store moved since the snapshot: evaluate the lane again.
    Restart,
    Nothing,
    Start(PendingJob),
    /// The pick takes the first of these tasks (its candidates, best first), which must first be
    /// claimed on the remote; nothing was written.
    Claim(Vec<TaskId>),
    /// The pick works the leaf `child` ahead of its parent, whose work-ahead record must first be
    /// claimed on the remote; nothing was written.
    ClaimAhead {
        child: TaskId,
        parent: TaskId,
        edge: String,
    },
}

/// How many tasks one remote claim asks for at most, best first.
const CLAIM_CANDIDATES: usize = 16;

/// Rolls back the transaction of a lane whose pick extension assigned a job whose task the lane
/// must first claim on the remote: the claim's candidates, or none when the lane waits (the
/// claim of the task was declined, or its release is in flight). The extension's own writes go
/// with the rollback; it is asked again once the claim won.
#[derive(Debug)]
struct ClaimFirst(Vec<TaskId>);

impl std::fmt::Display for ClaimFirst {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the task of the extension's job is claimed first")
    }
}

impl std::error::Error for ClaimFirst {}

/// The task a pick extension's `assignment` gives `lane` to claim: the one its owner change
/// gives the lane, else the task of its work; `None` for a job with no task.
fn extension_task(assignment: &Assignment, lane: &LaneId) -> Option<TaskId> {
    assignment
        .owner_change
        .iter()
        .find(|change| change.lane.as_ref() == Some(lane) && change.to != OwnerState::Done)
        .map(|change| change.task.clone())
        .or_else(|| match &assignment.work {
            AssignedWork::Extension { task, .. } => task.clone(),
            AssignedWork::Leaf { task, .. } => Some(task.clone()),
        })
}

/// The time between two work-in-progress snapshots for a `push_interval_minutes` of `minutes`;
/// never under a minute.
pub(crate) fn push_interval(minutes: u32) -> Duration {
    Duration::from_secs(60 * u64::from(minutes.max(1)))
}

/// `host`'s time now in Unix seconds, `None` when its text cannot be read.
fn unix_now(host: &dyn LanesHost) -> Option<bongos_project_repo_model::authority::UnixSeconds> {
    chrono::DateTime::parse_from_rfc3339(&host.now())
        .ok()
        .map(|now| now.timestamp().max(0) as u64)
}

/// How a pass writes lane claims when the project's shared state is on a remote.
#[derive(Clone)]
struct RemoteClaims {
    state: Arc<dyn SharedState>,
    engine: EngineId,
    retry: RetryPolicy,
}

/// The task `lane` works on under `assignment`: the one an owner change gives it (taken,
/// resumed or prepared ahead; a change to done gives nothing), else the one it already holds in
/// `state`. Under a remote authority the lane must hold that task's claim before its job starts.
fn lane_task(assignment: &Assignment, state: &LanesState, lane: &LaneId) -> Option<TaskId> {
    assignment
        .owner_change
        .iter()
        .find(|change| change.lane.as_ref() == Some(lane) && change.to != OwnerState::Done)
        .map(|change| change.task.clone())
        .or_else(|| held_task(state, lane).map(|(task, _)| task.clone()))
}

/// A job whose records are committed and whose run is still to start.
#[derive(Debug, Clone)]
pub(crate) struct PendingJob {
    pub(crate) lane: LaneId,
    pub(crate) job: JobRecord,
    pub(crate) work: AssignedWork,
    pub(crate) inputs: Vec<(String, String)>,
    /// The staleness script runs before the job's run, on a prepared task's first job.
    pub(crate) refresh: Option<RefreshFirst>,
    /// The unattended choice a pick extension stated for the job.
    pub(crate) unattended: Option<UnattendedChoice>,
}

/// What a prepared task's first job checks before it starts (pick rule 8).
#[derive(Debug, Clone)]
pub(crate) struct RefreshFirst {
    /// The prepared top-level task.
    pub(crate) task: TaskId,
    /// The commit its preparation left.
    pub(crate) prepared_commit: Option<String>,
    pub(crate) refresh: Refresh,
}

impl Dispatcher {
    pub fn new(config: DispatcherConfig) -> Self {
        Self(Rc::new(Inner {
            table: RefCell::new(config.table.clone()),
            table_commit: RefCell::new(config.table_commit.clone()),
            verified: RefCell::new(config.verified.clone()),
            counts: RefCell::new(config.counts.clone()),
            stamp: RefCell::new(config.stamp.clone()),
            overlapping: RefCell::new(BTreeMap::new()),
            pipeline_counters: RefCell::new(None),
            config,
            passing: Cell::new(false),
            again: Cell::new(None),
            passes: Cell::new(0),
            restarts: Cell::new(0),
            ended: Cell::new(false),
            baseline: RefCell::new(BTreeMap::new()),
            triggers: RefCell::new(Vec::new()),
            subscriptions: RefCell::new(Vec::new()),
            hooked: RefCell::new(BTreeMap::new()),
            ahead_landings: RefCell::new(BTreeMap::new()),
            owed_closes: RefCell::new(BTreeMap::new()),
            waits: RefCell::new(WaitTracking::default()),
            pick_reasons: RefCell::new(BTreeMap::new()),
            claims: RefCell::new(BTreeSet::new()),
            claimed: RefCell::new(BTreeMap::new()),
            declined: RefCell::new(BTreeMap::new()),
            claimed_elsewhere: RefCell::new(BTreeMap::new()),
            passed_over: RefCell::new(BTreeMap::new()),
            recovered: RefCell::new(BTreeSet::new()),
            releasing: RefCell::new(BTreeSet::new()),
            snapshots: RefCell::new(BTreeMap::new()),
            held: RefCell::new(BTreeSet::new()),
            taken_finished: RefCell::new(BTreeMap::new()),
            refreshing: RefCell::new(BTreeSet::new()),
            follow_up: Cell::new(false),
            planned: RefCell::new(None),
            pipelining: Cell::new(false),
            held_ahead: RefCell::new(BTreeSet::new()),
            claimed_ahead: RefCell::new(BTreeMap::new()),
            releasing_ahead: RefCell::new(BTreeSet::new()),
            ahead_elsewhere: RefCell::new(BTreeMap::new()),
            work_ahead_watch: RefCell::new(None),
        }))
    }

    /// The host's graph, with the leaves taken over finished from a released claim counted
    /// done; `None` when the project is not loaded. Those of a task the graph no longer has, or
    /// whose definition changed since in a way that matters
    /// ([`crate::remote_claims::marker_holds`]), are forgotten.
    pub(crate) fn graph(&self, cx: &App) -> Option<PickGraph> {
        let mut graph = self.parts().host.graph(cx)?;
        let mut taken = self.0.taken_finished.borrow_mut();
        taken.retain(|task, (leaves, todos)| {
            let now = crate::remote_claims::leaves_now(&graph, task);
            now.is_some()
                && crate::remote_claims::marker_holds(
                    OwnerState::Active,
                    leaves,
                    todos,
                    now.as_ref(),
                )
        });
        for (task, (leaves, todos)) in taken.iter() {
            graph.mark_finished(
                task,
                leaves
                    .iter()
                    .map(|leaf| (leaf.as_str(), todos.get(leaf).map(Vec::as_slice))),
            );
        }
        Some(graph)
    }

    /// Counts the leaves `finished` (with their todos) under `task` done from now on, finished
    /// by an earlier owner.
    fn take_finished(&self, task: &TaskId, (leaves, todos): crate::remote_claims::FinishedLeaves) {
        if leaves.is_empty() {
            return;
        }
        let mut taken = self.0.taken_finished.borrow_mut();
        let entry = taken.entry(task.clone()).or_default();
        entry.0.extend(leaves);
        entry.1.extend(todos);
    }

    pub(crate) fn downgrade(&self) -> Weak<Inner> {
        Rc::downgrade(&self.0)
    }

    pub(crate) fn parts(&self) -> &LanesParts {
        &self.0.config.parts
    }

    /// The dispatcher's own run.
    pub fn run_id(&self) -> &str {
        &self.0.config.run_id
    }

    /// Whether the dispatcher's run ended; no pass runs any more.
    pub fn has_ended(&self) -> bool {
        self.0.ended.get()
    }

    /// How many passes ran, for tests.
    pub fn passes(&self) -> usize {
        self.0.passes.get()
    }

    /// How many lane evaluations started again because the state moved, for tests.
    pub fn restarts(&self) -> usize {
        self.0.restarts.get()
    }

    pub(crate) fn table(&self) -> LaneTable {
        self.0.table.borrow().clone()
    }

    /// Listens for the triggers of a pass: run status changes, committed state transactions,
    /// new verified commits and the timer.
    pub fn run(&self, cx: &mut App) {
        let parts = self.parts().clone();
        let weak = self.downgrade();
        parts.engine.observe(
            Box::new(move |event, cx| {
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                let event = event.clone();
                cx.defer(move |cx| Dispatcher(inner).on_workflow_event(&event, cx));
            }),
            cx,
        );

        let mut triggers = Vec::new();
        let mut states = parts.writer.subscribe();
        let weak = self.downgrade();
        triggers.push(cx.spawn(async move |cx| {
            while states.next().await.is_some() {
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                cx.update(|cx| Dispatcher(inner).evaluate(false, cx));
            }
        }));

        if let Some(mut events) = parts.host.repo_events() {
            let weak = self.downgrade();
            triggers.push(cx.spawn(async move |cx| {
                while let Some(event) = events.next().await {
                    let Some(inner) = weak.upgrade() else {
                        return;
                    };
                    if let RepoEvent::VerifiedCommitChanged { commit } = event {
                        let dispatcher = Dispatcher(inner);
                        let loading =
                            cx.update(|cx| dispatcher.parts().host.load_commit(&commit, cx));
                        loading.await;
                        cx.update(|cx| dispatcher.verified_commit_changed(commit, cx));
                    }
                }
            }));
        }

        let interval = parts.host.reevaluate_interval(cx);
        let weak = self.downgrade();
        triggers.push(cx.spawn(async move |cx| {
            loop {
                cx.background_executor().timer(interval).await;
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                let dispatcher = Dispatcher(inner);
                // The merged pull requests are read first, at most every `pr_poll_seconds`; a
                // task they free is taken by a pass after the writes.
                let watching = cx.update(|cx| {
                    let authority = if dispatcher.remote_claims().is_some() {
                        pr_watch::Authority::Remote
                    } else {
                        pr_watch::Authority::Local
                    };
                    let watching = pr_watch::run(pr_watch::Trigger::Tick, authority, cx);
                    dispatcher.evaluate(true, cx);
                    watching
                });
                drop(dispatcher);
                if let Some(watching) = watching
                    && watching.await > 0
                    && let Some(inner) = weak.upgrade()
                {
                    cx.update(|cx| Dispatcher(inner).evaluate(true, cx));
                }
            }
        }));
        self.0.triggers.borrow_mut().extend(triggers);

        let weak = self.downgrade();
        let profile_changed = cx.observe_global::<LaneProfiles>(move |cx| {
            if let Some(inner) = weak.upgrade() {
                Dispatcher(inner).counts_changed(cx);
            }
        });
        self.0.subscriptions.borrow_mut().push(profile_changed);
    }

    /// The verified commit the dispatcher knows now.
    pub(crate) fn verified(&self) -> String {
        self.0.verified.borrow().clone()
    }

    /// The commit the lane table is read at now.
    pub fn table_commit(&self) -> String {
        self.0.table_commit.borrow().clone()
    }

    /// A new verified commit. The definition policy, asked for `lane = None`, decides whether its
    /// lane table is adopted: then its table, its stamp and the counts they give apply. Either
    /// way the record says which table is read and why a newer one waits; then a full pass.
    pub fn verified_commit_changed(&self, commit: String, cx: &mut App) {
        let parts = self.parts().clone();
        let current = self.table_commit();
        let (adopt, mut wait) = table_decision(parts.policy.as_ref(), Some(&current), &commit);
        *self.0.verified.borrow_mut() = commit;
        let table_commit = if adopt == current {
            current
        } else {
            match parts.host.lane_table(&adopt) {
                Ok(table) => {
                    *self.0.table.borrow_mut() = table;
                    *self.0.stamp.borrow_mut() = read_stamp(parts.host.as_ref(), &adopt);
                    *self.0.table_commit.borrow_mut() = adopt.clone();
                    adopt
                }
                Err(error) => {
                    log::error!("lanes: the lane table at {adopt} cannot be read: {error}");
                    wait = Some(format!("the lane table at {adopt} cannot be read: {error}"));
                    current
                }
            }
        };
        let recorded = parts.writer.transact(|tx| {
            let Some(mut record) = dispatcher_record(tx)? else {
                return Ok(());
            };
            if record.run_id != self.0.config.run_id {
                return Ok(());
            }
            let table_commit = Some(table_commit.clone());
            if record.table_commit != table_commit || record.table_wait != wait {
                record.table_commit = table_commit;
                record.table_wait = wait.clone();
                put_dispatcher(tx, &record)?;
            }
            Ok(())
        });
        if let Err(error) = recorded {
            log::error!("lanes: recording the lane table commit: {error:#}");
        }
        self.apply_counts(cx);
        self.evaluate(true, cx);
    }

    /// The project profile changed: its lane counts apply now, at each lane's job boundary.
    pub fn counts_changed(&self, cx: &mut App) {
        if self.apply_counts(cx) {
            self.evaluate(true, cx);
        }
    }

    /// The effective counts now, from the table and the profile, applied with no restart: lanes up
    /// to a raised count are made (held waiting while their locations overlap another lane's),
    /// free lanes above a lowered count are removed with their task stopped, and running ones
    /// stop after their job. A lane removed is never reset; its trees stay on disk as they are.
    /// Returns whether anything changed.
    fn apply_counts(&self, cx: &mut App) -> bool {
        let parts = self.parts().clone();
        let table = self.table();
        let profile = LaneProfiles::source(cx);
        let scope = crate::EngineScope::current(cx);
        let counts = effective_counts(&table, &self.0.config.project, profile.as_deref(), &scope);
        if counts == *self.0.counts.borrow() {
            return false;
        }
        let lanes = table_lane_ids(&table, &self.0.config.project, profile.as_deref(), &scope);
        let overlap = parts.host.check_locations(&table, &lanes, cx).err();
        let existing = match parts.writer.read(crate::store::read_state) {
            Ok(state) => state.lanes.into_keys().collect::<BTreeSet<_>>(),
            Err(error) => {
                log::error!("lanes: reading the lanes state for a count change: {error:#}");
                return false;
            }
        };
        {
            let mut overlapping = self.0.overlapping.borrow_mut();
            match &overlap {
                None => overlapping.clear(),
                Some(found) => {
                    let reason = problems(found);
                    overlapping.retain(|lane, _| lanes.contains(lane));
                    for lane in &lanes {
                        if !existing.contains(lane) || overlapping.contains_key(lane) {
                            overlapping.insert(lane.clone(), reason.clone());
                        }
                    }
                }
            }
        }
        let held = self.0.overlapping.borrow().clone();
        let now = parts.host.now();
        let result = parts
            .writer
            .transact(|tx| change_counts(tx, &counts, &held, &now));
        match result {
            Ok(()) => {
                *self.0.counts.borrow_mut() = counts;
                true
            }
            Err(error) => {
                log::error!("lanes: applying a count change: {error:#}");
                false
            }
        }
    }

    /// A lane command asks the lanes to look for work now.
    pub fn pick_now(&self, cx: &mut App) {
        self.evaluate(true, cx);
    }

    /// Asks for a pass that evaluates `lane` as a full pass would. It is never evaluated here: the
    /// request is queued and a pass runs once the current update ends, after the pass running now
    /// if one runs. A request for a lane already queued merges with it, so the lane is evaluated
    /// once.
    pub fn reevaluate(&self, lane: &LaneId, cx: &mut App) {
        if self.has_ended() || !self.0.waits.borrow_mut().request(lane.clone()) {
            return;
        }
        let this = self.clone();
        cx.defer(move |cx| {
            // A pass that ran meanwhile took the request already.
            if this.0.waits.borrow().has_due() {
                this.evaluate(false, cx);
            }
        });
    }

    /// Runs a pass after the current one, or now when none runs.
    pub(crate) fn schedule(&self, full: bool, cx: &mut App) {
        let this = self.clone();
        cx.defer(move |cx| this.evaluate(full, cx));
    }

    /// One pass over the lanes. `full` also looks at lanes waiting on their environment. A pass
    /// asked for while one runs runs right after it.
    pub fn evaluate(&self, full: bool, cx: &mut App) {
        let inner = &self.0;
        if inner.ended.get() {
            return;
        }
        if inner.passing.get() {
            let pending = inner.again.get().unwrap_or(false);
            inner.again.set(Some(pending || full));
            return;
        }
        inner.passing.set(true);
        let mut full = full;
        loop {
            self.pass(full, cx);
            match inner.again.take() {
                Some(next) => full = next,
                None => break,
            }
        }
        inner.passing.set(false);
        self.refresh_work_ahead(cx);
        if self.end_if_at_rest(cx) {
            inner.ended.set(true);
        } else if self.run_ended() {
            inner.ended.set(true);
            self.forget_pick_reasons(cx);
        }
    }

    /// Lets the work-ahead watcher look at the records again. No watcher is made until a record
    /// exists, so a project that does not pipeline gets none.
    fn refresh_work_ahead(&self, cx: &mut App) {
        let existing = self.0.work_ahead_watch.borrow().clone();
        let watch = match existing {
            Some(watch) => watch,
            None => {
                let any = self
                    .parts()
                    .writer
                    .read(crate::store::read_work_ahead)
                    .is_ok_and(|records| records.values().any(|record| record.engine.is_none()));
                if !any {
                    return;
                }
                let remote_poll = std::time::Duration::from_secs(u64::from(
                    self.0.table.borrow().pipeline.remote_poll_seconds,
                ));
                let watch = crate::work_ahead_watch::WorkAheadWatch::for_dispatcher(
                    self.parts(),
                    remote_poll,
                    cx,
                );
                *self.0.work_ahead_watch.borrow_mut() = Some(watch.clone());
                watch
            }
        };
        watch.refresh(cx);
    }

    /// Drops this project's picker reasons, as its dispatcher's run ended.
    pub(crate) fn forget_pick_reasons(&self, cx: &App) {
        self.0.pick_reasons.borrow_mut().clear();
        if let Some(runs) = cx.try_global::<LaneRuns>() {
            runs.clear_pick_reasons(&self.0.config.project);
        }
    }

    /// Whether nothing is left for the lanes to take (`lanes.exit_when_idle`): no wait handler
    /// question or recheck and no ahead job's landing is pending, no lane is waiting or holds a
    /// job, and the picker gives every idle lane nothing but finished tasks or tasks outside the
    /// bound. A task that waits on something that may still change (a dependency, an instance
    /// limit, a hold, a stale graph) is something left.
    pub(crate) fn nothing_left_to_take(&self, cx: &App) -> bool {
        if !self.0.waits.borrow().is_settled()
            || !self.0.ahead_landings.borrow().is_empty()
            || !self.0.claims.borrow().is_empty()
        {
            return false;
        }
        let parts = self.parts();
        let Some(graph) = self.graph(cx) else {
            return false;
        };
        let extensions = PickExtensions::extensions(cx);
        let project = &self.0.config.project;
        let Ok((state, work_ahead, holds)) = parts.writer.read(|read| {
            Ok((
                read_state(read)?,
                read_work_ahead(read)?,
                extension_holds(&extensions, read, project, &graph),
            ))
        }) else {
            return false;
        };
        // An extension that has not seen what its holds need yet may still hold anything.
        let Holds::Ready(holds) = holds else {
            return false;
        };
        let busy = |lane: &LaneRecord| {
            lane.job.is_some() || matches!(lane.state, LaneState::Running | LaneState::Waiting)
        };
        if state.lanes.is_empty() || state.lanes.values().any(busy) {
            return false;
        }
        let table = self.0.table.borrow();
        let mut options = self.pick_options(&state, &graph, &table);
        options.work_ahead_held = self.with_ahead_elsewhere(live_work_ahead(work_ahead, &graph));
        merge_holds(&mut options, &holds);
        let left_nothing = |reasons: &[bongos_lanes_model::Waiting]| {
            reasons
                .iter()
                .all(|waiting| matches!(waiting.reason, WaitReason::Finished | WaitReason::Bound))
        };
        state
            .lanes
            .values()
            .filter(|lane| lane.state == LaneState::Idle)
            .all(
                |lane| match pick(&graph, &state, &table, &lane.id(), &options) {
                    PickOutcome::Nothing { reasons, .. } => left_nothing(&reasons),
                    PickOutcome::Assign(_) | PickOutcome::Hold(_) => false,
                },
            )
    }

    /// Whether the dispatcher's record says its run ended (another handle ended it).
    fn run_ended(&self) -> bool {
        self.parts()
            .writer
            .transact(dispatcher_record)
            .is_ok_and(|record| record.is_some_and(|record| record.ended.is_some()))
    }

    /// Starts the [`PickExtension::refresh`] of every extension that has none in flight. None is
    /// awaited here: the lane transactions of this pass use each extension's cache as it is, and
    /// a refresh that changed it passes again once it resolves.
    fn start_refreshes(&self, cx: &mut App) {
        let project = &self.0.config.project;
        for extension in PickExtensions::extensions(cx) {
            let key = extension_key(&extension);
            if !self.0.refreshing.borrow_mut().insert(key) {
                continue;
            }
            let refresh = extension.refresh(project, cx);
            let weak = self.downgrade();
            let project = project.clone();
            cx.spawn(async move |cx| {
                let changed = refresh.await;
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                inner.refreshing.borrow_mut().remove(&key);
                if changed {
                    cx.update(|cx| Dispatcher(inner).evaluate(false, cx));
                } else {
                    log::debug!("lanes: a pick extension's refresh changed nothing for {project}");
                }
            })
            .detach();
        }
    }

    /// Starts the [`PickExtension::remote_steps`] the lanes of this pass asked for. None is awaited
    /// here; one that resolves `true` passes again.
    fn start_remote_steps(&self, cx: &mut App) {
        let project = &self.0.config.project;
        let extensions = PickExtensions::extensions(cx);
        if extensions.is_empty() {
            return;
        }
        let steps = self.parts().writer.read(|read| {
            Ok(extensions
                .iter()
                .flat_map(|extension| extension.remote_steps(read, project, cx))
                .collect::<Vec<_>>())
        });
        let steps = match steps {
            Ok(steps) => steps,
            Err(error) => {
                log::error!(
                    "lanes: reading the lanes for the pick extensions' remote steps: {error:#}"
                );
                return;
            }
        };
        for step in steps {
            let weak = self.downgrade();
            cx.spawn(async move |cx| {
                if !step.await {
                    return;
                }
                if let Some(inner) = weak.upgrade() {
                    cx.update(|cx| {
                        let dispatcher = Dispatcher(inner);
                        let before = dispatcher.0.follow_up.replace(true);
                        dispatcher.evaluate(false, cx);
                        dispatcher.0.follow_up.set(before);
                    });
                }
            })
            .detach();
        }
    }

    fn pass(&self, full: bool, cx: &mut App) {
        self.0.passes.set(self.0.passes.get() + 1);
        // A pass that follows up a landed remote step uses the caches as that step left them.
        let follow_up = self.0.follow_up.get();
        if !follow_up {
            self.start_refreshes(cx);
        }
        for extension in PickExtensions::extensions(cx) {
            extension.pass_starts(&self.0.config.project, follow_up);
        }
        // The reasons are rebuilt from the lanes this pass evaluates.
        self.0.pick_reasons.borrow_mut().clear();
        // The unit a hosted job was planned for, as the host last set it.
        *self.0.planned.borrow_mut() = crate::pick_extension::PlannedPick::current(cx);
        self.0.pipelining.set(pipelining_setting(cx));
        // A full pass asks the remote again who holds a task.
        if full {
            self.0.claimed_elsewhere.borrow_mut().clear();
            self.0.passed_over.borrow_mut().clear();
            self.refresh_ahead_elsewhere(cx);
        }
        let writer = &self.parts().writer;
        if let Err(error) = writer.transact(|tx| self.forget_stopped_above_count(tx)) {
            log::error!("lanes: removing the stopped lanes above their count: {error:#}");
        }
        let lanes = match self.begin_pass(cx) {
            Ok(state) => {
                self.sweep_hooked(&state, cx);
                state.lanes.into_keys().collect::<Vec<_>>()
            }
            Err(error) => {
                log::error!("lanes: reading the lanes state: {error:#}");
                return;
            }
        };
        // A lane whose recheck came due is evaluated as a full pass would.
        let due = self.take_due();
        for lane in lanes {
            let full = full || due.contains(&lane);
            if let Err(error) = self.evaluate_lane(&lane, full, cx) {
                log::error!("lanes: evaluating {lane}: {error:#}");
            }
        }
        self.start_remote_steps(cx);
        self.settle_waits(cx);
        if let Some(runs) = cx.try_global::<LaneRuns>() {
            let mut reasons = BTreeMap::new();
            for waiting in self.0.pick_reasons.borrow().values().flatten() {
                reasons
                    .entry(waiting.task.clone())
                    .or_insert_with(|| waiting.reason.clone());
            }
            runs.set_pick_reasons(&self.0.config.project, reasons);
        }
    }

    fn evaluate_lane(&self, lane: &LaneId, full: bool, cx: &mut App) -> Result<()> {
        // A job in the job hooks keeps its lane until the hooks' `after_job` resolved.
        if self.0.hooked.borrow().contains_key(lane) || self.0.claims.borrow().contains(lane) {
            return Ok(());
        }
        let parts = self.parts().clone();
        let remote = self.remote_claims();
        if let Some(remote) = &remote
            && !self.0.recovered.borrow().contains(lane)
        {
            self.recover_claim(lane.clone(), remote.clone(), true, cx);
            return Ok(());
        }
        let runs_on = remote.as_ref().map(|remote| {
            crate::engine_scope::runs_on_label(
                &self.0.table.borrow(),
                &lane.kind,
                &remote.engine.to_string(),
            )
        });
        let extensions = PickExtensions::extensions(cx);
        for _ in 0..MAX_RESTARTS {
            let master = self.0.verified.borrow().clone();
            let commit = parts.policy.commit_for_job(Some(lane), &master);
            let generation = parts.writer.generation()?;
            let Some(graph) = self.graph(cx) else {
                return Ok(());
            };
            let graph = Arc::new(graph);
            let now = parts.host.now();
            let transact = || {
                with_parts(&parts, || {
                    parts.writer.transact(|tx| {
                        // A retried attempt starts from none, so it leaves no stale counters.
                        *self.0.pipeline_counters.borrow_mut() = None;
                        self.lane_transaction(
                            tx,
                            lane,
                            full,
                            generation,
                            &graph,
                            &commit,
                            &now,
                            &extensions,
                            runs_on.as_deref(),
                        )
                    })
                })
            };
            let step = if extensions.is_empty() {
                transact()
            } else {
                let context = PickContext {
                    project: self.0.config.project.clone(),
                    table: Arc::new(self.0.table.borrow().clone()),
                    graph: graph.clone(),
                    commit: match &commit {
                        JobCommit::Use(commit) => Some(commit.clone()),
                        JobCommit::Wait(_) | JobCommit::StopFirst(_) => None,
                    },
                };
                with_pick_context(context, || {
                    with_pick_extensions(extensions.clone(), transact)
                })
            };
            let step = match step {
                Ok(step) => step,
                Err(error) => match error.downcast::<ClaimFirst>() {
                    Ok(ClaimFirst(candidates)) if candidates.is_empty() => LaneStep::Nothing,
                    Ok(ClaimFirst(candidates)) => LaneStep::Claim(candidates),
                    Err(error) => return Err(error),
                },
            };
            if let Some(counters) = self.0.pipeline_counters.borrow_mut().take() {
                crate::dry_run::PipelineCounters::set(&self.0.config.project, counters, cx);
            }
            match step {
                LaneStep::Restart => self.0.restarts.set(self.0.restarts.get() + 1),
                LaneStep::Nothing => {
                    self.drop_unused_claim(lane, cx);
                    return Ok(());
                }
                LaneStep::Start(job) => {
                    self.drop_unused_claim(lane, cx);
                    self.0.declined.borrow_mut().remove(lane);
                    self.start_job(job, cx);
                    return Ok(());
                }
                LaneStep::ClaimAhead {
                    child,
                    parent,
                    edge,
                } => {
                    self.drop_unused_claim(lane, cx);
                    if let Some(remote) = remote {
                        self.claim_ahead_on_remote(lane.clone(), child, parent, edge, remote, cx);
                    }
                    return Ok(());
                }
                LaneStep::Claim(candidates) => {
                    self.drop_unused_claim(lane, cx);
                    // A lane whose claim a pick extension keeps claims nothing new until that
                    // claim is released: its lane ref names the kept task until then, so a
                    // restart recovers the claim into the held set and a pass releases it.
                    if let Some(kept) = self.kept_claim_of(lane, cx) {
                        self.rest_lane(
                            lane,
                            LaneState::Idle,
                            WaitReason::Other(format!(
                                "waits for the claim on {kept} to be released"
                            )),
                        );
                        return Ok(());
                    }
                    if let Some(remote) = remote {
                        self.claim_on_remote(lane.clone(), candidates, remote, cx);
                    }
                    return Ok(());
                }
            }
        }
        log::warn!("lanes: {lane} not evaluated, the state kept moving");
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn lane_transaction(
        &self,
        tx: &mut StateTx,
        lane: &LaneId,
        full: bool,
        generation: u64,
        graph: &PickGraph,
        commit: &JobCommit,
        now: &str,
        extensions: &[Arc<dyn PickExtension>],
        runs_on: Option<&str>,
    ) -> Result<LaneStep> {
        if tx.generation()? != generation {
            return Ok(LaneStep::Restart);
        }
        let state = read_state_in(tx)?;
        let Some(record) = state.lanes.get(lane) else {
            return Ok(LaneStep::Nothing);
        };
        let free = record.state == LaneState::Idle || (full && record.state == LaneState::Waiting);
        if !free || record.job.is_some() || !self.lane_exists(lane) {
            return Ok(LaneStep::Nothing);
        }
        // A lane waiting on a person is evaluated again only once `lanes: resume` cleared it.
        if record.state == LaneState::Waiting
            && ask_in(tx, lane)?.is_some_and(|ask| ask.applies_to(record))
        {
            return Ok(LaneStep::Nothing);
        }
        if let Some(reason) = self.0.overlapping.borrow().get(lane) {
            let mut held = record.clone();
            held.state = LaneState::Waiting;
            held.reason = Some(WaitReason::Environment(reason.clone()));
            write_lane_if_changed(tx, record, &held)?;
            return Ok(LaneStep::Nothing);
        }
        let mut updated = record.clone();
        if updated.stop_requested.is_some() {
            updated.state = LaneState::Idle;
            self.stop_at_boundary(tx, &state, &updated, now)?;
            return Ok(LaneStep::Nothing);
        }
        if updated.pause_requested {
            updated.state = LaneState::Paused;
            updated.pause_requested = false;
            updated.reason = Some(paused_reason(&record.reason));
            put_lane(tx, &updated)?;
            return Ok(LaneStep::Nothing);
        }
        if let Some(max) = self.0.config.max_jobs {
            let base = *self
                .0
                .baseline
                .borrow_mut()
                .entry(lane.clone())
                .or_insert(record.jobs_done);
            if record.jobs_done.saturating_sub(base) >= max {
                self.stop_for_bound(tx, &state, updated, now)?;
                return Ok(LaneStep::Nothing);
            }
        }
        let commit = match commit {
            JobCommit::Use(commit) => commit.clone(),
            JobCommit::Wait(reason) => {
                updated.state = LaneState::Idle;
                updated.reason = Some(WaitReason::Other(reason.clone()));
                write_lane_if_changed(tx, record, &updated)?;
                return Ok(LaneStep::Nothing);
            }
            JobCommit::StopFirst(_) => {
                updated.state = LaneState::Idle;
                updated.stop_requested = Some(StopCause::Rollout);
                self.stop_at_boundary(tx, &state, &updated, now)?;
                return Ok(LaneStep::Nothing);
            }
        };

        let after_extensions;
        let state = if extensions.is_empty() {
            &state
        } else {
            match extension_pick(extensions, PickPoint::Before, tx, lane) {
                ExtensionPick::Pass => {}
                decided => {
                    return self
                        .extension_decided(tx, lane, updated, decided, commit, now, full, runs_on);
                }
            }
            // An extension may have written in this transaction; the picker reads after it.
            after_extensions = read_state_in(tx)?;
            &after_extensions
        };
        // The holds are read in this transaction, after `before_pick`, so holds and pick see one
        // state.
        let holds = if extensions.is_empty() {
            BTreeMap::new()
        } else {
            match extension_holds(extensions, &tx.as_read(), &self.0.config.project, graph) {
                Holds::Ready(holds) => holds,
                // The lane stays as it is until the extension's refresh lands.
                Holds::NotReady(why) => {
                    log::debug!("lanes: {lane} does not pick yet: {why}");
                    self.0.pick_reasons.borrow_mut().remove(lane);
                    return Ok(LaneStep::Nothing);
                }
            }
        };
        let table = self.0.table.borrow();
        let mut options = self.pick_options(state, graph, &table);
        // Read in this transaction, so two lanes freeing at once never take one leaf ahead.
        options.work_ahead_held =
            self.with_ahead_elsewhere(live_work_ahead(read_work_ahead_in(tx)?, graph));
        merge_holds(&mut options, &holds);
        if let Some(passed) = self.0.passed_over.borrow().get(lane) {
            for (task, reason) in passed {
                options
                    .claimed_elsewhere
                    .entry(task.clone())
                    .or_insert_with(|| reason.clone());
            }
        }
        let planned = self.0.planned.borrow().clone();
        let outcome = pick_planned(graph, state, &table, lane, &options, planned.as_deref());
        if table.pipeline.enabled && options.pipelining {
            // A child's judgement is counted only when it differs from the last recorded one, so
            // a pass that finds everything as it was writes nothing.
            let lines = bongos_lanes_model::judge(graph, state, &table, lane, &options).lines;
            let every_other_lane_busy = state
                .lanes
                .iter()
                .all(|(id, record)| id == lane || record.job.is_some());
            // Only a leaf this lane is assigned ahead of its parent counts as possible.
            let taking = match &outcome {
                PickOutcome::Assign(assignment) if assignment.work_ahead.is_some() => {
                    match &assignment.work {
                        AssignedWork::Leaf { task, .. } => Some(task.clone()),
                        _ => None,
                    }
                }
                _ => None,
            };
            if let Some(counters) = crate::pipeline_counters::record_judgements(
                tx,
                &self.0.config.run_id,
                lane,
                &lines,
                every_other_lane_busy,
                taking.as_ref(),
            )? {
                *self.0.pipeline_counters.borrow_mut() = Some(counters);
            }
        }
        match &outcome {
            PickOutcome::Nothing { reasons, .. } => {
                self.0
                    .pick_reasons
                    .borrow_mut()
                    .insert(lane.clone(), reasons.clone());
            }
            _ => {
                self.0.pick_reasons.borrow_mut().remove(lane);
            }
        }
        match outcome {
            PickOutcome::Assign(assignment) => {
                // `runs_on` is set only when claims go to a remote authority.
                if let Some(runs_on) = runs_on
                    && let (Some((parent, edge)), AssignedWork::Leaf { task: child, .. }) =
                        (&assignment.work_ahead, &assignment.work)
                {
                    // A leaf worked ahead of its parent is worked only while the lane holds its
                    // work-ahead record on the remote, taken with no task ref: the top-level
                    // task's claim and owner stay as they are.
                    if !self.holds_work_ahead(child, lane) {
                        if self.claim_waits(child, lane, full)
                            || self
                                .0
                                .releasing_ahead
                                .borrow()
                                .iter()
                                .any(|(releasing, _)| releasing == child)
                        {
                            return Ok(LaneStep::Nothing);
                        }
                        return Ok(LaneStep::ClaimAhead {
                            child: child.clone(),
                            parent: parent.clone(),
                            edge: edge.clone(),
                        });
                    }
                    updated.runs_on = Some(runs_on.to_string());
                } else if let Some(runs_on) = runs_on {
                    // The lane works on a task only while it holds that task's claim on the
                    // remote: a task it takes, and one of its own it resumes (stopped or ahead)
                    // after its claim was released, are claimed first. A claim whose release is
                    // in flight is not held.
                    if let Some(task) = lane_task(&assignment, state, lane)
                        && self.0.claimed.borrow().get(lane) != Some(&task)
                        && !self.holds_claim(&task, lane)
                    {
                        // The lane's own finished task turns done now: that never waits on the
                        // next claim, which may be deferred, declined or lost.
                        let done: Vec<OwnerChange> = assignment
                            .owner_change
                            .iter()
                            .filter(|change| change.task != task && change.to == OwnerState::Done)
                            .cloned()
                            .collect();
                        apply_owner_changes(tx, state, &done, lane, now)?;
                        // A task this lane failed to claim waits for a full pass, and one whose
                        // release is in flight waits for it to land (the lane is evaluated again
                        // then).
                        if self.claim_waits(&task, lane, full) {
                            return Ok(LaneStep::Nothing);
                        }
                        // The other tasks the lane could take follow, so a task another engine
                        // holds gives way to the next.
                        // The unit the job was planned for is the pick when the lane can take it,
                        // and leads the others when its claim is lost.
                        let mut candidates = vec![task.clone()];
                        candidates.extend(
                            claim_candidates(
                                graph,
                                state,
                                &table,
                                lane,
                                &options,
                                planned.as_deref(),
                            )
                            .into_iter()
                            .filter(|candidate| candidate != &task),
                        );
                        candidates.truncate(CLAIM_CANDIDATES);
                        return Ok(LaneStep::Claim(candidates));
                    }
                    updated.runs_on = Some(runs_on.to_string());
                }
                if let (Some(_), AssignedWork::Leaf { task, .. }) =
                    (&assignment.work_ahead, &assignment.work)
                {
                    let counters = crate::pipeline_counters::record_taken(
                        tx,
                        &self.0.config.run_id,
                        lane,
                        task,
                    )?;
                    *self.0.pipeline_counters.borrow_mut() = Some(counters);
                }
                assign_job(tx, state, lane, updated, assignment, commit, now)
            }
            PickOutcome::Nothing {
                reasons,
                owner_change,
            } => {
                apply_owner_changes(tx, state, &owner_change, lane, now)?;
                if !extensions.is_empty() {
                    match extension_pick(extensions, PickPoint::After, tx, lane) {
                        ExtensionPick::Pass => {}
                        decided => {
                            return self.extension_decided(
                                tx, lane, updated, decided, commit, now, full, runs_on,
                            );
                        }
                    }
                }
                if self.0.config.bound.is_some() && only_bound(&reasons) {
                    self.stop_for_bound(tx, state, updated, now)?;
                    return Ok(LaneStep::Nothing);
                }
                updated.state = LaneState::Idle;
                updated.reason = Some(lane_idle_reason(reasons, &options.claimed_elsewhere));
                write_lane_if_changed(tx, record, &updated)?;
                Ok(LaneStep::Nothing)
            }
            PickOutcome::Hold(hold) => {
                updated.state = LaneState::Idle;
                updated.reason = Some(WaitReason::Held {
                    reason: format!("{}: {}", hold.task, hold.reason),
                });
                write_lane_if_changed(tx, record, &updated)?;
                Ok(LaneStep::Nothing)
            }
        }
    }

    /// Whether a lane's claim of `task` waits: a task this lane failed to claim, or one its claim
    /// passed over, waits for a full pass, and one whose release is in flight waits for it to
    /// land (the lane is evaluated again then).
    fn claim_waits(&self, task: &TaskId, lane: &LaneId, full: bool) -> bool {
        (!full
            && (self.0.declined.borrow().get(lane) == Some(task)
                || self
                    .0
                    .passed_over
                    .borrow()
                    .get(lane)
                    .is_some_and(|passed| passed.contains_key(task))))
            || self
                .0
                .releasing
                .borrow()
                .iter()
                .any(|(releasing, _)| releasing == task)
    }

    /// Applies an extension's answer other than `Pass` to the free lane `updated`. Under a remote
    /// authority (`runs_on` set) an assignment whose task the lane does not hold on the remote
    /// rolls the transaction back ([`ClaimFirst`]): the lane claims the task first, as for a
    /// pick of its own.
    #[allow(clippy::too_many_arguments)]
    fn extension_decided(
        &self,
        tx: &mut StateTx,
        lane: &LaneId,
        mut updated: LaneRecord,
        decided: ExtensionPick,
        commit: String,
        now: &str,
        full: bool,
        runs_on: Option<&str>,
    ) -> Result<LaneStep> {
        // The extension may have written in this transaction.
        let state = read_state_in(tx)?;
        match decided {
            ExtensionPick::Assign(assignment) => {
                if let Some(runs_on) = runs_on {
                    if let Some(task) = extension_task(&assignment, lane)
                        && self.0.claimed.borrow().get(lane) != Some(&task)
                        && !self.holds_claim(&task, lane)
                    {
                        let candidates = if self.claim_waits(&task, lane, full) {
                            Vec::new()
                        } else {
                            vec![task]
                        };
                        return Err(ClaimFirst(candidates).into());
                    }
                    updated.runs_on = Some(runs_on.to_string());
                }
                assign_job(tx, &state, lane, updated, assignment, commit, now)
            }
            ExtensionPick::StopLane(text) => {
                updated.state = LaneState::Idle;
                updated.stop_requested = Some(StopCause::Extension { text });
                self.stop_at_boundary(tx, &state, &updated, now)?;
                Ok(LaneStep::Nothing)
            }
            ExtensionPick::Fail(text) => Err(anyhow::anyhow!("a pick extension failed: {text}")),
            // The lane record is left as it is: a write would start another pass at once.
            ExtensionPick::Wait(text) => {
                log::debug!("lanes: {lane} waits: {text}");
                Ok(LaneStep::Nothing)
            }
            ExtensionPick::Pass => Ok(LaneStep::Nothing),
        }
    }

    /// Stops an idle lane that reached its bound, with the owner of its task.
    fn stop_for_bound(
        &self,
        tx: &mut StateTx,
        state: &LanesState,
        mut lane: LaneRecord,
        now: &str,
    ) -> Result<()> {
        lane.state = LaneState::Idle;
        lane.reason = Some(WaitReason::Other(BOUND_REASON.to_string()));
        lane.stop_requested = Some(StopCause::Bound);
        self.stop_at_boundary(tx, state, &lane, now)
    }

    /// Stops an idle lane with a stop asked for, with the owner of its task.
    fn stop_at_boundary(
        &self,
        tx: &mut StateTx,
        state: &LanesState,
        lane: &LaneRecord,
        now: &str,
    ) -> Result<()> {
        let held = held_task(state, &lane.id());
        let (lane, owner) = stop_at_job_boundary(lane, held.map(|(_, owner)| owner), now);
        put_lane(tx, &lane)?;
        if let (Some((task, _)), Some(owner)) = (held, owner) {
            put_owner(tx, task, &owner)?;
        }
        Ok(())
    }

    /// Removes the record of a lane above its count once it stopped, so a later raise makes it
    /// again; its task keeps its stopped owner, which any lane may take. Nothing on disk changes.
    fn forget_stopped_above_count(&self, tx: &mut StateTx) -> Result<()> {
        let state = read_state_in(tx)?;
        for (id, lane) in &state.lanes {
            if lane.state == LaneState::Stopped && !self.lane_exists(id) {
                delete_lane(tx, id)?;
            }
        }
        Ok(())
    }

    pub(crate) fn lane_exists(&self, lane: &LaneId) -> bool {
        self.0
            .counts
            .borrow()
            .get(&lane.kind)
            .is_some_and(|count| lane.index <= *count)
    }

    /// The options of a pick: the effective counts, the bound, and the use of every workflow's
    /// instances, a lane job with a reserved run id that has not started counting as one.
    pub(crate) fn pick_options(
        &self,
        state: &LanesState,
        graph: &PickGraph,
        table: &LaneTable,
    ) -> PickOptions {
        let mut options = pick_options_with(
            Some(&*self.parts().engine),
            state,
            graph,
            table,
            self.0.counts.borrow().clone(),
            self.0.config.bound.clone(),
            self.0.stamp.borrow().clone(),
        );
        options.claimed_elsewhere = self.0.claimed_elsewhere.borrow().clone();
        options.pipelining = self.0.pipelining.get();
        options
    }

    /// The unattended choice of a job on `lane`: the start's, else the lane kind's, else the
    /// project's (unattended).
    pub(crate) fn job_unattended(&self, lane: &LaneId) -> UnattendedChoice {
        if let Some(choice) = self.0.config.unattended {
            return choice;
        }
        let kind = self
            .0
            .table
            .borrow()
            .kinds
            .iter()
            .find(|kind| kind.name == lane.kind)
            .and_then(|kind| kind.unattended);
        match kind {
            Some(value) => UnattendedChoice {
                value,
                source: UnattendedSource::Lane,
            },
            None => self.0.config.project_default,
        }
    }

    /// How claims go to a remote, when the project's authority writes its shared state there;
    /// `None` keeps every claim in the lanes transaction.
    fn remote_claims(&self) -> Option<RemoteClaims> {
        let authority = self.parts().host.authority()?;
        match authority.system.shared() {
            SharedWrites::InTransaction => None,
            SharedWrites::Remote(state) => Some(RemoteClaims {
                state,
                engine: authority.system.engine_id().clone(),
                retry: authority.retry,
            }),
        }
    }

    /// Looks on the remote for the task `lane` holds there and adds that claim to the held set.
    /// For a lane of the store (`of_store`), a claim the store lacks (its store write was lost to
    /// a crash) is adopted into the store, then the lane is evaluated. A lane only an owner
    /// record still names (its count was lowered) adopts nothing: the next pass releases its
    /// claim unless a lane holds the task.
    fn recover_claim(&self, lane: LaneId, remote: RemoteClaims, of_store: bool, cx: &mut App) {
        self.0.claims.borrow_mut().insert(lane.clone());
        let runner = crate::engine_scope::EngineScope::current(cx).runner;
        let run = bongos_hosted_model::note::HostedRun::from_env();
        let weak = self.downgrade();
        cx.spawn(async move |cx| {
            let found = crate::remote_claims::recover_record(
                remote.state.as_ref(),
                &remote.engine,
                &lane,
                runner.as_deref(),
                run.as_ref(),
            )
            .await;
            // A lane whose ref names a leaf it works ahead holds no task record: its work-ahead
            // record is recovered instead, so a pass releases it once no job of the lane works
            // the leaf.
            let ahead = match &found {
                Ok(None) => crate::remote_claims::recover_work_ahead(
                    remote.state.as_ref(),
                    &remote.engine,
                    &lane,
                    runner.as_deref(),
                    run.as_ref(),
                )
                .await
                .unwrap_or_else(|error| {
                    log::warn!(
                        "lanes: looking for the work-ahead record of {lane}, kept on the remote: {error}"
                    );
                    None
                }),
                _ => None,
            };
            let Some(inner) = weak.upgrade() else {
                return;
            };
            if let Some(child) = ahead {
                inner.held_ahead.borrow_mut().insert((child, lane.clone()));
            }
            cx.update(|cx| Dispatcher(inner).claim_recovered(&lane, of_store, found, cx));
        })
        .detach();
    }

    fn claim_recovered(
        &self,
        lane: &LaneId,
        of_store: bool,
        found: Result<
            Option<(TaskId, crate::remote_claims::TaskClaim)>,
            bongos_project_repo::StateError,
        >,
        cx: &mut App,
    ) {
        self.0.claims.borrow_mut().remove(lane);
        if self.has_ended() {
            return;
        }
        let task = match found {
            Ok(found) => found,
            Err(error) => {
                if of_store {
                    self.rest_lane(
                        lane,
                        LaneState::Waiting,
                        WaitReason::Environment(error.to_string()),
                    );
                } else {
                    log::warn!(
                        "lanes: looking for the remote claim of {lane}, tried again at the next pass: {error}"
                    );
                    self.0.recovered.borrow_mut().remove(lane);
                }
                return;
            }
        };
        if let Some((task, record)) = task {
            // The leaves the record says its owners finished count as done again, while its
            // marker holds against the definition now, so the lane does not do them again and
            // its release writes them back.
            if let Some(graph) = self.parts().host.graph(cx) {
                let now = crate::remote_claims::leaves_now(&graph, &task);
                self.take_finished(&task, record.finished_against(now.as_ref()));
            }
            if of_store {
                // Without the graph the lane cannot tell an ended task: it looks again at the
                // next pass.
                let Some(graph) = self.graph(cx) else {
                    return;
                };
                // A claim its task outlived is never adopted; the next pass releases it.
                let now = self.parts().host.now();
                let extensions = PickExtensions::extensions(cx);
                let project = &self.0.config.project;
                let adopted = self.parts().writer.transact(|tx| {
                    let state = read_state_in(tx)?;
                    // A claim a pick extension's job holds (its lane's job is that extension job
                    // on the task, or the extension keeps the claim for an end it owes) is no
                    // lane work: an owner adopted for it would make the lane work on the task.
                    let extension_job = state
                        .lanes
                        .get(lane)
                        .and_then(|record| record.job.as_ref())
                        .is_some_and(|job| {
                            job.extension.is_some() && job.subject == RunSubject::Task(task.clone())
                        });
                    let kept = !extensions.is_empty()
                        && extension_kept_claims(&extensions, &tx.as_read(), project)?
                            .contains(&task);
                    if extension_job || kept {
                        return Ok(());
                    }
                    if let Some(owner) =
                        crate::remote_claims::adopted_owner(&state, &graph, lane, &task, &now)
                    {
                        put_owner(tx, &task, &owner)?;
                    }
                    Ok(())
                });
                if let Err(error) = adopted {
                    // Kept out of the held set, so no pass releases a claim still to adopt.
                    log::error!("lanes: adopting the remote claim of {lane} on {task}: {error:#}");
                    return;
                }
            }
            self.0.held.borrow_mut().insert((task, lane.clone()));
        }
        if of_store {
            self.0.recovered.borrow_mut().insert(lane.clone());
            self.reevaluate(lane, cx);
        } else {
            self.schedule(false, cx);
        }
    }

    /// Looks once for the remote claim of each lane that owner records name but the store no
    /// longer has (its count was lowered, maybe while this engine was off), so a claim such a
    /// lane kept is released.
    fn recover_unlisted_lanes(&self, state: &LanesState, remote: &RemoteClaims, cx: &mut App) {
        let unlisted: BTreeSet<LaneId> = state
            .owners
            .values()
            .filter_map(|owner| owner.lane.clone())
            .filter(|lane| !state.lanes.contains_key(lane))
            .collect();
        for lane in unlisted {
            if self.0.recovered.borrow_mut().insert(lane.clone()) {
                self.recover_claim(lane, remote.clone(), false, cx);
            }
        }
    }

    /// Whether this engine holds `lane`'s claim on `task` and no release of it is in flight.
    fn holds_claim(&self, task: &TaskId, lane: &LaneId) -> bool {
        self.0.held.borrow().contains(&(task.clone(), lane.clone()))
            && !self
                .0
                .releasing
                .borrow()
                .iter()
                .any(|(releasing, _)| releasing == task)
    }

    /// The claims the lanes of `state` hold, by the picker's rules (see
    /// [`crate::remote_claims::held_claims`]), and every claim of this engine on a task a pick
    /// extension keeps ([`PickExtension::kept_claims`]). A store that cannot be read for the kept
    /// claims keeps every claim of this engine.
    fn lanes_hold(&self, state: &LanesState, cx: &App) -> BTreeSet<(TaskId, LaneId)> {
        let mut holds = {
            let table = self.0.table.borrow();
            let counts = self.0.counts.borrow();
            crate::remote_claims::held_claims(state, |lane| {
                bongos_lanes_model::lane_in_table(&table, &counts, lane)
            })
        };
        let extensions = PickExtensions::extensions(cx);
        if extensions.is_empty() {
            return holds;
        }
        let project = &self.0.config.project;
        let kept = self
            .parts()
            .writer
            .read(|read| extension_kept_claims(&extensions, read, project));
        let held = self.0.held.borrow();
        match kept {
            Ok(kept) => holds.extend(held.iter().filter(|(task, _)| kept.contains(task)).cloned()),
            Err(error) => {
                log::warn!("lanes: reading the claims the pick extensions keep: {error:#}");
                holds.extend(held.iter().cloned());
            }
        }
        holds
    }

    /// The task of a claim `lane` holds that a pick extension keeps
    /// ([`PickExtension::kept_claims`]), such as a group whose job's end is still owed to the
    /// remote. A store that cannot be read for the kept claims counts any claim of the lane.
    fn kept_claim_of(&self, lane: &LaneId, cx: &App) -> Option<TaskId> {
        let held: Vec<TaskId> = self
            .0
            .held
            .borrow()
            .iter()
            .filter(|(_, by)| by == lane)
            .map(|(task, _)| task.clone())
            .collect();
        if held.is_empty() {
            return None;
        }
        let extensions = PickExtensions::extensions(cx);
        if extensions.is_empty() {
            return None;
        }
        let project = &self.0.config.project;
        match self
            .parts()
            .writer
            .read(|read| extension_kept_claims(&extensions, read, project))
        {
            Ok(kept) => held.into_iter().find(|task| kept.contains(task)),
            Err(error) => {
                log::warn!("lanes: reading the claims the pick extensions keep: {error:#}");
                held.into_iter().next()
            }
        }
    }

    /// Claims the first of `candidates` it can for `lane` on the remote; the lane is evaluated
    /// again once it won.
    fn claim_on_remote(
        &self,
        lane: LaneId,
        candidates: Vec<TaskId>,
        remote: RemoteClaims,
        cx: &mut App,
    ) {
        // A lane that holds no task in the store may drop the claim its lane ref still names; a
        // store that cannot be read drops nothing (the passes release it later).
        let read = self.parts().writer.read(read_state);
        let replaces_previous = read
            .as_ref()
            .is_ok_and(|state| !self.lanes_hold(state, cx).iter().any(|(_, by)| by == &lane));
        // A leftover previous task the lane has done keeps its done record when replaced.
        let previous_kept = match &read {
            Ok(state) if replaces_previous => {
                let done: Vec<&TaskId> = state
                    .owners
                    .iter()
                    .filter(|(_, owner)| {
                        owner.state == OwnerState::Done && owner.lane.as_ref() == Some(&lane)
                    })
                    .map(|(task, _)| task)
                    .collect();
                let graph = if done.is_empty() {
                    None
                } else {
                    self.graph(cx)
                };
                done.into_iter()
                    .filter_map(|task| {
                        let kept = self.kept_at_release(state, graph.as_ref(), task)?;
                        Some((task.clone(), kept))
                    })
                    .collect()
            }
            _ => BTreeMap::new(),
        };
        // The lane's own task first, when a person gave it to the lane: their take-over.
        let by_person = candidates
            .first()
            .filter(|task| {
                read.as_ref().is_ok_and(|state| {
                    state.owners.get(*task).is_some_and(|owner| {
                        owner.lane.as_ref() == Some(&lane) && matches!(owner.by, Author::Person(_))
                    })
                })
            })
            .cloned();
        self.0.claims.borrow_mut().insert(lane.clone());
        let waiter = self.parts().host.claim_waiter(cx);
        let runs_on = crate::engine_scope::runs_on_label(
            &self.0.table.borrow(),
            &lane.kind,
            &remote.engine.to_string(),
        );
        // The leaves of each candidate now, which a released record's finished leaves are read
        // against.
        let leaves = self
            .parts()
            .host
            .graph(cx)
            .map(|graph| {
                candidates
                    .iter()
                    .filter_map(|task| {
                        let now = crate::remote_claims::leaves_now(&graph, task)?;
                        Some((task.clone(), now))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let request = ClaimRequest {
            engine: remote.engine.clone(),
            lane,
            candidates,
            leaves,
            previous_kept,
            by_person,
            runs_on: Some(runs_on),
            replaces_previous,
            at: unix_now(self.parts().host.as_ref()),
            runner: crate::engine_scope::EngineScope::current(cx).runner,
            run: bongos_hosted_model::note::HostedRun::from_env(),
        };
        let weak = self.downgrade();
        cx.spawn(async move |cx| {
            let (outcome, passed) = crate::remote_claims::claim_passing(
                remote.state.clone(),
                &request,
                remote.retry,
                waiter.as_ref(),
            )
            .await;
            let Some(inner) = weak.upgrade() else {
                return;
            };
            cx.update(|cx| Dispatcher(inner).claim_done(&request, outcome, &passed, cx));
        })
        .detach();
    }

    /// What a remote claim came to: a won claim is written to the store at the lane's next
    /// evaluation; otherwise the lane rests, idle or waiting, with the reason, and nothing starts.
    /// A lane removed while its claim is in flight is never evaluated again, so both refs stay
    /// and others see the task as claimed by that lane until a person breaks it.
    fn claim_done(
        &self,
        request: &ClaimRequest,
        outcome: ClaimOutcome,
        passed: &[Skipped],
        cx: &mut App,
    ) {
        let lane = &request.lane;
        self.0.claims.borrow_mut().remove(lane);
        if self.has_ended() {
            return;
        }
        // The picker leaves the candidates passed over to their holders, so the lane's next
        // pick is the task it claimed, or the next one when it claimed nothing.
        self.learn_passed_over(request, passed);
        if let ClaimOutcome::Claimed {
            task, taken_over, ..
        } = &outcome
        {
            if let Some(kept) = taken_over {
                self.take_over(lane, task, kept);
            }
            self.0.declined.borrow_mut().remove(lane);
            // Held from now on; no pass releases it while `claimed` names it, and once the
            // lane's evaluation settled it, a pass releases it only if the lane did not take it.
            self.0
                .held
                .borrow_mut()
                .insert((task.clone(), lane.clone()));
            self.0
                .claimed
                .borrow_mut()
                .insert(lane.clone(), task.clone());
            self.reevaluate(lane, cx);
            return;
        }
        if let Some(task) = request.candidates.first() {
            self.0
                .declined
                .borrow_mut()
                .insert(lane.clone(), task.clone());
        }
        if let Some((state, reason)) = outcome.lane_rest() {
            self.rest_lane(lane, state, reason);
        }
        // Every one of a full batch of candidates is held: the next ones may not be.
        if matches!(outcome, ClaimOutcome::Idle { .. })
            && request.candidates.len() == CLAIM_CANDIDATES
            && passed.len() == request.candidates.len()
        {
            self.reevaluate(lane, cx);
        }
    }

    /// Writes to the store the work `lane` took over on `task` from a released claim (its state
    /// and prepared commit), so the lane's evaluation goes on from it instead of doing it again.
    /// A task the store already has an owner for keeps it: this engine knows the task better.
    fn take_over(&self, lane: &LaneId, task: &TaskId, kept: &crate::remote_claims::KeptState) {
        // The leaves the earlier owner finished count as done here, so no lane does them again.
        self.take_finished(task, (kept.finished.clone(), kept.finished_todos.clone()));
        let now = self.parts().host.now();
        let written = self.parts().writer.transact(|tx| {
            let state = read_state_in(tx)?;
            if state.owners.contains_key(task) {
                return Ok(());
            }
            put_owner(tx, task, &kept.owner_record(lane, &now))
        });
        if let Err(error) = written {
            log::error!(
                "lanes: taking over the {} work of {task} on {lane}: {error:#}",
                kept.state
            );
        }
    }

    /// Keeps, for the picker, the candidates `request`'s claim passed over: every one for the
    /// claiming lane, and for every lane those another engine's lane holds or that cannot be
    /// claimed. A task a lane of this engine holds is kept from the other lanes by the store
    /// already, and that lane must keep picking it.
    fn learn_passed_over(&self, request: &ClaimRequest, skipped: &[Skipped]) {
        if skipped.is_empty() {
            return;
        }
        let mut elsewhere = self.0.claimed_elsewhere.borrow_mut();
        let mut passed_over = self.0.passed_over.borrow_mut();
        let lane_passed = passed_over.entry(request.lane.clone()).or_default();
        for skipped in skipped {
            let reason = skipped.wait_reason();
            if skipped.holder() != Some(&request.engine) {
                elsewhere.insert(skipped.task.clone(), reason.clone());
            }
            lane_passed.insert(skipped.task.clone(), reason);
        }
    }

    /// Forgets the task `lane` won on the remote once its evaluation is over. A won task the
    /// lane did not take (the pick changed between the win and the evaluation, or the lane
    /// stopped meanwhile) is released, so no claim outlives its use.
    fn drop_unused_claim(&self, lane: &LaneId, cx: &mut App) {
        // A won work-ahead record is settled the same way: kept from the passes' releases until
        // now, and released at once when the lane did not take its leaf.
        if self.0.claimed_ahead.borrow_mut().remove(lane).is_some()
            && let Some(remote) = self.remote_claims()
        {
            self.release_unheld_ahead(&remote, cx);
        }
        let Some(won) = self.0.claimed.borrow().get(lane).cloned() else {
            return;
        };
        let read = self.parts().writer.read(read_state);
        self.settle_won_claim(lane, &won, read, cx);
    }

    /// Settles the claim `lane` won on `won` from `read`, the store as it is after the lane's
    /// evaluation: the claim is no longer kept from the passes' releases, and one the lanes do
    /// not hold (the lane did not take it) is released now. A store that cannot be read keeps
    /// the claim unsettled, so the lane's next evaluation settles it.
    pub(crate) fn settle_won_claim(
        &self,
        lane: &LaneId,
        won: &TaskId,
        read: Result<LanesState>,
        cx: &mut App,
    ) {
        let state = match read {
            Ok(state) => state,
            Err(error) => {
                log::warn!(
                    "lanes: reading whether {lane} took its claim on {won}, kept for its next evaluation: {error:#}"
                );
                return;
            }
        };
        if self.0.claimed.borrow().get(lane) == Some(won) {
            self.0.claimed.borrow_mut().remove(lane);
        }
        // A won claim is held (its win added it already; settling never loses it).
        self.0.held.borrow_mut().insert((won.clone(), lane.clone()));
        self.release_unheld(&state, cx);
    }

    /// Releases each remote claim of the held set that the lanes of `state` do not hold (see
    /// [`crate::remote_claims::held_claims`]): a task that ended, a won claim the lane did not
    /// take, a prepared task, a stopped task of a lane that no longer exists. Called as each
    /// pass starts, so a claim whose release failed (or was never noticed) is tried again at
    /// every pass. A claim is not released while its lane is claiming or recovering, or has won
    /// it and not yet written it to the store, while its release is in flight, or while a pick
    /// extension keeps it ([`PickExtension::kept_claims`]). Best effort:
    /// a release never changes a lane.
    pub(crate) fn release_unheld(&self, state: &LanesState, cx: &mut App) {
        let Some(remote) = self.remote_claims() else {
            return;
        };
        self.recover_unlisted_lanes(state, &remote, cx);
        self.release_unheld_ahead(&remote, cx);
        let holds = self.lanes_hold(state, cx);
        let due: Vec<(TaskId, LaneId)> = self
            .0
            .held
            .borrow()
            .iter()
            .filter(|claim| !holds.contains(claim))
            .filter(|(task, lane)| {
                !self.0.claims.borrow().contains(lane)
                    && self.0.claimed.borrow().get(lane) != Some(task)
            })
            .cloned()
            .collect();
        if due.is_empty() {
            return;
        }
        let graph = self.graph(cx);
        for (task, lane) in due {
            // Prepared, stopped or halted work stays on the remote for whoever takes it next,
            // and done work stays marked until it merges, each with the leaves finished.
            let kept = self.kept_at_release(state, graph.as_ref(), &task);
            self.release_on_remote(lane, task, kept, remote.clone(), cx);
        }
    }

    /// The tasks whose remote claim a lane of this engine still holds (released or not yet).
    pub(crate) fn claimed_tasks(&self) -> BTreeSet<TaskId> {
        self.0
            .held
            .borrow()
            .iter()
            .map(|(task, _)| task.clone())
            .collect()
    }

    /// What a release of `task` keeps on the remote, by its owner record in `state` and the
    /// leaves `graph` (this engine's, with the leaves it took over finished) shows finished.
    fn kept_at_release(
        &self,
        state: &LanesState,
        graph: Option<&PickGraph>,
        task: &TaskId,
    ) -> Option<crate::remote_claims::KeptState> {
        crate::remote_claims::KeptState::at_release(state.owners.get(task), graph, task)
    }

    /// Releases every remote claim this engine holds, as the dispatcher's run ended (a clean stop
    /// gives its claims up): stopped, halted and prepared work stays on the remote, owned by no
    /// lane, for whoever takes it next, and done work stays marked until it merges; any other
    /// task's ref is deleted. Best effort, like
    /// [`Self::release_unheld`]: a release that fails is logged and the claim stays.
    pub(crate) fn release_every_claim(&self, cx: &mut App) {
        let Some(remote) = self.remote_claims() else {
            return;
        };
        let state = match self.parts().writer.transact(|tx| read_state_in(tx)) {
            Ok(state) => state,
            Err(error) => {
                log::error!("lanes: reading the lanes to release their remote claims: {error:#}");
                return;
            }
        };
        let held: Vec<(TaskId, LaneId)> = self.0.held.borrow().iter().cloned().collect();
        let graph = if held.is_empty() {
            None
        } else {
            self.graph(cx)
        };
        for (task, lane) in held {
            let kept = self.kept_at_release(&state, graph.as_ref(), &task);
            self.release_on_remote(lane, task, kept, remote.clone(), cx);
        }
        let ahead: Vec<(TaskId, LaneId)> = self.0.held_ahead.borrow().iter().cloned().collect();
        for (child, lane) in ahead {
            self.release_ahead_on_remote(lane, child, remote.clone(), cx);
        }
    }

    /// Releases `lane`'s claim on `task` on the remote, keeping `kept` on the task's record,
    /// unless a release of that claim is in flight. Every release path ends here, so each writes
    /// the note [`crate::remote_claims::ClaimNotes`] holds for this engine and task (a hosted
    /// run's give-back), and clears the record's note when none is set.
    fn release_on_remote(
        &self,
        lane: LaneId,
        task: TaskId,
        kept: Option<crate::remote_claims::KeptState>,
        remote: RemoteClaims,
        cx: &mut App,
    ) {
        let key = (task.clone(), lane.clone());
        if !self.0.releasing.borrow_mut().insert(key.clone()) {
            return;
        }
        let waiter = self.parts().host.claim_waiter(cx);
        let weak = self.downgrade();
        cx.spawn(async move |cx| {
            let released = crate::remote_claims::release(
                remote.state.as_ref(),
                &remote.engine,
                &lane,
                &task,
                kept.as_ref(),
                remote.retry,
                waiter.as_ref(),
            )
            .await;
            let Some(inner) = weak.upgrade() else {
                return;
            };
            cx.update(|cx| {
                inner.releasing.borrow_mut().remove(&key);
                match released {
                    // Released, or nothing on the remote names this lane and task any more.
                    Ok(_) => {
                        inner.held.borrow_mut().remove(&key);
                        // The remote has the finished leaves now; this engine counts them again
                        // only once a lane of it takes the task over again.
                        if !inner.held.borrow().iter().any(|(held, _)| held == &task) {
                            inner.taken_finished.borrow_mut().remove(&task);
                        }
                        // A lane may have waited for this release to claim the task again.
                        Dispatcher(inner).reevaluate(&lane, cx);
                    }
                    Err(error) => {
                        log::warn!(
                            "lanes: releasing the remote claim of {lane} on {task}, kept for the next pass: {error}"
                        );
                    }
                }
            });
        })
        .detach();
    }

    /// Whether this engine holds `lane`'s work-ahead record of `child` on the remote and no
    /// release of it is in flight.
    fn holds_work_ahead(&self, child: &TaskId, lane: &LaneId) -> bool {
        let key = (child.clone(), lane.clone());
        self.0.held_ahead.borrow().contains(&key) && !self.0.releasing_ahead.borrow().contains(&key)
    }

    /// `records` (this engine's own, [`live_work_ahead`]) with the records another engine holds
    /// on the remote: a record of another engine wins over a local one no lane here holds.
    fn with_ahead_elsewhere(
        &self,
        mut records: BTreeMap<TaskId, WorkAheadRecord>,
    ) -> BTreeMap<TaskId, WorkAheadRecord> {
        for (child, record) in self.0.ahead_elsewhere.borrow().iter() {
            if records.get(child).is_none_or(|local| local.lane.is_none()) {
                records.insert(child.clone(), record.clone());
            }
        }
        records
    }

    /// Reads again which work-ahead records another engine holds on the remote, for the picks
    /// after the read answers. They are read with pipelining off too: the switch only restricts
    /// what lanes here work ahead, and a leaf another engine works ahead is still not started
    /// here. A read that fails keeps what was known.
    fn refresh_ahead_elsewhere(&self, cx: &mut App) {
        let Some(remote) = self.remote_claims() else {
            return;
        };
        let weak = self.downgrade();
        cx.spawn(async move |cx| {
            let read =
                crate::remote_claims::work_ahead_elsewhere(remote.state.as_ref(), &remote.engine)
                    .await;
            let Some(inner) = weak.upgrade() else {
                return;
            };
            cx.update(|cx| match read {
                Ok(elsewhere) => {
                    let changed = *inner.ahead_elsewhere.borrow() != elsewhere;
                    *inner.ahead_elsewhere.borrow_mut() = elsewhere;
                    if changed {
                        Dispatcher(inner).schedule(false, cx);
                    }
                }
                Err(error) => {
                    log::warn!("lanes: reading the work-ahead records of other engines: {error}");
                }
            });
        })
        .detach();
    }

    /// Claims the work-ahead record of the leaf `child` for `lane` on the remote, with the
    /// lane's own ref, in one swap; the lane is evaluated again once it won. A lost or failed
    /// claim takes nothing, and the lane picks again at the next pass.
    fn claim_ahead_on_remote(
        &self,
        lane: LaneId,
        child: TaskId,
        parent: TaskId,
        edge: String,
        remote: RemoteClaims,
        cx: &mut App,
    ) {
        self.0.claims.borrow_mut().insert(lane.clone());
        let waiter = self.parts().host.claim_waiter(cx);
        let runs_on = crate::engine_scope::runs_on_label(
            &self.0.table.borrow(),
            &lane.kind,
            &remote.engine.to_string(),
        );
        let request = crate::remote_claims::WorkAheadRequest {
            engine: remote.engine.clone(),
            lane,
            child,
            parent,
            edge,
            runs_on: Some(runs_on),
            runner: crate::engine_scope::EngineScope::current(cx).runner,
            run: bongos_hosted_model::note::HostedRun::from_env(),
        };
        let at = unix_now(self.parts().host.as_ref());
        let weak = self.downgrade();
        cx.spawn(async move |cx| {
            let outcome = crate::remote_claims::claim_work_ahead(
                remote.state.as_ref(),
                &request,
                remote.retry,
                waiter.as_ref(),
                at,
            )
            .await;
            let Some(inner) = weak.upgrade() else {
                return;
            };
            cx.update(|cx| Dispatcher(inner).claim_ahead_done(&request, outcome, cx));
        })
        .detach();
    }

    /// What a work-ahead claim came to: a won record is held and the lane evaluated again, which
    /// starts the job; otherwise the lane rests with the reason, and a record another engine holds
    /// is left to it by the picker from now on.
    fn claim_ahead_done(
        &self,
        request: &crate::remote_claims::WorkAheadRequest,
        outcome: ClaimOutcome,
        cx: &mut App,
    ) {
        let lane = &request.lane;
        self.0.claims.borrow_mut().remove(lane);
        if self.has_ended() {
            return;
        }
        if let ClaimOutcome::Claimed { task, .. } = &outcome {
            self.0.declined.borrow_mut().remove(lane);
            self.0
                .held_ahead
                .borrow_mut()
                .insert((task.clone(), lane.clone()));
            self.0
                .claimed_ahead
                .borrow_mut()
                .insert(lane.clone(), task.clone());
            self.reevaluate(lane, cx);
            return;
        }
        self.0
            .declined
            .borrow_mut()
            .insert(lane.clone(), request.child.clone());
        if let ClaimOutcome::Idle { skipped, .. } = &outcome {
            for skipped in skipped {
                if let crate::remote_claims::Skip::Owned {
                    engine: Some(holder),
                    ..
                } = &skipped.skip
                    && holder != &request.engine
                {
                    let record = WorkAheadRecord {
                        child: request.child.clone(),
                        parent: request.parent.clone(),
                        edge: request.edge.clone(),
                        state: WorkAheadState::Active,
                        lane: None,
                        run_id: None,
                        pending_merge: None,
                        merged_tip: None,
                        changed: Vec::new(),
                        engine: Some(holder.to_string()),
                        accepted: None,
                    };
                    self.0
                        .ahead_elsewhere
                        .borrow_mut()
                        .insert(request.child.clone(), record);
                }
            }
        }
        if let Some((state, reason)) = outcome.lane_rest() {
            self.rest_lane(lane, state, reason);
        }
    }

    /// Releases each remote work-ahead record of this engine that no local work-ahead record
    /// shows its lane working (the job ended, its start was refused, or the lane never took the
    /// leaf), unless its lane is claiming, has just won it, or its release is in flight. A store
    /// that cannot be read releases nothing.
    fn release_unheld_ahead(&self, remote: &RemoteClaims, cx: &mut App) {
        if self.0.held_ahead.borrow().is_empty() {
            return;
        }
        let records = match self.parts().writer.read(read_work_ahead) {
            Ok(records) => records,
            Err(error) => {
                log::warn!("lanes: reading the work-ahead records to release: {error:#}");
                return;
            }
        };
        let due: Vec<(TaskId, LaneId)> = self
            .0
            .held_ahead
            .borrow()
            .iter()
            .filter(|(child, lane)| {
                let working = records
                    .get(child)
                    .is_some_and(|record| record.lane.as_ref() == Some(lane));
                !working
                    && !self.0.claims.borrow().contains(lane)
                    && self.0.claimed_ahead.borrow().get(lane) != Some(child)
            })
            .cloned()
            .collect();
        for (child, lane) in due {
            self.release_ahead_on_remote(lane, child, remote.clone(), cx);
        }
    }

    /// Releases `lane`'s work-ahead record of `child` on the remote (the record kept with no
    /// lane or run, the lane's ref deleted, in one swap), unless that release is in flight.
    fn release_ahead_on_remote(
        &self,
        lane: LaneId,
        child: TaskId,
        remote: RemoteClaims,
        cx: &mut App,
    ) {
        let key = (child.clone(), lane.clone());
        if !self.0.releasing_ahead.borrow_mut().insert(key.clone()) {
            return;
        }
        let waiter = self.parts().host.claim_waiter(cx);
        let weak = self.downgrade();
        cx.spawn(async move |cx| {
            let released = crate::remote_claims::release_work_ahead(
                remote.state.as_ref(),
                &remote.engine,
                &lane,
                &child,
                remote.retry,
                waiter.as_ref(),
            )
            .await;
            let Some(inner) = weak.upgrade() else {
                return;
            };
            cx.update(|cx| {
                inner.releasing_ahead.borrow_mut().remove(&key);
                match released {
                    Ok(_) => {
                        inner.held_ahead.borrow_mut().remove(&key);
                        Dispatcher(inner).reevaluate(&lane, cx);
                    }
                    Err(error) => {
                        log::warn!(
                            "lanes: releasing the work-ahead record of {lane} on {child}, kept for the next pass: {error}"
                        );
                    }
                }
            });
        })
        .detach();
    }

    /// Puts the free `lane` in `state` with `reason`; a lane that took a job or changed state
    /// meanwhile is left as it is.
    fn rest_lane(&self, lane: &LaneId, state: LaneState, reason: WaitReason) {
        let rested = self.parts().writer.transact(|tx| {
            let lanes = read_state_in(tx)?;
            let Some(record) = lanes.lanes.get(lane) else {
                return Ok(());
            };
            if record.job.is_some() || !matches!(record.state, LaneState::Idle | LaneState::Waiting)
            {
                return Ok(());
            }
            let mut updated = record.clone();
            updated.state = state;
            updated.reason = Some(reason.clone());
            write_lane_if_changed(tx, record, &updated)
        });
        if let Err(error) = rested {
            log::error!("lanes: recording why {lane} took nothing: {error:#}");
        }
    }
}

/// The reason of an idle lane when the picker names no candidate at all.
pub const NOTHING_READY: &str = "nothing ready";

/// Whether every reason a lane found for waiting is the bound, another lane's ownership or a
/// finished task, with at least one the bound: the lane has reached its bound.
fn only_bound(reasons: &[bongos_lanes_model::Waiting]) -> bool {
    reasons
        .iter()
        .any(|waiting| waiting.reason == WaitReason::Bound)
        && reasons.iter().all(|waiting| {
            matches!(
                waiting.reason,
                WaitReason::Bound | WaitReason::Owner { .. } | WaitReason::Finished
            )
        })
}

/// What an idle lane shows: the best-ranked candidate's reason, skipping candidates another lane
/// owns (they are that lane's work, not this one's wait), or [`NOTHING_READY`].
fn idle_reason(mut reasons: Vec<bongos_lanes_model::Waiting>) -> WaitReason {
    if reasons.is_empty() {
        return WaitReason::Other(NOTHING_READY.to_string());
    }
    let index = reasons
        .iter()
        .position(|waiting| !matches!(waiting.reason, WaitReason::Owner { .. }))
        .unwrap_or(0);
    reasons.swap_remove(index).reason
}

/// What an idle lane shows ([`idle_reason`]), except that a lane whose candidates are all held
/// on the remote (`passed`, what its claims passed over), several of them, names each holder as
/// its claim did.
fn lane_idle_reason(
    reasons: Vec<bongos_lanes_model::Waiting>,
    passed: &BTreeMap<TaskId, WaitReason>,
) -> WaitReason {
    let mut texts: Vec<String> = Vec::new();
    for waiting in &reasons {
        match &waiting.reason {
            WaitReason::Owner { .. } => {}
            WaitReason::Held { reason } if passed.values().any(|held| held == &waiting.reason) => {
                if !texts.contains(reason) {
                    texts.push(reason.clone());
                }
            }
            _ => return idle_reason(reasons),
        }
    }
    if texts.len() < 2 {
        return idle_reason(reasons);
    }
    crate::remote_claims::every_candidate_held(&texts)
}

/// The task `lane` holds, with its owner record: active, stopped, halted or ahead on it.
pub(crate) fn held_task<'a>(
    state: &'a LanesState,
    lane: &LaneId,
) -> Option<(&'a TaskId, &'a OwnerRecord)> {
    state.owners.iter().find(|(_, owner)| {
        owner.lane.as_ref() == Some(lane)
            && matches!(
                owner.state,
                OwnerState::Active | OwnerState::Stopped | OwnerState::Halted | OwnerState::Ahead
            )
    })
}

/// Applies changed counts in one transaction. Lanes up to a count that do not exist are made idle,
/// or waiting with the reason when `held` names them. Above a count: a lane with a job (running,
/// or waiting with a reserved job) stops after it; a free one stops now, its task stopped with it
/// so any lane may take it, and its record is removed; a halted one stays until a person acts. A
/// lane back within its count forgets a stop the count asked for.
fn change_counts(
    tx: &mut StateTx,
    counts: &BTreeMap<String, u32>,
    held: &BTreeMap<LaneId, String>,
    now: &str,
) -> Result<()> {
    let state = read_state_in(tx)?;
    let plan = reconcile_counts(counts, &state);
    for id in &plan.create {
        let mut lane = LaneRecord::new(id, LaneState::Idle);
        if let Some(reason) = held.get(id) {
            lane.state = LaneState::Waiting;
            lane.reason = Some(WaitReason::Environment(reason.clone()));
        }
        put_lane(tx, &lane)?;
    }
    for id in plan.remove_now.iter().chain(&plan.stop_after_job) {
        let Some(lane) = state.lanes.get(id) else {
            continue;
        };
        if lane.job.is_some() {
            let mut lane = lane.clone();
            lane.stop_requested = Some(StopCause::Count);
            put_lane(tx, &lane)?;
            continue;
        }
        if let Some((task, owner)) = held_task(&state, id) {
            let stopped = owner_after_stop(owner, StopCause::Count, now);
            if stopped != *owner {
                put_owner(tx, task, &stopped)?;
            }
        }
        delete_lane(tx, id)?;
    }
    for (id, lane) in &state.lanes {
        let within = counts.get(&id.kind).is_some_and(|count| id.index <= *count);
        if within && lane.stop_requested == Some(StopCause::Count) {
            let mut lane = lane.clone();
            lane.stop_requested = None;
            put_lane(tx, &lane)?;
        }
    }
    Ok(())
}

fn write_lane_if_changed(tx: &mut StateTx, before: &LaneRecord, after: &LaneRecord) -> Result<()> {
    if before != after {
        put_lane(tx, after)?;
    }
    Ok(())
}

/// Applies the owner changes of a pick, by `lane`.
fn apply_owner_changes(
    tx: &mut StateTx,
    state: &LanesState,
    changes: &[OwnerChange],
    lane: &LaneId,
    now: &str,
) -> Result<()> {
    for change in changes {
        let owner = match state.owners.get(&change.task) {
            Some(existing) => {
                let mut owner = existing.clone();
                if owner.state != change.to {
                    owner.since = now.to_string();
                    owner.reason = None;
                }
                owner.state = change.to;
                owner.lane = change.lane.clone();
                owner.by = Author::Lane(lane.clone());
                owner
            }
            None => OwnerRecord {
                lane: change.lane.clone(),
                state: change.to,
                since: now.to_string(),
                by: Author::Lane(lane.clone()),
                reason: None,
                prepared_commit: None,
                refreshed: false,
            },
        };
        if state.owners.get(&change.task) != Some(&owner) {
            put_owner(tx, &change.task, &owner)?;
        }
    }
    Ok(())
}

/// Makes `assignment` the job of the free lane `updated` and reserves its run id, the
/// assignment's own when an extension gave one.
fn assign_job(
    tx: &mut StateTx,
    state: &LanesState,
    lane: &LaneId,
    mut updated: LaneRecord,
    assignment: Assignment,
    commit: String,
    now: &str,
) -> Result<LaneStep> {
    apply_owner_changes(tx, state, &assignment.owner_change, lane, now)?;
    let refresh = assignment.refresh.clone().and_then(|refresh| {
        let task = assignment
            .owner_change
            .iter()
            .find(|change| change.from == Some(OwnerState::Prepared))?
            .task
            .clone();
        let prepared_commit = state
            .owners
            .get(&task)
            .and_then(|owner| owner.prepared_commit.clone());
        Some(RefreshFirst {
            task,
            prepared_commit,
            refresh,
        })
    });
    let extension = match &assignment.work {
        AssignedWork::Extension { kind, .. } => Some(kind.clone()),
        AssignedWork::Leaf { .. } => None,
    };
    let job = JobRecord {
        run_id: assignment
            .run_id
            .clone()
            .unwrap_or_else(bongos_work_model::new_id),
        subject: job_subject(&assignment.work),
        workflow: assignment.workflow.clone(),
        started: now.to_string(),
        definition_commit: Some(commit),
        extension,
    };
    updated.state = LaneState::Running;
    updated.reason = None;
    updated.job = Some(job.clone());
    put_lane(tx, &updated)?;
    // A leaf worked ahead of its parent: its record is written with the lane's job and run id, in
    // this transaction. No owner record changes: the lane works the leaf without taking its
    // top-level task.
    if let (Some((parent, edge)), AssignedWork::Leaf { task, .. }) =
        (&assignment.work_ahead, &assignment.work)
    {
        let existing = read_work_ahead_in(tx)?.remove(task);
        let record = WorkAheadRecord {
            child: task.clone(),
            parent: parent.clone(),
            edge: edge.clone(),
            state: existing
                .as_ref()
                .map_or(WorkAheadState::Active, |record| record.state.clone()),
            lane: Some(lane.clone()),
            run_id: Some(job.run_id.clone()),
            merged_tip: existing
                .as_ref()
                .and_then(|record| record.merged_tip.clone()),
            // The run takes the changed files as its `work_ahead.changed` input: they mean the
            // files merged since the review last ran.
            changed: existing
                .as_ref()
                .filter(|_| !hands_over_changed(&assignment.inputs))
                .map(|record| record.changed.clone())
                .unwrap_or_default(),
            accepted: existing.as_ref().and_then(|record| record.accepted),
            pending_merge: existing.and_then(|record| record.pending_merge),
            engine: None,
        };
        put_work_ahead(tx, &record)?;
    } else if let AssignedWork::Leaf { task, .. } = &assignment.work
        && hands_over_changed(&assignment.inputs)
    {
        // A review run of a leaf that is no longer worked ahead takes the files all the same.
        if let Some(mut record) = read_work_ahead_in(tx)?.remove(task) {
            record.changed.clear();
            put_work_ahead(tx, &record)?;
        }
    }
    Ok(LaneStep::Start(PendingJob {
        lane: lane.clone(),
        job,
        work: assignment.work,
        inputs: assignment.inputs,
        refresh,
        unattended: assignment.unattended,
    }))
}

/// Whether `inputs` give the run the files forward merges changed.
fn hands_over_changed(inputs: &[(String, String)]) -> bool {
    inputs
        .iter()
        .any(|(name, _)| name == bongos_lanes_model::WORK_AHEAD_CHANGED_INPUT)
}

fn job_subject(work: &AssignedWork) -> RunSubject {
    match work {
        AssignedWork::Leaf { task, .. } => RunSubject::Task(task.clone()),
        AssignedWork::Extension {
            task: Some(task), ..
        } => RunSubject::Task(task.clone()),
        AssignedWork::Extension {
            kind, task: None, ..
        } => RunSubject::Other(kind.clone()),
    }
}

/// The user setting `lanes.pipelining`; off where the settings are not registered.
pub(crate) fn pipelining_setting(cx: &App) -> bool {
    use ::settings::Settings as _;
    crate::LanesSettings::try_get(cx).is_some_and(|settings| settings.pipelining)
}

/// The work-ahead records the picker reads ([`PickOptions::work_ahead_held`]): every record but a
/// free one (no lane or engine holds it) whose leaf `graph` shows finished, or a free active one
/// whose parent is done, which no longer marks anything as worked ahead. A held record always
/// stays, and so does one of an unfinished leaf whose parent changed or that is parked, until a
/// person resolves it. So does an active one whose parent was cancelled: the watcher turns it
/// into a parent change at its next evaluation, and until then the leaf is not picked as if its
/// parent were done.
pub(crate) fn live_work_ahead(
    mut records: BTreeMap<TaskId, WorkAheadRecord>,
    graph: &PickGraph,
) -> BTreeMap<TaskId, WorkAheadRecord> {
    let state = |task: &TaskId| graph.task(task).map(|task| task.state);
    let finished = |task: &TaskId| state(task).is_some_and(TaskState::is_finished);
    records.retain(|_, record| {
        record.is_held()
            || !(finished(&record.child)
                || (record.state.is_active() && state(&record.parent) == Some(TaskState::Done)))
    });
    records
}

/// Whether a start refusal is the machine's (the lane waits) rather than the job's (the lane
/// halts). A project held back while it is restored or its remote cannot be reached lifts by
/// itself, so the lane waits through it.
pub(crate) fn environment_refusal(kind: RefusalKind) -> bool {
    matches!(
        kind,
        RefusalKind::AgentUnavailable
            | RefusalKind::InterpreterMissing
            | RefusalKind::McpServerMissing
            | RefusalKind::LowDiskSpace
            | RefusalKind::NoTaskWorktree
            | RefusalKind::Held
    )
}
