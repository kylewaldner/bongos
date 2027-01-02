//! The lifecycle of runs (feature 20): start with its refusals in order, pause, halt,
//! resume, retry step (fresh or not), restart, cancel, approve and revise, and the resume command
//! of a node's session.
//!
//! [`Lifecycle`] is plain Rust over the [`Runtime`]: it knows the run records (`run.toml`, the
//! attempt directories and their definition copies) and the run worktrees, and turns each command
//! into runtime calls. What the app knows (the work tree, the run another source reports, the
//! agent health) comes in a [`StartContext`], computed before the lifecycle is locked, so a source
//! that reads the lifecycle is never asked while it is busy. Every change of a run's status is
//! queued as a [`WorkflowEvent`] for the app to hand on.
//!
//! The work model stays free of runs: the lifecycle reads the tree and writes only under the
//! task's `runs/` directory, or for a run with no task under its project's.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_confine::safe_git::linked_git_dir_from_record;
use bongos_project_repo::CommitId;
use bongos_work::registry_engine::ActiveRun;
use bongos_work_model::derive::{self, Shape};
use bongos_work_model::store::{Task, WorkTree};
use bongos_work_model::{TodoState, new_id, now};
use bongos_workflow_model::definition::{AgentKind, Node, NodeKind};
use bongos_workflow_model::layers::DEFINITION_FILE;
use bongos_workflow_model::record::{
    Attempt, EndState, NodeTier, PassLimit, RUN_SCHEMA, RecordedInput, RepoTree, StartedBy,
    TodoRef, is_uuid_v7,
};
use bongos_workflow_model::start_at::resolve_start_at;
use bongos_workflow_model::{
    Attention, ClearedBy, Definition, EnvEdit, EnvWait, Failure, FailureReason, InputValue,
    LaneRef, Layer, LayerDirs, NodeKey, RunOrigin, RunState, RunSubject, RunToml, RunTreeRecord,
    StopOptions, UnattendedChoice, ValidationContext, WaitAction, WaitKey, check_fresh_retry,
    parse, project_subject_problems, retry_set, schema,
};
use serde_json::Value;

use crate::WorkflowsSettings;
use crate::builtin_merge::{
    ProjectMergeRefusal, ProjectMergeRequest, ProjectMerged, merge_project_run,
};
use crate::consent::{self, Grant, WallClock};
use crate::definitions::{self, DefinitionError};
use crate::env_waits::WaitDue;
use crate::mcp;
use crate::runtime::{
    ProjectSource, RunBinding, RunSetup, RunSpec, Runner, Runtime, RuntimeError, Settlement,
};
use crate::worktrees::{self, Git, RunWorktree, TaskCheckout, WorktreeError, branch_worktree_path};

/// A run's id: a UUID v7, the same for every attempt.
pub type RunId = String;

/// The directory of a task holding its runs (03 reserves it).
pub const RUNS_DIR: &str = "runs";
/// The record of a run in its directory.
pub const RUN_FILE: &str = "run.toml";
/// Who closes a gate from the app.
pub const BY_PERSON: &str = "person";
/// The refusal of a resume past a judge's halt by anyone but a person at a window.
pub const JUDGE_HALT_NEEDS_PERSON: &str = "a judge halt is resumed only by a person at a window";
/// The refusal of a judge pass for a run its judge did not halt.
pub const NOT_JUDGE_HALTED: &str = "The run is not halted by its judge.";
/// The refusal of an answer to a sandbox ask when the run has none pending.
pub const NOTHING_TO_ANSWER: &str =
    "This run is not waiting for an answer about running without a sandbox.";
/// The heading a revision comment goes under in the node's prompt.
pub const REVISION_HEADING: &str = "Revision requested:";

/// What a project run works on and where ([`Lifecycle::project_run`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRunFacts {
    /// The project task id of the run's subject.
    pub project: String,
    /// The tree the run works in; `None` for a run in its own work directory, or while its tree
    /// is not made yet.
    pub path: Option<PathBuf>,
    /// The repository the run's tree is a worktree of; `None` unless the tree is of a repository.
    pub repo: Option<PathBuf>,
    /// The branch the run's branch was made from; `None` unless the tree is of a repository.
    pub base: Option<String>,
}

/// What a start runs on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartSubject {
    /// A task, completing its todo at `todo_index`; `None` is the task's current todo (the first
    /// open one).
    Task {
        id: String,
        todo_index: Option<usize>,
    },
    /// A whole project: a run with no task and no todo.
    Project { id: String },
}

impl StartSubject {
    /// The task id, `None` for a project subject.
    pub fn task_id(&self) -> Option<&str> {
        match self {
            Self::Task { id, .. } => Some(id),
            Self::Project { .. } => None,
        }
    }
}

/// The tree a run works in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunTree {
    /// A new run worktree. For a task run every field is `None`: the worktree is made from the
    /// task's own repository and branch, as it always was. For a project run, a worktree of the
    /// repository `repo` on a new run branch from `base` (by default the branch its main
    /// checkout has out); the success end merges the run branch into `merge_into` when set.
    Fresh {
        repo: Option<PathBuf>,
        base: Option<String>,
        merge_into: Option<String>,
    },
    /// A lane's tree at `path`. `common_dir` is the repository's git common directory, read in
    /// the person's own checkout (git never runs by discovery in the lane's tree, which jobs
    /// wrote). `base` is the second tree's path, `start` the ref the run branch is created from
    /// and `merge_into` the branch the success merge targets.
    Lane {
        path: PathBuf,
        common_dir: Option<PathBuf>,
        base: Option<PathBuf>,
        start: Option<String>,
        merge_into: Option<String>,
    },
    /// A tree materialized at `path` that the run reads and never writes: `BONGOS_WORKTREE` is
    /// `path`, its programs may write only their scratch, and there is no run branch or merge.
    /// Only a project run may have one.
    Snapshot { path: PathBuf },
    /// An existing directory the run works in as it is, which its programs may write: no run
    /// branch is made, nothing is merged and the directory is left in place when the run ends.
    /// Only a project run may have one.
    Existing { path: PathBuf },
}

impl Default for RunTree {
    fn default() -> Self {
        Self::Fresh {
            repo: None,
            base: None,
            merge_into: None,
        }
    }
}

/// What `start` is asked to start. A request that sets none of the fields after `started_by` (as
/// [`StartRequest::new`] leaves them) starts a task run exactly as it always did.
#[derive(Debug, Clone, PartialEq)]
pub struct StartRequest {
    pub subject: StartSubject,
    /// The workflow to run; `None` is the one the todo names.
    pub workflow: Option<String>,
    /// Input values that win over the definition's sources.
    pub overrides: BTreeMap<String, InputValue>,
    pub started_by: StartedBy,
    /// The id the run is to have, reserved by the caller; `None` makes a new one.
    pub run_id: Option<RunId>,
    /// The run that starts this one.
    pub parent: Option<String>,
    /// The lane running it: its nodes get `BONGOS_LANE`, `BONGOS_LANE_KIND` and
    /// `BONGOS_LANE_DIR_<NAME>`.
    pub lane: Option<LaneRef>,
    /// The lane's named directories, by name: in its nodes' environment and writable by its
    /// programs. Only a lane run may name any.
    pub lane_dirs: BTreeMap<String, PathBuf>,
    pub tree: RunTree,
    /// For a task run in a lane's tree: the job's tree of each repository, the primary (the
    /// lane's tree of `tree`) first, each on its run branch. Empty for any other run, and for a
    /// lane run in one repository, which works in `tree` alone as it always did. A run in a fresh
    /// worktree makes the tree of each further repository itself ([`StartContext::repos`]).
    pub trees: Vec<RepoTree>,
    /// Edits to the environment of the run's nodes, applied in order.
    pub env: Vec<EnvEdit>,
    pub unattended: Option<UnattendedChoice>,
    /// The trigger that starts the run, recorded in its `run.toml`.
    pub origin: Option<RunOrigin>,
    /// The commit of the project repository whose definitions the first attempt reads, instead of
    /// the verified commit. The caller reads the layers at it ([`StartContext::definition_commit`]
    /// must be this commit).
    pub definition_commit: Option<CommitId>,
    /// When the workflow already runs its `instances` in the project: queue the run (Queued until
    /// a run of that workflow ends) instead of refusing. Only a hand start may queue; a lane's or
    /// a landing check's start at the limit is always refused.
    pub queue: bool,
    /// Start a test-mode run ([`RunToml::test_mode`]): nothing it does leaves the machine.
    pub test_mode: bool,
    /// Limits on routes of the workflow, for this run only. A limit can only lower the bound
    /// the definition declares (a higher one leaves the declared bound), and one naming a route
    /// the definition does not have refuses the start.
    pub pass_limits: Vec<PassLimit>,
    /// Tiers that replace the declared `tier` of nodes, for this run only, before model routing
    /// reads them. One naming a node the definition does not have refuses the start.
    pub node_tiers: Vec<NodeTier>,
    /// For a leaf a lane works ahead of its parent: the hook its agent steps run. Held by the
    /// engine while the process lives; it is not written to the run's record.
    pub work_ahead: Option<crate::runner_claude::WorkAheadHook>,
    /// Begin the run at this node of the workflow: its ancestors are recorded as succeeded with no
    /// result (handed back). Dropped, and the run begins at the start node, when the name is not a
    /// node of the workflow or a template at or after it reads an ancestor's result (the latter
    /// leaves a note on the run, [`RunState::start_notes`]).
    pub start_at: Option<String>,
    /// Files written into the run's tree under `.bongos-heal/` before its first node runs, by
    /// path relative to that directory (no `..`, not absolute, not empty), with their contents.
    /// The directory holds a `.gitignore` of `*`, so none of it is ever committed. Empty writes
    /// nothing at all. Refused for a run on a snapshot (which is read-only) and for a start that
    /// waits on its start preflight (whose tree is made later).
    pub seed_files: BTreeMap<String, String>,
}

impl StartRequest {
    /// Kyle starts the todo's own workflow on the current todo of `task_id`.
    pub fn new(task_id: impl Into<String>) -> Self {
        Self::on(StartSubject::Task {
            id: task_id.into(),
            todo_index: None,
        })
    }

    /// A start on the project `project_id`, with no task.
    pub fn project(project_id: impl Into<String>) -> Self {
        Self::on(StartSubject::Project {
            id: project_id.into(),
        })
    }

    fn on(subject: StartSubject) -> Self {
        Self {
            subject,
            workflow: None,
            overrides: BTreeMap::new(),
            started_by: StartedBy::Person,
            run_id: None,
            parent: None,
            lane: None,
            lane_dirs: BTreeMap::new(),
            tree: RunTree::default(),
            trees: Vec::new(),
            env: Vec::new(),
            unattended: None,
            origin: None,
            definition_commit: None,
            queue: false,
            test_mode: false,
            pass_limits: Vec::new(),
            node_tiers: Vec::new(),
            work_ahead: None,
            start_at: None,
            seed_files: BTreeMap::new(),
        }
    }

    /// The task the run is on; `None` for a project subject.
    pub fn task_id(&self) -> Option<&str> {
        self.subject.task_id()
    }
}

/// Why a command was refused, in the order start checks them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalKind {
    UnknownTask,
    UnknownProject,
    /// The request asks for something this version cannot do yet (a lane or snapshot tree, a run
    /// with no task, a dispatcher started as a task run).
    Unsupported,
    /// The request itself is wrong: a reserved run id that is not a UUID v7 or is taken, or a
    /// definition commit the layers were not read from.
    BadRequest,
    /// A run with no task was asked to run a workflow that reads the task.
    NeedsTask,
    Group,
    NoOpenTodo,
    ActiveRun,
    UnknownWorkflow,
    /// The workflow already runs its `instances` in the project.
    InstanceLimit,
    Invalid,
    MissingInput,
    AgentUnavailable,
    InterpreterMissing,
    McpServerMissing,
    LowDiskSpace,
    NoTaskWorktree,
    /// No such run, or the command does not apply in the run's state.
    UnknownRun,
    WrongState,
    /// More than one step failed and the command named none.
    SeveralFailed,
    /// A retry step with the definition read again would lose a completed result.
    FreshDefinition,
    NoGate,
    /// A built-in's start gate was asked to change (an edit, a revision) or to be approved by
    /// a peer that cannot speak for a person.
    StartGate,
    InvalidEdit,
    NoSession,
    /// A restore holds new work in the project back.
    Held,
    /// The run has no environment wait to act on.
    NotWaiting,
    /// A run with the id is loaded already.
    AlreadyLoaded,
    /// Workflows are draining: no node starts.
    Draining,
    /// The run is over its cost cap.
    OverCap,
    /// The run has no try of the key in flight.
    NoTry,
    Io,
}

/// What a refusal offers to do instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Offer {
    Resume(RunId),
    Cancel(RunId),
    /// Start again with [`StartRequest::queue`] set.
    Queue,
}

/// A refused command: what is wrong and what to do about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub kind: RefusalKind,
    pub message: String,
    /// What fixes it; shown after the message.
    pub fix: String,
    pub offers: Vec<Offer>,
}

impl Refusal {
    pub fn new(kind: RefusalKind, message: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            fix: fix.into(),
            offers: Vec::new(),
        }
    }

    fn io(error: impl fmt::Display) -> Self {
        Self::new(RefusalKind::Io, error.to_string(), "")
    }
}

impl From<RuntimeError> for Refusal {
    fn from(error: RuntimeError) -> Self {
        let text = error.to_string();
        match error {
            RuntimeError::UnknownRun(id) => unknown_run(&id),
            RuntimeError::Over(_) => Self::new(
                RefusalKind::WrongState,
                "The run is over.",
                "Restart it (workflow: restart), or start a new one.",
            ),
            RuntimeError::NoGate(key) => Self::new(
                RefusalKind::NoGate,
                format!("No gate is open at {key}."),
                "Act on the gate the run is waiting at.",
            ),
            RuntimeError::StartGate(message) => Self::new(RefusalKind::StartGate, message, ""),
            RuntimeError::NothingAsked(_) => {
                Self::new(RefusalKind::WrongState, NOTHING_TO_ANSWER, "")
            }
            RuntimeError::NoPrereqWait(run, key) => Self::new(
                RefusalKind::WrongState,
                format!("Run {run} has no prerequisite wait at {key}."),
                "It may have been cleared already.",
            ),
            RuntimeError::NotWaiting(..) => Self::new(
                RefusalKind::WrongState,
                format!("{text}."),
                "It may have been cleared already.",
            ),
            RuntimeError::NoWaitHeld(..) => Self::new(RefusalKind::NotWaiting, text, ""),
            RuntimeError::NoQuestion(run, key) => Self::new(
                RefusalKind::WrongState,
                format!("Run {run} has no question waiting at {key}."),
                "",
            ),
            RuntimeError::NotBlocked(run, key) => Self::new(
                RefusalKind::WrongState,
                format!("Run {run} has no step blocked at {key}."),
                "",
            ),
            RuntimeError::Duplicate(_) => Self::new(RefusalKind::AlreadyLoaded, text, ""),
            RuntimeError::Draining => Self::new(RefusalKind::Draining, text, ""),
            RuntimeError::OverCap { .. } => Self::new(RefusalKind::OverCap, text, ""),
            RuntimeError::NoTryRunning(..) => Self::new(RefusalKind::NoTry, text, ""),
            RuntimeError::Io(_) => Self::new(RefusalKind::Io, text, ""),
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)?;
        if !self.fix.is_empty() {
            write!(formatter, " {}", self.fix)?;
        }
        Ok(())
    }
}

impl std::error::Error for Refusal {}

/// Why a peer that cannot attest a person may not approve a built-in's start gate.
pub const PERSON_ONLY_REFUSAL: &str = "approving a Slack post needs a person at a bongos window";

/// Refuses closing the gate of `key` in `state` for a peer that cannot attest a person
/// (`attested` false) when it is a built-in's start gate. Any other gate is left to the verb.
pub fn refuse_unattested(state: &RunState, key: &NodeKey, attested: bool) -> Result<(), Refusal> {
    if !attested && state.person_only_gates.contains(key) {
        return Err(Refusal::new(
            RefusalKind::StartGate,
            PERSON_ONLY_REFUSAL,
            "",
        ));
    }
    Ok(())
}

fn start_gate_as_is() -> Refusal {
    Refusal::new(RefusalKind::StartGate, crate::runtime::START_GATE_AS_IS, "")
}

fn unknown_run(id: &str) -> Refusal {
    Refusal::new(
        RefusalKind::UnknownRun,
        format!("No run {id} is loaded."),
        "Pick a task with an active run.",
    )
}

/// The status a run shows, derived from its replayed state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStatus {
    Queued,
    Running,
    /// Paused while keys still run; Paused once they finish.
    Pausing,
    Paused,
    Halted,
    /// At an open gate, interrupted by a quit, held on a check that gave no verdict, or at an
    /// environment wait only a person can clear. A run at any other environment wait shows
    /// Running: it goes on by itself once the environment is fine ([`RunState::attention`] says
    /// what it waits for).
    WaitingOnYou,
    Failed,
    Succeeded,
    Cancelled,
}

impl RunStatus {
    pub fn of(state: &RunState) -> Self {
        if state.cancelled {
            return Self::Cancelled;
        }
        match state.ended {
            Some((EndState::Succeeded, _)) => return Self::Succeeded,
            Some((EndState::Failed, _)) => return Self::Failed,
            None => {}
        }
        if state.halted {
            Self::Halted
        } else if !state.interrupted.is_empty()
            || !state.open_gates.is_empty()
            || !state.held.is_empty()
            || !state.questions.is_empty()
            || !state.blocked.is_empty()
            || state.ending.is_some()
            || state
                .env_waits
                .values()
                .any(|wait| wait.action == WaitAction::Ask)
        {
            Self::WaitingOnYou
        } else if state.paused {
            if state.running.is_empty() {
                Self::Paused
            } else {
                Self::Pausing
            }
        } else if state.running.is_empty() && state.finished.is_empty() {
            Self::Queued
        } else {
            Self::Running
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Pausing => "pausing",
            Self::Paused => "paused",
            Self::Halted => "halted",
            Self::WaitingOnYou => "waiting on you",
            Self::Failed => "failed",
            Self::Succeeded => "succeeded",
            Self::Cancelled => "cancelled",
        }
    }

    /// Whether the run holds its task: every status but succeeded and cancelled. A failed
    /// run stays active until a retry or a cancel closes it out.
    pub fn is_active(self) -> bool {
        !matches!(self, Self::Succeeded | Self::Cancelled)
    }

    /// Whether the run moves on by itself: queued, running, or pausing while its keys finish.
    /// Halted, failed, paused and waiting-on-you runs wait for a person.
    pub fn progresses_alone(self) -> bool {
        matches!(self, Self::Queued | Self::Running | Self::Pausing)
    }
}

/// What the lifecycle tells the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowEvent {
    Changed {
        run: RunId,
        task_id: String,
        state: RunStatus,
    },
}

/// A decision a run recorded (`DecisionRecorded`) that the lifecycle had not handed on yet. A
/// reload hands every decision of a loaded run on again, so whoever keeps them must take a
/// decision it already has as a no-op.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewDecision {
    pub run: RunId,
    pub task_id: String,
    pub decision: bongos_workflow_model::RecordedDecision,
}

/// The checks of a start that read the machine: agent CLIs, the interpreter and MCP servers.
/// The app answers from 04's health and the program runner's lookup; tests script them.
pub trait StartChecks {
    /// Whether the agent CLI can run; the fix text when it cannot.
    fn agent(&self, kind: AgentKind) -> Result<(), String>;
    /// Whether a program interpreter is there; the fix text when it is not.
    fn interpreter(&self) -> Result<(), String>;
    /// The MCP servers installed for `kind`; `None` when not discovered yet, which skips the
    /// check.
    fn mcp_servers(&self, kind: AgentKind) -> Option<BTreeSet<String>>;
    /// The settings validation reads (ceilings, fan-out width, network, shipped programs).
    fn validation(&self) -> bongos_workflow_model::validate::ValidationContext {
        bongos_workflow_model::validate::ValidationContext::default()
    }
    /// `workflows.mcp_exclude`.
    fn mcp_exclude(&self) -> Vec<String> {
        Vec::new()
    }
    /// The merge method the repository of task `task_id` declares (`task.merge_method`); `None`
    /// when it declares none, which reads as `squash`.
    fn merge_method(&self, _tree: &WorkTree, _task_id: &str) -> Option<String> {
        None
    }
}

/// Makes run worktrees. [`GitWorktrees`] in the app; tests may use their own.
pub trait RunWorktrees: Send {
    fn create(
        &mut self,
        task: &TaskCheckout,
        run_id: &str,
        attempt: u32,
        settings: &WorkflowsSettings,
    ) -> Result<RunWorktree, WorktreeError>;

    /// Undoes a [`Self::create`] of `made` from `task` whose start was then refused
    /// ([`worktrees::discard_run`]). By default nothing is undone.
    fn discard(&mut self, _task: &TaskCheckout, _made: &RunWorktree) -> Result<(), WorktreeError> {
        Ok(())
    }

    /// The branch checked out in the repository `repo`'s main checkout, which a run on the
    /// repository with no base named starts from; `None` when it cannot tell.
    fn base_branch(&mut self, _repo: &Path) -> Option<String> {
        None
    }

    /// The run worktree of attempt `attempt` of the group run `run_id` of the branch group
    /// `slug`, cut in the checkout `repo` from the fetched remote head of `group_branch`
    /// ([`worktrees::create_group_run`]). By default no group run is made.
    fn group_run(
        &mut self,
        repo: &Path,
        _slug: &str,
        _group_branch: &str,
        _run_id: &str,
        _attempt: u32,
        _settings: &WorkflowsSettings,
    ) -> Result<RunWorktree, WorktreeError> {
        Err(WorktreeError::Io {
            path: repo.to_path_buf(),
            message: "no group run is made here".to_string(),
        })
    }

    /// The run worktree of a task run in a lane's tree at `path`, which the lane already put on
    /// the run branch ([`worktrees::lane_run`]); `common_dir` is the repository's trusted git
    /// common directory. By default no run is made in a lane's tree.
    fn lane(
        &mut self,
        _task: &TaskCheckout,
        _run_id: &str,
        _attempt: u32,
        path: &Path,
        _common_dir: Option<&Path>,
        _settings: &WorkflowsSettings,
    ) -> Result<RunWorktree, WorktreeError> {
        Err(WorktreeError::Io {
            path: path.to_path_buf(),
            message: "no run is made in a lane's tree here".to_string(),
        })
    }
}

/// The free bytes on the disk holding a path ([`worktrees::disk_free_bytes`] in the app).
pub type FreeSpace = Arc<dyn Fn(&Path) -> Option<u64> + Send + Sync>;

/// Run worktrees made with git ([`worktrees::create_run`]): a new branch from the task branch,
/// after the free-space check.
pub struct GitWorktrees {
    pub git: Git,
    pub free_space: FreeSpace,
}

impl GitWorktrees {
    /// Git from `PATH` and the real free-space check.
    pub fn system() -> Self {
        Self {
            git: Git::new("git"),
            free_space: Arc::new(worktrees::disk_free_bytes),
        }
    }
}

impl RunWorktrees for GitWorktrees {
    fn create(
        &mut self,
        task: &TaskCheckout,
        run_id: &str,
        attempt: u32,
        settings: &WorkflowsSettings,
    ) -> Result<RunWorktree, WorktreeError> {
        let free_space = self.free_space.clone();
        futures::executor::block_on(worktrees::create_run(
            &self.git,
            task,
            run_id,
            attempt,
            settings,
            &move |path: &Path| free_space(path),
        ))
    }

    fn discard(&mut self, task: &TaskCheckout, made: &RunWorktree) -> Result<(), WorktreeError> {
        futures::executor::block_on(worktrees::discard_run(&self.git, task, made))
    }

    fn base_branch(&mut self, repo: &Path) -> Option<String> {
        futures::executor::block_on(worktrees::checked_out_branch(&self.git, repo))
    }

    fn group_run(
        &mut self,
        repo: &Path,
        slug: &str,
        group_branch: &str,
        run_id: &str,
        attempt: u32,
        settings: &WorkflowsSettings,
    ) -> Result<RunWorktree, WorktreeError> {
        let free_space = self.free_space.clone();
        futures::executor::block_on(worktrees::create_group_run(
            &self.git,
            repo,
            slug,
            group_branch,
            run_id,
            attempt,
            settings,
            &move |path: &Path| free_space(path),
        ))
    }

    fn lane(
        &mut self,
        task: &TaskCheckout,
        run_id: &str,
        attempt: u32,
        path: &Path,
        common_dir: Option<&Path>,
        settings: &WorkflowsSettings,
    ) -> Result<RunWorktree, WorktreeError> {
        let free_space = self.free_space.clone();
        futures::executor::block_on(worktrees::lane_run(
            &self.git,
            task,
            run_id,
            attempt,
            path,
            common_dir,
            settings,
            &move |path: &Path| free_space(path),
        ))
    }
}

/// What the app knows at a start, read before the lifecycle is locked.
pub struct StartContext<'a> {
    pub tree: &'a WorkTree,
    /// The run a live-modes source reports on the task (`can_start_run`), if any.
    pub active_run: Option<ActiveRun>,
    pub checks: &'a dyn StartChecks,
    /// The commit of the project repository the project layer of the dirs was read from, which
    /// the first attempt records; `None` when the layer is not a repository's.
    pub definition_commit: Option<String>,
    /// The definitions tree the agents of a run with no task are pointed at when the run is on no
    /// snapshot: the project repository's checkout of them. `None` points them at the project's
    /// own folder.
    pub definitions: Option<PathBuf>,
    /// The task's own tree of each of its repositories after the primary, with the task's branch
    /// there, as the task's start recorded it: a task run in a fresh worktree gets a run worktree
    /// of each, made as the primary's is. Empty for a task in one repository.
    pub repos: Vec<RepoTree>,
}

/// What the success end of a run with no task does ([`Lifecycle::project_end`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectEnd {
    /// The merge of its run branch, when its start named a branch to merge into.
    pub merge: Option<ProjectMergeRequest>,
    /// The merge is recorded already.
    pub merged: bool,
    /// The `document` outcomes to copy into the project's files folder once merged.
    pub documents: Option<crate::outcomes::ProjectDocuments>,
}

/// How the success end of a run with no task settles ([`project_settlement`]).
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectSettled {
    pub settlement: Settlement,
    /// The new head of the branch merged into, to record before settling.
    pub merged_head: Option<String>,
}

/// The success end of a run with no task: with a branch to merge into, the run branch is merged
/// into it in the run tree ([`merge_project_run`]); when another worktree (a person's checkout
/// included) has that branch out, the run waits on a person at the merge gate with the run
/// branch and every checkout as they were, and once the person approves the merge is tried
/// again (nothing is merged when the branch already holds the run's commits). A conflict or any
/// other refusal fails the run, the run branch intact. With no branch to merge into, or a merge
/// already recorded, nothing is merged. Once merged (or with nothing to merge) the run's
/// `document` outcomes are copied into the project's files folder
/// ([`crate::outcomes::deliver_project_documents`]); a promised document that could not be
/// delivered fails the run, else it succeeds.
pub async fn project_settlement(git: &Git, end: &ProjectEnd) -> ProjectSettled {
    let succeed = |merged_head| {
        let settlement = match end
            .documents
            .as_ref()
            .map(crate::outcomes::deliver_project_documents)
        {
            Some(Err(failure)) => Settlement::Fail(failure),
            _ => Settlement::Succeed,
        };
        ProjectSettled {
            settlement,
            merged_head,
        }
    };
    let Some(request) = end.merge.as_ref().filter(|_| !end.merged) else {
        return succeed(None);
    };
    let fail = |reason, detail: String| ProjectSettled {
        settlement: Settlement::Fail(bongos_workflow_model::Failure::new(reason, None, detail)),
        merged_head: None,
    };
    match merge_project_run(git, request).await {
        Ok(ProjectMerged::Merged { head }) => succeed(Some(head)),
        Ok(ProjectMerged::AlreadyIn) => succeed(None),
        Err(refusal @ ProjectMergeRefusal::CheckedOut { .. }) => ProjectSettled {
            settlement: Settlement::Wait {
                key: crate::task_link::gate_key(crate::task_link::MERGE_GATE),
                question: refusal.to_string(),
            },
            merged_head: None,
        },
        Err(refusal @ ProjectMergeRefusal::Conflict(_)) => fail(
            bongos_workflow_model::FailureReason::MergeConflict,
            refusal.to_string(),
        ),
        Err(refusal) => fail(
            bongos_workflow_model::FailureReason::WorktreeUnavailable,
            refusal.to_string(),
        ),
    }
}

/// Where a halted run can be edited: its worktree and its fan-out branch worktrees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HaltWorktrees {
    pub run: PathBuf,
    pub branches: Vec<PathBuf>,
}

/// The marker file the `workflow: clear finished` action will leave in a run directory it
/// clears; a run with it is never loaded.
pub const CLEARED_FILE: &str = "cleared";

/// What [`Lifecycle::clear_finished`] did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ClearOutcome {
    /// The runs that left the lifecycle: their marker is written.
    pub cleared: Vec<RunId>,
    /// The runs that stay listed because their marker could not be written, with the error.
    pub failed: Vec<(RunId, String)>,
}

/// A run directory that holds the `cleared` marker of a run that ended succeeded or was
/// cancelled: the worktrees it left are offered for removal by `workflow: clear finished`.
#[derive(Debug, Clone, PartialEq)]
pub struct ClearedRun {
    pub id: RunId,
    /// `<task dir>/runs/<id>`.
    pub dir: PathBuf,
    /// The worktree of the current attempt, as the record says.
    pub worktree: RunWorktree,
    /// The number of the current attempt.
    pub attempt: u32,
    /// The task the run is on, from its own task file: its worktree names the repository.
    pub checkout: TaskCheckout,
    pub status: RunStatus,
    /// When the attempt ended or was cancelled: the modification time of its event log.
    pub finished: std::time::SystemTime,
}

/// The cleared runs under every task directory of `tree`, with the worktree of their current
/// attempt. A directory whose record or log cannot be read, and a run that is not succeeded or
/// cancelled, is skipped (logged): only a finished run is ever offered for removal. Reads only.
pub fn find_cleared(tree: &WorkTree) -> Vec<ClearedRun> {
    let mut found = Vec::new();
    for task in tree.tasks() {
        let runs = bongos_work_model::layout::runs_dir(&task.dir);
        let Ok(listing) = fs::read_dir(&runs) else {
            continue;
        };
        let mut dirs: Vec<PathBuf> = listing
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_dir() && path.join(CLEARED_FILE).exists())
            .collect();
        dirs.sort();
        let checkout = match &task.file {
            Some(file) => TaskCheckout::from_task(task.slug.clone(), file),
            None => TaskCheckout {
                slug: task.slug.clone(),
                worktree: None,
                branch: None,
            },
        };
        for dir in dirs {
            match read_cleared(&dir, &checkout) {
                Ok(Some(run)) => found.push(run),
                Ok(None) => {}
                Err(reason) => log::warn!(
                    "workflows: cannot offer the worktrees of {}: {reason}",
                    dir.display()
                ),
            }
        }
    }
    found
}

fn read_cleared(dir: &Path, checkout: &TaskCheckout) -> Result<Option<ClearedRun>, String> {
    let text =
        fs::read_to_string(dir.join(RUN_FILE)).map_err(|error| format!("{RUN_FILE}: {error}"))?;
    let record = RunToml::parse(&text).map_err(|error| error.to_string())?;
    if record.tree.is_some() {
        // A snapshot or a project's repository tree is not a task run worktree: never offered
        // for removal here.
        return Ok(None);
    }
    let attempt = record
        .current_attempt()
        .ok_or_else(|| format!("{RUN_FILE} has no attempt"))?;
    let events = attempt_dir(dir, attempt.n).join(crate::runtime::EVENTS_FILE);
    let bytes = fs::read(&events).map_err(|error| format!("{}: {error}", events.display()))?;
    let parsed =
        bongos_workflow_model::record::parse_log(&bytes).map_err(|error| error.to_string())?;
    let status = RunStatus::of(&bongos_workflow_model::record::replay(&parsed.events));
    if !matches!(status, RunStatus::Succeeded | RunStatus::Cancelled) {
        return Ok(None);
    }
    let finished = fs::metadata(&events)
        .and_then(|metadata| metadata.modified())
        // Unknown: never old enough to be offered.
        .unwrap_or_else(|_| std::time::SystemTime::now());
    Ok(Some(ClearedRun {
        id: record.id.clone(),
        dir: dir.to_path_buf(),
        worktree: attempt_worktree(attempt, checkout)?,
        attempt: attempt.n,
        checkout: checkout.clone(),
        status,
        finished,
    }))
}

/// Refuses a fresh task run whose task has no tree in one of its further repositories, before any
/// run worktree is made: each of `repos` must be a directory.
fn check_repo_sources(repos: &[RepoTree]) -> Result<(), Refusal> {
    match repos.iter().find(|source| !source.path.is_dir()) {
        Some(source) => Err(Refusal::new(
            RefusalKind::NoTaskWorktree,
            format!(
                "This task has no worktree in {}: {} is missing.",
                source.repo,
                source.path.display()
            ),
            "Start the task again so each of its repositories gets its worktree.",
        )),
        None => Ok(()),
    }
}

/// The trees of a task run in a lane's tree, from the request's `trees` (the job's trees, the
/// primary first): none when it names one tree or none; else the run worktree `primary` (the
/// lane's tree, which the first of `trees` must be), then each further tree as named, which must
/// be a directory. Nothing is made or changed: the lane made and reset each tree.
fn lane_repo_trees(trees: &[RepoTree], primary: &RunWorktree) -> Result<Vec<RepoTree>, Refusal> {
    let Some((first, rest)) = trees.split_first() else {
        return Ok(Vec::new());
    };
    if rest.is_empty() {
        return Ok(Vec::new());
    }
    if first.path != primary.path {
        return Err(Refusal::new(
            RefusalKind::BadRequest,
            format!(
                "The first of the run's trees, {}, is not its lane tree {}.",
                first.path.display(),
                primary.path.display()
            ),
            "Name the lane's tree of the primary repository first.",
        ));
    }
    let mut out = vec![RepoTree {
        repo: first.repo.clone(),
        path: primary.path.clone(),
        branch: primary.branch.clone(),
    }];
    for tree in rest {
        if out.iter().any(|seen| seen.repo == tree.repo) {
            return Err(Refusal::new(
                RefusalKind::BadRequest,
                format!("The run names the tree of {} twice.", tree.repo),
                "Name each repository's tree once.",
            ));
        }
        if !tree.path.is_dir() {
            return Err(worktree_refusal(WorktreeError::Io {
                path: tree.path.clone(),
                message: format!("the lane's tree of {} is missing", tree.repo),
            }));
        }
        out.push(tree.clone());
    }
    Ok(out)
}

/// The refusal of a start whose run worktree was not made.
fn worktree_refusal(error: WorktreeError) -> Refusal {
    match error {
        WorktreeError::NotStarted => Refusal::new(
            RefusalKind::NoTaskWorktree,
            "This task has no worktree.",
            "Start the task first (task: start).",
        ),
        WorktreeError::LowDiskSpace { .. } => Refusal::new(
            RefusalKind::LowDiskSpace,
            format!("Not enough free space: {error}."),
            "Free some space, or lower workflows.min_free_disk_mb.",
        ),
        other => Refusal::io(other),
    }
}

/// The run worktree of `attempt`. A record that has no git directory (one written before the field)
/// gets the one under the common directory of the task's repository that names the tree, trusted
/// only where git puts it ([`linked_git_dir_from_record`]); a `.git` that names anything else
/// refuses. The common directory comes from the task's own worktree.
pub(crate) fn attempt_worktree(
    attempt: &Attempt,
    checkout: &TaskCheckout,
) -> Result<RunWorktree, String> {
    let path = PathBuf::from(&attempt.worktree);
    let git_dir = match &attempt.git_dir {
        Some(git_dir) if !git_dir.is_empty() => PathBuf::from(git_dir),
        // The tree is gone: no git call runs in it, and its branch goes alone (see `run_worktrees`).
        _ if !path.exists() => PathBuf::new(),
        _ => {
            let task_worktree = checkout.worktree.as_deref().filter(|tree| tree.is_dir());
            let task_worktree = task_worktree.ok_or_else(|| {
                "the task worktree is gone, so the git directory of the run worktree is unknown"
                    .to_string()
            })?;
            let common = futures::executor::block_on(Git::new("git").run(
                task_worktree,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            ))
            .map_err(|error| error.to_string())?;
            linked_git_dir_from_record(&path, Path::new(&common))
                .map_err(|error| format!("{error:#}"))?
        }
    };
    Ok(RunWorktree {
        run_dir: path
            .parent()
            .map_or_else(|| path.clone(), Path::to_path_buf),
        path,
        branch: attempt.branch.clone(),
        git_dir,
    })
}

/// One output field of a gate's held result, for `workflow: approve` with an edit.
#[derive(Debug, Clone, PartialEq)]
pub struct GateField {
    pub name: String,
    pub field_type: bongos_workflow_model::definition::FieldType,
    /// The held value.
    pub value: Value,
}

/// What [`Lifecycle::load_runs`] did.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct LoadReport {
    /// The runs loaded, in load order.
    pub loaded: Vec<RunId>,
    /// Each loaded run's orphan processes and what became of them.
    pub orphans: Vec<(RunId, Vec<(NodeKey, crate::process::OrphanOutcome)>)>,
    /// Run directories (or task `runs/` directories) skipped, each with the reason.
    pub skipped: Vec<(PathBuf, String)>,
}

fn skip(report: &mut LoadReport, path: &Path, reason: String) {
    log::warn!("workflows: skipped {}: {reason}", path.display());
    report.skipped.push((path.to_path_buf(), reason));
}

/// A run the lifecycle knows.
struct RunEntry {
    id: RunId,
    task_id: String,
    /// The slug of the project holding the task; `None` for a one-off.
    project: Option<String>,
    task: TaskCheckout,
    /// `<task dir>/runs/<id>`.
    dir: PathBuf,
    record: RunToml,
    worktree: RunWorktree,
    /// The definition revision in use within the current attempt.
    rev: u32,
    /// What the run was started with besides its task.
    setup: RunSetup,
}

impl RunEntry {
    fn attempt(&self) -> u32 {
        self.record.current_attempt().map_or(1, |attempt| attempt.n)
    }

    fn attempt_dir(&self) -> PathBuf {
        attempt_dir(&self.dir, self.attempt())
    }

    /// The context a runner gets for this run's current attempt.
    fn binding(&self) -> RunBinding {
        let task_dir = self
            .dir
            .parent()
            .and_then(Path::parent)
            .unwrap_or(&self.dir)
            .to_path_buf();
        RunBinding {
            workflow: self.record.workflow.clone(),
            task_id: self.task_id.clone(),
            task_dir,
            run_dir: self.dir.clone(),
            attempt_dir: self.attempt_dir(),
            worktree: self.worktree.clone(),
            checkout: self.task.clone(),
            inputs: self
                .record
                .inputs
                .iter()
                .map(|input| bongos_workflow_model::inputs::Input {
                    name: input.name.clone(),
                    value: input.value.clone(),
                    source: input.source.clone(),
                    missing: false,
                })
                .collect(),
            setup: RunSetup {
                gate: Some(crate::gate_policy::GateFacts {
                    workflow: self.record.workflow.clone(),
                    layer: self.record.layer.clone(),
                    definition_hash: self
                        .record
                        .current_attempt()
                        .map(|attempt| attempt.definition_hash.clone())
                        .unwrap_or_default(),
                    repository: self.setup.repositories.first().cloned(),
                }),
                ..self.setup.clone()
            },
        }
    }
}

/// The setup of a run as its record and the work tree have it: the lane, its directories and the
/// environment edits from the record, whether the tree is a snapshot, and for a project subject
/// the project of `tree` with its files folder (`project_dir`) and the definitions to point its
/// agents at.
/// The repositories the task `id` works in, the primary first: its own, else the one it inherits
/// (the nearest ancestor's, else its project's only one), as its worktree was cut from. Empty when
/// none is named.
pub(crate) fn run_repositories(tree: &WorkTree, id: &str) -> Vec<String> {
    let Some(file) = tree.task_by_id(id).and_then(|task| task.file.as_ref()) else {
        return Vec::new();
    };
    let own = bongos_graph_model::repos::task_repositories(file);
    if !own.is_empty() {
        return own;
    }
    bongos_work_model::rules::Place::locate(tree, id)
        .ok()
        .and_then(|place| place.inherited_repository())
        .into_iter()
        .collect()
}

fn setup_of(
    record: &RunToml,
    tree: &WorkTree,
    project_dir: &Path,
    checkouts: &[(String, PathBuf)],
) -> RunSetup {
    let snapshot = match &record.tree {
        Some(RunTreeRecord::Snapshot { path }) => Some(path.clone()),
        _ => None,
    };
    let project = match &record.subject {
        RunSubject::Project { id } => tree
            .projects
            .iter()
            .find(|project| project.task.id() == Some(id.as_str()))
            .map(|project| ProjectSource {
                project: project.clone(),
                files_dir: project_dir.to_path_buf(),
                definitions: snapshot
                    .clone()
                    .or_else(|| record.definitions.clone())
                    .unwrap_or_else(|| project_dir.to_path_buf()),
            }),
        RunSubject::Task { .. } => None,
    };
    // A run with no task names its declared repository now, so placement and adoption agree.
    let project_repository = match &record.subject {
        RunSubject::Project { .. } => {
            let declared = project
                .as_ref()
                .and_then(|source| source.project.file.as_ref())
                .map(|file| file.repositories.as_slice())
                .unwrap_or_default();
            Some(crate::fan_placement::declared_repository_of(
                record.tree.as_ref(),
                declared,
                checkouts,
            ))
        }
        RunSubject::Task { .. } => None,
    };
    let task_source = match (&record.subject, &record.definitions) {
        (RunSubject::Task { id }, Some(definitions)) => tree.task_by_id(id).and_then(|task| {
            Some(crate::runtime::TaskSource {
                task_toml: bongos_work_model::layout::task_file(
                    &definitions.join(task.definition.as_ref()?),
                ),
                file: task.file.clone()?,
                parent_goal: tree.parent_of(id).map(|parent| parent.goal().to_string()),
            })
        }),
        _ => None,
    };
    RunSetup {
        task_source,
        lane: record.lane.clone(),
        lane_dirs: record.lane_dirs.clone(),
        env: record.env.clone(),
        snapshot: snapshot.is_some(),
        work_dir: matches!(record.tree, Some(RunTreeRecord::Work)),
        detached: false,
        project,
        facts: crate::runtime::RunFacts {
            unattended: record.unattended.is_some_and(|choice| choice.value),
            started_by: Some(record.started_by),
            test_mode: record.test_mode,
        },
        trees: record
            .current_attempt()
            .map(|attempt| attempt.trees.clone())
            .unwrap_or_default(),
        repositories: record
            .subject
            .task_id()
            .map(|id| run_repositories(tree, id))
            .unwrap_or_default(),
        repos: record.repos.clone(),
        project_repository,
        gate: None,
        token_grants: Default::default(),
        job_deadline: None,
    }
}

/// `<project dir>/work/<run id>`: where a run with no task keeps what it writes besides its tree
/// (the scratch directories of its programs), beside its records and never inside them. A run
/// with no repository and no snapshot works in it.
pub fn project_work_dir(project_dir: &Path, run_id: &str) -> PathBuf {
    project_dir.join(PROJECT_WORK_DIR).join(run_id)
}

/// `run_id` as one plain path name: not empty, no separator, not `.` or `..`.
fn plain_name(run_id: &str) -> Option<&str> {
    let mut components = Path::new(run_id).components();
    match (components.next(), components.next()) {
        (Some(std::path::Component::Normal(name)), None) if name.to_str() == Some(run_id) => {
            Some(run_id)
        }
        _ => None,
    }
}

/// Makes the work directory of a new run with no repository, `<project dir>/work/<run id>`,
/// with its parent. Refused when `work` is not a real directory of the project folder (a
/// symbolic link could lead the run's writes anywhere, its records included) or the run's own
/// directory is already there.
fn create_project_work_dir(project_dir: &Path, run_id: &str) -> std::io::Result<PathBuf> {
    let invalid = |message: String| std::io::Error::new(std::io::ErrorKind::InvalidInput, message);
    let run_id = plain_name(run_id).ok_or_else(|| invalid(format!("bad run id '{run_id}'")))?;
    let parent = project_dir.join(PROJECT_WORK_DIR);
    match fs::symlink_metadata(&parent) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => {
            return Err(invalid(format!(
                "{} is not a directory of the project folder",
                parent.display()
            )));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => fs::create_dir_all(&parent)?,
        Err(error) => return Err(error),
    }
    let dir = parent.join(run_id);
    fs::create_dir(&dir)?;
    Ok(dir)
}

/// Removes the work directory of the run `run_id` with no repository, `<project dir>/work/<run
/// id>`, and only that: a run id that is not one plain name, a `work` that is not a real
/// directory, and a run directory that is a symbolic link or no directory are refused, and
/// nothing is removed. A directory already gone is `Ok(false)`. Links inside it are removed, never
/// followed.
pub fn remove_project_work_dir(project_dir: &Path, run_id: &str) -> std::io::Result<bool> {
    let invalid = |message: String| std::io::Error::new(std::io::ErrorKind::InvalidInput, message);
    let run_id = plain_name(run_id).ok_or_else(|| invalid(format!("bad run id '{run_id}'")))?;
    let parent = project_dir.join(PROJECT_WORK_DIR);
    let dir = parent.join(run_id);
    for path in [&parent, &dir] {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(invalid(format!(
                    "{} is not a real directory",
                    path.display()
                )));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        }
    }
    fs::remove_dir_all(&dir)?;
    Ok(true)
}

/// The first of `writable` that `snapshot` contains or lies inside, symlinks resolved, so a
/// read-only snapshot never shares files with a directory its run may write.
fn snapshot_overlap<'a>(
    snapshot: &Path,
    writable: impl IntoIterator<Item = &'a Path>,
) -> Option<&'a Path> {
    let snapshot = resolved(snapshot);
    writable.into_iter().find(|dir| {
        let dir = resolved(dir);
        dir.starts_with(&snapshot) || snapshot.starts_with(&dir)
    })
}

/// `path` with symlinks resolved as far as it exists; the rest is appended as written.
pub(crate) fn resolved(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut existing = path;
    loop {
        if let Ok(canonical) = existing.canonicalize() {
            return rest
                .into_iter()
                .rev()
                .fold(canonical, |path, part| path.join(part));
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                existing = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// The directory of a project's files folder holding the per-run work directories.
pub const PROJECT_WORK_DIR: &str = "work";

/// `<run dir>/attempts/<n>`.
pub fn attempt_dir(run_dir: &Path, attempt: u32) -> PathBuf {
    run_dir.join("attempts").join(attempt.to_string())
}

/// The active run of each task of `tree` (by task id), read from the run records in each task's
/// folder (`runs/<id>`), for a process with no run engine loaded: a read mode, or a window that
/// does not hold the writer. Active is what holds a task ([`RunStatus::is_active`]), as the
/// current attempt's log says. A record that cannot be read is skipped; of two active runs on one
/// task the newest (run ids are UUID v7) is named.
pub fn active_runs_on_disk(tree: &WorkTree) -> BTreeMap<String, RunId> {
    let mut active: BTreeMap<String, RunId> = BTreeMap::new();
    for task in tree.tasks() {
        let Some(task_id) = task.id() else {
            continue;
        };
        let Ok(entries) = fs::read_dir(task.dir.join(RUNS_DIR)) else {
            continue;
        };
        for entry in entries.flatten() {
            let Some((run, status)) = recorded_status(&entry.path()) else {
                continue;
            };
            if !status.is_active() {
                continue;
            }
            let newer = active.get(task_id).is_none_or(|known| *known < run);
            if newer {
                active.insert(task_id.to_string(), run);
            }
        }
    }
    active
}

/// The id and status of the run whose directory is `dir`, from its `run.toml` and the log of its
/// current attempt; `None` when either cannot be read.
fn recorded_status(dir: &Path) -> Option<(RunId, RunStatus)> {
    let text = fs::read_to_string(dir.join(RUN_FILE)).ok()?;
    let record = RunToml::parse(&text).ok()?;
    let attempt = record.current_attempt()?;
    let events = attempt_dir(dir, attempt.n).join(crate::runtime::EVENTS_FILE);
    let parsed = bongos_workflow_model::record::parse_log(fs::read(events).ok()?).ok()?;
    let state = bongos_workflow_model::record::replay(&parsed.events);
    Some((record.id, RunStatus::of(&state)))
}

/// `<attempt dir>/definition/<rev>`.
pub fn definition_copy_dir(attempt_dir: &Path, rev: u32) -> PathBuf {
    attempt_dir.join("definition").join(rev.to_string())
}

/// `<attempt dir>/schemas/<rev>/<node>.json`: the node's one schema document of definition
/// revision `rev`, beside `definition/<rev>` and never inside it, so it cannot clash with a
/// definition's own `schemas/<name>.json` or change the definition hash. The file only feeds the
/// agents; nothing reads it back to validate.
pub fn schema_file(attempt_dir: &Path, rev: u32, node: &str) -> PathBuf {
    attempt_dir
        .join("schemas")
        .join(rev.to_string())
        .join(format!("{node}.json"))
}

/// Writes every node's document of `definition` to `schemas/<rev>/`.
fn write_schemas(attempt_dir: &Path, rev: u32, definition: &Definition) -> std::io::Result<()> {
    let dir = attempt_dir.join("schemas").join(rev.to_string());
    if dir.exists() {
        fs::remove_dir_all(&dir)?;
    }
    fs::create_dir_all(&dir)?;
    for node in &definition.nodes {
        fs::write(
            schema_file(attempt_dir, rev, &node.name),
            node.schema.document().to_string(),
        )?;
    }
    Ok(())
}

/// The text of the node's schema file for revision `rev`. A run from before the files existed has
/// none: it is written from the node's stored document then.
pub fn schema_text(attempt_dir: &Path, rev: u32, node: &Node) -> Result<String, String> {
    let path = schema_file(attempt_dir, rev, &node.name);
    match fs::read_to_string(&path) {
        Ok(text) => Ok(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let text = node.schema.document().to_string();
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|error| format!("{}: {error}", path.display()))?;
            }
            fs::write(&path, &text).map_err(|error| format!("{}: {error}", path.display()))?;
            Ok(text)
        }
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

/// The live runs and their records, over a [`Runtime`].
pub struct Lifecycle<R: Runner> {
    runtime: Runtime<R>,
    worktrees: Box<dyn RunWorktrees>,
    settings: WorkflowsSettings,
    /// The values read at a start and a reload, shared with the engine.
    wiring: Arc<crate::extensions::EngineWiring>,
    /// The rule for a node's `needs` in the installed rules, read by a restart or a reload.
    needs: Option<bongos_workflow_model::NodeKeyRule>,
    runs: Vec<RunEntry>,
    /// What the last event for a run said: its status and its open gates, so a second gate in a
    /// run that already waits is an update too.
    statuses: BTreeMap<RunId, (RunStatus, BTreeSet<NodeKey>)>,
    events: Vec<WorkflowEvent>,
    /// How many decisions of each run were handed on, and those not taken yet.
    decisions_seen: BTreeMap<RunId, usize>,
    new_decisions: Vec<NewDecision>,
    /// The files of the projects whose writer moves to another process now: no run starts under
    /// them ([`Self::refuse_starts_under`]).
    moving: Vec<PathBuf>,
    /// The runs of the projects another process writes, read from their records to be shown
    /// ([`Self::observe_runs`]), in start order. Nothing drives them here and no command reaches
    /// them: every command looks among `runs` only.
    observed: Vec<ObservedRun>,
    /// The wall clock an answer to a sandbox ask is timed by; tests set a fixed one.
    clock: WallClock,
    /// Whether a start of a checked run is held until its start preflight passed.
    gating: bool,
    /// The runs held for their start preflight, with what the start left to make.
    gated: BTreeMap<RunId, Gated>,
    /// The version of this process, recorded on each attempt it creates; tests set another.
    bongos_version: String,
    /// `work.repositories` as the app has them, each name with its expanded checkout path: where
    /// a run with no task finds the declared repository of its tree when it is bound.
    checkouts: Vec<(String, PathBuf)>,
}

/// A run held for its start preflight ([`Lifecycle::set_gating`]).
struct Gated {
    /// The run waits Queued for an instance slot too: the gate leaves that hold.
    held_back: bool,
    /// The trees the start left unmade.
    trees: Option<DeferredTrees>,
}

/// What a gated start leaves to make once its preflight passed.
enum DeferredTrees {
    Task {
        checkout: TaskCheckout,
        primary_repo: String,
        repos: Vec<RepoTree>,
    },
    Project {
        checkout: TaskCheckout,
    },
}

impl DeferredTrees {
    /// What the run log keeps of the trees a start left, `None` when it left none
    /// (`StartDeferred`).
    fn to_record(trees: Option<&Self>) -> bongos_workflow_model::DeferredStart {
        use bongos_workflow_model::DeferredStart;
        match trees {
            None => DeferredStart::Nothing,
            Some(Self::Task {
                checkout,
                primary_repo,
                repos,
            }) => DeferredStart::Task {
                slug: checkout.slug.clone(),
                worktree: checkout.worktree.clone(),
                branch: checkout.branch.clone(),
                primary_repo: primary_repo.clone(),
                repos: repos.clone(),
            },
            Some(Self::Project { checkout }) => DeferredStart::Project {
                slug: checkout.slug.clone(),
                worktree: checkout.worktree.clone(),
                branch: checkout.branch.clone(),
            },
        }
    }

    /// The trees the run log kept ([`Self::to_record`]).
    fn from_record(record: &bongos_workflow_model::DeferredStart) -> Option<Self> {
        use bongos_workflow_model::DeferredStart;
        match record.clone() {
            DeferredStart::Nothing => None,
            DeferredStart::Task {
                slug,
                worktree,
                branch,
                primary_repo,
                repos,
            } => Some(Self::Task {
                checkout: TaskCheckout {
                    slug,
                    worktree,
                    branch,
                },
                primary_repo,
                repos,
            }),
            DeferredStart::Project {
                slug,
                worktree,
                branch,
            } => Some(Self::Project {
                checkout: TaskCheckout {
                    slug,
                    worktree,
                    branch,
                },
            }),
        }
    }
}

/// A run another process drives, as its records on disk say.
struct ObservedRun {
    entry: RunEntry,
    definition: Definition,
    /// The replayed log of the current attempt.
    state: RunState,
    /// The branches of the run's placed fans, from the same log.
    branches: Vec<crate::runs_panel::BranchJob>,
    /// What `run.toml`, the current attempt's log and the `cleared` marker looked like when they
    /// were read: the run is read again once one differs.
    stamps: [FileStamp; 3],
}

/// What reading a run's current log gave: its replay, the bytes read and its placed branches.
struct ReadLog {
    state: RunState,
    len: u64,
    branches: Vec<crate::runs_panel::BranchJob>,
}

/// The modification time and length of a file, `None` when it cannot be read.
type FileStamp = Option<(std::time::SystemTime, u64)>;

fn file_stamp(path: &Path) -> FileStamp {
    let metadata = fs::metadata(path).ok()?;
    Some((metadata.modified().ok()?, metadata.len()))
}

/// The stamps of the files of run directory `dir` whose current attempt's log is `events`.
fn run_stamps(dir: &Path, events: &Path) -> [FileStamp; 3] {
    [
        file_stamp(&dir.join(RUN_FILE)),
        file_stamp(events),
        file_stamp(&dir.join(CLEARED_FILE)),
    ]
}

impl<R: Runner> Lifecycle<R> {
    pub fn new(runner: R, worktrees: Box<dyn RunWorktrees>, settings: WorkflowsSettings) -> Self {
        let mut runtime = Runtime::new(settings.limits, runner);
        runtime.set_env_waits(settings.env_waits);
        runtime.set_unattended_rules(settings.unattended_rules.clone());
        Self {
            runtime,
            worktrees,
            settings,
            wiring: Arc::default(),
            needs: None,
            runs: Vec::new(),
            statuses: BTreeMap::new(),
            events: Vec::new(),
            decisions_seen: BTreeMap::new(),
            new_decisions: Vec::new(),
            moving: Vec::new(),
            observed: Vec::new(),
            clock: consent::system_clock(),
            gating: false,
            gated: BTreeMap::new(),
            bongos_version: bongos_version::version().to_string(),
            checkouts: Vec::new(),
        }
    }

    /// Reads the spread limit from `wiring`.
    pub fn set_wiring(&mut self, wiring: Arc<crate::extensions::EngineWiring>) {
        self.runtime.set_wiring(wiring.clone());
        self.wiring = wiring;
    }

    /// Records `version` on the attempts this lifecycle creates from now on, instead of this
    /// binary's own version.
    pub fn set_bongos_version(&mut self, version: impl Into<String>) {
        self.bongos_version = version.into();
    }

    /// Times the answers to sandbox asks by `clock` from now on.
    pub fn set_wall_clock(&mut self, clock: WallClock) {
        self.clock = clock;
    }

    /// Now by the lifecycle's wall clock, as RFC 3339: when a wait the engine starts begins.
    pub fn now_text(&self) -> String {
        consent::rfc3339((self.clock)())
    }

    /// Answers `run`'s pending ask to run its programs without the OS sandbox, as `by`, at the
    /// lifecycle's clock. Allowed: `ConsentAnswered { allowed: true }` is appended, then (only once
    /// it is written) the run is granted for the rest of its life in this process and its held
    /// keys start again. Stopped: `ConsentAnswered { allowed: false }` is appended and replay
    /// fails each held key `refused: no OS sandbox`. Refused when nothing is pending (a second
    /// answer finds the first took it) and when the answer cannot be written (the ask stays).
    pub fn answer_unsandboxed(
        &mut self,
        run: &str,
        allowed: bool,
        by: &str,
    ) -> Result<(), Refusal> {
        self.entry(run)?;
        let at = consent::rfc3339((self.clock)());
        self.runtime.answer_consent(run, allowed, by, at)?;
        self.note(run);
        Ok(())
    }

    /// Appends the environment waits the runs call for ([`Runtime::record_env_waits`]), each
    /// since now by the lifecycle's clock, with `action_for` choosing what is done about each.
    /// Whether any run got one.
    pub fn record_env_waits(&mut self, wait_for: &dyn Fn(&WaitDue<'_>) -> EnvWait) -> bool {
        let now = consent::rfc3339((self.clock)());
        let changed = self.runtime.record_env_waits(wait_for, &now);
        for run in &changed {
            self.note(run);
        }
        !changed.is_empty()
    }

    /// Appends the prerequisite waits the runs call for ([`Runtime::record_prereq_waits`]), each
    /// since now by the lifecycle's clock, with `goal_of` naming each target. Whether any run got
    /// one.
    pub fn record_prereq_waits(
        &mut self,
        goal_of: &dyn Fn(&str, &bongos_workflow_model::PrereqReport) -> String,
    ) -> bool {
        let now = consent::rfc3339((self.clock)());
        let changed = self.runtime.record_prereq_waits(&|run, _key, report| {
            bongos_workflow_model::PrereqWait::from_report(
                report,
                now.clone(),
                goal_of(run, report),
            )
        });
        for run in &changed {
            self.note(run);
        }
        !changed.is_empty()
    }

    /// Ends `run`'s prerequisite wait at `key` because its target arrived
    /// ([`Runtime::clear_prereq_wait`]): the key resumes told `text`. Refused when there is no
    /// such wait (a second clear finds the first took it).
    pub fn clear_prereq_wait(
        &mut self,
        run: &str,
        key: &NodeKey,
        text: &str,
    ) -> Result<(), Refusal> {
        self.clear_prereq_wait_by(
            run,
            key,
            bongos_workflow_model::PrereqCleared::Reached,
            text,
        )
    }

    /// Records that `run`'s prerequisite at `key` cannot arrive, for `why`
    /// ([`Runtime::record_prereq_cannot_arrive`]); whether it appended. Refused when there is no
    /// such wait.
    pub fn record_prereq_cannot_arrive(
        &mut self,
        run: &str,
        key: &NodeKey,
        why: &bongos_workflow_model::CannotArrive,
    ) -> Result<bool, Refusal> {
        self.entry(run)?;
        let appended = self.runtime.record_prereq_cannot_arrive(run, key, why)?;
        if appended {
            self.note(run);
        }
        Ok(appended)
    }

    /// Ends `run`'s prerequisite wait at `key`, `by` its target arriving or a person
    /// ([`Runtime::clear_prereq_wait_by`]): the key resumes told `text`. Refused when there is
    /// no such wait (a second clear finds the first took it).
    pub fn clear_prereq_wait_by(
        &mut self,
        run: &str,
        key: &NodeKey,
        by: bongos_workflow_model::PrereqCleared,
        text: &str,
    ) -> Result<(), Refusal> {
        self.entry(run)?;
        self.runtime.clear_prereq_wait_by(run, key, by, text)?;
        self.note(run);
        Ok(())
    }

    /// Ends `run`'s environment wait at `key` ([`Runtime::clear_wait`]); with `count`, only
    /// the key's `count`-th wait. Refused when there is no such wait (a second clear finds the
    /// first took it).
    pub fn clear_wait(
        &mut self,
        run: &str,
        key: &WaitKey,
        by: ClearedBy,
        count: Option<u32>,
    ) -> Result<(), Refusal> {
        self.entry(run)?;
        let at = consent::rfc3339((self.clock)());
        self.runtime.clear_wait_at(run, key, by, count, Some(at))?;
        // The wait of a start the preflight refused: the start goes on at its trees, with no
        // second preflight.
        if key.is_none() {
            self.resume_gate(run);
        }
        self.note(run);
        Ok(())
    }

    /// Records a recheck of `run`'s wait at `key`, its `count`-th ([`Runtime::record_recheck`]).
    /// Refused when that wait is no longer open.
    pub fn record_recheck(
        &mut self,
        run: &str,
        key: &WaitKey,
        count: u32,
        ok: bool,
        reading: String,
    ) -> Result<(), Refusal> {
        self.entry(run)?;
        self.runtime
            .record_recheck(run, key, count, ok, reading)
            .map_err(Refusal::from)?;
        self.note(run);
        Ok(())
    }

    /// Records a cleanup run for `run`'s wait at `key` ([`Runtime::record_cleanup`]).
    pub fn record_cleanup(
        &mut self,
        run: &str,
        key: &WaitKey,
        try_n: u32,
        outcome: String,
    ) -> Result<(), Refusal> {
        self.entry(run)?;
        self.runtime
            .record_cleanup(run, key, try_n, outcome)
            .map_err(Refusal::from)?;
        self.note(run);
        Ok(())
    }

    /// Makes `run`'s wait at `key` one only a person clears ([`Runtime::ask_wait`]).
    pub fn ask_wait(&mut self, run: &str, key: &WaitKey, waits_for: String) -> Result<(), Refusal> {
        self.entry(run)?;
        self.runtime
            .ask_wait(run, key, waits_for)
            .map_err(Refusal::from)?;
        self.note(run);
        Ok(())
    }

    /// Records a usage probe in `run`'s log ([`Runtime::record_usage_probe`]).
    pub fn record_usage_probe(
        &mut self,
        run: &str,
        ok: bool,
        cost_usd: f64,
    ) -> Result<(), Refusal> {
        self.entry(run)?;
        self.runtime
            .record_usage_probe(run, ok, cost_usd)
            .map_err(Refusal::from)?;
        self.note(run);
        Ok(())
    }

    /// Answers the question held at `key` of `run` ([`Runtime::answer`]): the key resumes its
    /// session with the answer.
    pub fn answer(
        &mut self,
        run: &str,
        key: &NodeKey,
        answer: &str,
        by: &str,
    ) -> Result<(), Refusal> {
        self.entry(run)?;
        self.runtime.answer(run, key, answer, by)?;
        self.note(run);
        Ok(())
    }

    /// Lets the blocked step `key` of `run` go on ([`Runtime::unblock`]), with an answer that
    /// resumes it as an answered question does.
    pub fn unblock(
        &mut self,
        run: &str,
        key: &NodeKey,
        by: &str,
        answer: Option<&str>,
    ) -> Result<(), Refusal> {
        self.entry(run)?;
        self.runtime.unblock(run, key, by, answer)?;
        self.note(run);
        Ok(())
    }

    /// What `run` waits on a person or the environment for ([`RunState::attention`]).
    pub fn attention(&self, run: &str) -> Option<Attention> {
        self.state(run)?.attention()
    }

    /// The question `run`'s pending sandbox ask puts to a person; `None` when nothing is pending.
    pub fn consent_question(&self, run: &str) -> Option<String> {
        consent::question(&self.state(run)?)
    }

    /// The grant that lets `run`'s programs run without the OS sandbox in this process, if any.
    pub fn consent_grant(&self, run: &str) -> Option<Grant> {
        self.runtime.sandbox_grant(run)
    }

    /// While `on`, a start or restart of a run under `files` (a project's files) is refused: the
    /// project's writer moves to another process, which loads the project's runs from disk, so
    /// a run this process began now would run in both.
    pub fn refuse_starts_under(&mut self, files: &Path, on: bool) {
        self.moving.retain(|dir| dir != files);
        if on {
            self.moving.push(files.to_path_buf());
        }
    }

    /// Refuses a run under `dir` while its project's writer moves.
    fn refuse_moving(&self, dir: &Path) -> Result<(), Refusal> {
        if self.moving.iter().any(|files| dir.starts_with(files)) {
            return Err(Refusal::new(
                RefusalKind::Held,
                "This project's writer is moving to the engine host, so no run starts in it now.",
                "Try again once the move is over.",
            ));
        }
        Ok(())
    }

    pub fn runtime(&self) -> &Runtime<R> {
        &self.runtime
    }

    pub fn runtime_mut(&mut self) -> &mut Runtime<R> {
        &mut self.runtime
    }

    /// Takes the rule for a node's `needs` that a later restart or reload validates with (`None`:
    /// no contributor declares the key).
    pub fn set_needs(&mut self, needs: Option<bongos_workflow_model::NodeKeyRule>) {
        self.needs = needs;
    }

    /// Takes the settings a later start or restart reads (free space, worktree directory).
    pub fn set_settings(&mut self, settings: WorkflowsSettings) {
        self.runtime.set_limits(settings.limits);
        self.runtime.set_env_waits(settings.env_waits);
        self.runtime
            .set_unattended_rules(settings.unattended_rules.clone());
        self.settings = settings;
    }

    /// Takes `work.repositories` (each name with its expanded checkout path), which a later start
    /// or load of a run with no task reads for the declared repository of its tree.
    pub fn set_checkouts(&mut self, checkouts: Vec<(String, PathBuf)>) {
        self.checkouts = checkouts;
    }

    /// The events since the last call, oldest first.
    pub fn take_events(&mut self) -> Vec<WorkflowEvent> {
        std::mem::take(&mut self.events)
    }

    /// The decisions recorded since the last call, in log order.
    pub fn take_new_decisions(&mut self) -> Vec<NewDecision> {
        std::mem::take(&mut self.new_decisions)
    }

    /// One pass of the run loop ([`Runtime::tick`]); whether anything changed. With no app to
    /// freeze in, a fan with a node running a detached built-in stays here.
    pub fn tick(&mut self) -> bool {
        let detached = self.runtime.detached_programs().clone();
        self.tick_with(&mut crate::fan_placement::freeze_without_app(&detached))
    }

    /// [`Self::tick`], freezing a placed fan's built-in nodes with `freeze`
    /// ([`Runtime::tick_with`]).
    pub fn tick_with(&mut self, freeze: &mut crate::fan_placement::Freeze) -> bool {
        let mut changed = self.runtime.tick_with(freeze);
        // A run that ended may free an instance for a queued run of its workflow.
        if self.release_instances() {
            self.runtime.tick_with(freeze);
            changed = true;
        }
        if changed {
            self.note_all();
        }
        changed
    }

    /// Ends the landing of a field of held key `key` of `run` with `receipt`
    /// ([`Runtime::graph_edits_ended`]), then ticks so the run goes on at once, a fan placed in
    /// that tick carrying what `freeze` froze ([`Self::tick_with`]). Whether the key was held.
    pub fn graph_edits_ended(
        &mut self,
        run: &str,
        key: &NodeKey,
        receipt: crate::graph_edits::GraphEditReceipt,
        freeze: &mut crate::fan_placement::Freeze,
    ) -> bool {
        let held = self.runtime.graph_edits_ended(run, key, receipt);
        self.tick_with(freeze);
        self.note_all();
        held
    }

    /// The replayed state of the current attempt of `run`.
    pub fn state(&self, run: &str) -> Option<RunState> {
        self.runtime.state(run)
    }

    pub fn status(&self, run: &str) -> Option<RunStatus> {
        self.state(run).map(|state| RunStatus::of(&state))
    }

    /// The run worktree of the current attempt of `run`.
    pub fn worktree(&self, run: &str) -> Option<&RunWorktree> {
        self.entry(run).ok().map(|entry| &entry.worktree)
    }

    /// The directory of `run`'s record (`<task dir>/runs/<id>`).
    pub fn run_dir(&self, run: &str) -> Option<&Path> {
        self.entry(run).ok().map(|entry| entry.dir.as_path())
    }

    /// The record of `run` as written to `run.toml`.
    pub fn record(&self, run: &str) -> Option<&RunToml> {
        self.entry(run).ok().map(|entry| &entry.record)
    }

    /// The task `run` belongs to.
    pub fn task_of(&self, run: &str) -> Option<&str> {
        self.entry(run).ok().map(|entry| entry.task_id.as_str())
    }

    /// The run and task a detached built-in is adopted for: a project run's task id is empty, so
    /// its subject has no task, as does a run this does not know.
    pub(crate) fn node_subject(&self, run: &str) -> crate::builtin_nodes::NodeSubject {
        crate::builtin_nodes::NodeSubject {
            run: run.to_string(),
            task: self
                .task_of(run)
                .filter(|task| !task.is_empty())
                .map(str::to_string),
        }
    }

    /// What a project run works on and where; `None` for a task run, or a run it does not know.
    pub fn project_run(&self, run: &str) -> Option<ProjectRunFacts> {
        let entry = self.entry(run).ok()?;
        let bongos_workflow_model::record::RunSubject::Project { id } = &entry.record.subject
        else {
            return None;
        };
        let (repo, base) = match &entry.record.tree {
            Some(RunTreeRecord::Repository { repo, base, .. }) => {
                (Some(repo.clone()), Some(base.clone()))
            }
            _ => (None, None),
        };
        let path = match &entry.record.tree {
            Some(RunTreeRecord::Work) => None,
            _ => Some(entry.worktree.path.clone()).filter(|path| !path.as_os_str().is_empty()),
        };
        Some(ProjectRunFacts {
            project: id.clone(),
            path,
            repo,
            base,
        })
    }

    /// The active run of `task_id`, if any.
    pub fn active_run_id(&self, task_id: &str) -> Option<RunId> {
        self.runs
            .iter()
            .filter(|entry| entry.task_id == task_id)
            .find(|entry| self.status(&entry.id).is_some_and(RunStatus::is_active))
            .map(|entry| entry.id.clone())
    }

    /// Every run, active or finished, in start order.
    pub fn all_runs(&self) -> Vec<RunId> {
        self.runs.iter().map(|entry| entry.id.clone()).collect()
    }

    /// Every active run, in start order.
    pub fn active_runs(&self) -> Vec<RunId> {
        self.runs
            .iter()
            .filter(|entry| self.status(&entry.id).is_some_and(RunStatus::is_active))
            .map(|entry| entry.id.clone())
            .collect()
    }

    /// Whether `run` is a test-mode run, by its record (a run this process drives, or one it
    /// shows for another); `false` for a run it does not know.
    pub fn is_test_run(&self, run: &str) -> bool {
        self.record(run)
            .or_else(|| self.shown_record(run))
            .is_some_and(RunToml::is_test_mode)
    }

    /// The active runs a lane may see, pick or count, in start order: every active run but a
    /// test-mode one, which no lane ever picks up.
    pub fn lane_runs(&self) -> Vec<RunId> {
        self.active_runs()
            .into_iter()
            .filter(|run| !self.is_test_run(run))
            .collect()
    }

    /// Every run that moves on by itself (see [`RunStatus::progresses_alone`]), in start order.
    pub fn progressing_runs(&self) -> Vec<RunId> {
        self.runs
            .iter()
            .filter(|entry| {
                self.status(&entry.id)
                    .is_some_and(RunStatus::progresses_alone)
            })
            .map(|entry| entry.id.clone())
            .collect()
    }

    /// The active run of `task_id` as the `workflows` live-modes source reports it.
    pub fn active_run(&self, task_id: &str) -> Option<ActiveRun> {
        let id = self.active_run_id(task_id)?;
        let state = self.state(&id)?;
        let entry = self.entry(&id).ok()?;
        let past_runs = self
            .runs
            .iter()
            .filter(|other| other.task_id == task_id && other.id != id)
            .count();
        Some(ActiveRun {
            workflow: entry.record.workflow.clone(),
            status: RunStatus::of(&state).label().to_string(),
            step: step_names(&state),
            past_runs,
        })
    }

    /// The open gates of `run`.
    pub fn open_gates(&self, run: &str) -> Vec<NodeKey> {
        self.state(run)
            .map(|state| state.open_gates.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// The open start gates of built-ins in `run`, the gates `workflow: cancel gate` cancels.
    pub fn start_gates(&self, run: &str) -> Vec<NodeKey> {
        self.state(run)
            .map(|state| {
                state
                    .person_only_gates
                    .iter()
                    .filter(|key| state.open_gates.contains_key(*key))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The task checkout `run` was started from (its worktree and branch).
    pub fn task_checkout(&self, run: &str) -> Option<&TaskCheckout> {
        self.entry(run).ok().map(|entry| &entry.task)
    }

    /// The directory of the current attempt of `run`.
    pub fn current_attempt_dir(&self, run: &str) -> Option<PathBuf> {
        self.entry(run).ok().map(RunEntry::attempt_dir)
    }

    /// Every run shown in the views, in start order: the runs this process drives, then those it
    /// reads for another process ([`Self::observe_runs`]).
    pub fn shown_runs(&self) -> Vec<RunId> {
        self.runs
            .iter()
            .chain(self.observed.iter().map(|observed| &observed.entry))
            .map(|entry| entry.id.clone())
            .collect()
    }

    /// Every active run of [`Self::shown_runs`], in that order.
    pub fn shown_active_runs(&self) -> Vec<RunId> {
        self.shown_runs()
            .into_iter()
            .filter(|run| {
                self.shown_state(run)
                    .is_some_and(|state| RunStatus::of(&state).is_active())
            })
            .collect()
    }

    /// Whether `run` is one another process drives, shown here from its records.
    pub fn is_observed(&self, run: &str) -> bool {
        self.observed_run(run).is_some()
    }

    /// [`Self::state`] of a shown run: for one another process drives, its log as last read.
    pub fn shown_state(&self, run: &str) -> Option<RunState> {
        self.state(run).or_else(|| {
            self.observed_run(run)
                .map(|observed| observed.state.clone())
        })
    }

    /// The branches of a shown run's placed fans (see [`crate::runs_panel::branch_jobs`]), with no
    /// links: for a run another process drives, from its log as last read.
    pub fn shown_branches(&self, run: &str) -> Vec<crate::runs_panel::BranchJob> {
        match self.runtime.events(run) {
            Some(events) => crate::runs_panel::branch_jobs(events, &|_, _| None),
            None => self
                .observed_run(run)
                .map(|observed| observed.branches.clone())
                .unwrap_or_default(),
        }
    }

    /// The definition a shown run runs on.
    pub fn shown_definition(&self, run: &str) -> Option<&Definition> {
        self.runtime
            .definition(run)
            .or_else(|| self.observed_run(run).map(|observed| &observed.definition))
    }

    /// [`Self::record`] of a shown run.
    pub fn shown_record(&self, run: &str) -> Option<&RunToml> {
        self.shown_entry(run).map(|entry| &entry.record)
    }

    /// [`Self::task_of`] of a shown run.
    pub fn shown_task_of(&self, run: &str) -> Option<&str> {
        self.shown_entry(run).map(|entry| entry.task_id.as_str())
    }

    /// [`Self::task_checkout`] of a shown run.
    pub fn shown_task_checkout(&self, run: &str) -> Option<&TaskCheckout> {
        self.shown_entry(run).map(|entry| &entry.task)
    }

    /// [`Self::worktree`] of a shown run.
    pub fn shown_worktree(&self, run: &str) -> Option<&RunWorktree> {
        self.shown_entry(run).map(|entry| &entry.worktree)
    }

    /// [`Self::current_attempt_dir`] of a shown run.
    pub fn shown_attempt_dir(&self, run: &str) -> Option<PathBuf> {
        self.shown_entry(run).map(RunEntry::attempt_dir)
    }

    fn observed_run(&self, run: &str) -> Option<&ObservedRun> {
        self.observed
            .iter()
            .find(|observed| observed.entry.id == run)
    }

    /// The entry of a run this process drives, else of one it shows for another process.
    fn shown_entry(&self, run: &str) -> Option<&RunEntry> {
        match self.runs.iter().find(|entry| entry.id == run) {
            Some(entry) => Some(entry),
            None => self.observed_run(run).map(|observed| &observed.entry),
        }
    }

    /// Reads the runs of every task under `under` (the files folders of the projects whose writer
    /// another process holds) from their records, to be shown and never driven: no log is opened
    /// for writing or repaired, no process is touched, no lock is taken, and no event is raised
    /// for them, so nothing is written for them either. A run whose `run.toml`, current log and
    /// `cleared` marker look as when last read is kept as it was; any other is read again. A
    /// cleared run, a run this process drives and a run that cannot be read are left out. With
    /// `under` empty every observed run is dropped. Whether what is shown changed.
    pub fn observe_runs(&mut self, tree: &WorkTree, under: &[PathBuf]) -> bool {
        // `observed` is in id order, as it is left below.
        let before: Vec<(RunId, RunState, RunToml)> = self
            .observed
            .iter()
            .map(|observed| {
                (
                    observed.entry.id.clone(),
                    observed.state.clone(),
                    observed.entry.record.clone(),
                )
            })
            .collect();
        let mut previous: BTreeMap<PathBuf, ObservedRun> = std::mem::take(&mut self.observed)
            .into_iter()
            .map(|observed| (observed.entry.dir.clone(), observed))
            .collect();
        let mut observed: Vec<ObservedRun> = Vec::new();
        let mut seen: BTreeSet<RunId> = BTreeSet::new();
        for task in tree.tasks() {
            if !under.iter().any(|files| task.dir.starts_with(files)) {
                continue;
            }
            let runs = bongos_work_model::layout::runs_dir(&task.dir);
            let Ok(listing) = fs::read_dir(&runs) else {
                continue;
            };
            let mut dirs: Vec<PathBuf> = listing
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .collect();
            dirs.sort();
            let project = task.id().and_then(|id| project_of(tree, id));
            for dir in dirs {
                let kept = previous.remove(&dir).filter(|known| {
                    let events = known.entry.attempt_dir().join(crate::runtime::EVENTS_FILE);
                    run_stamps(&dir, &events) == known.stamps
                });
                let run = match kept {
                    Some(known) => known,
                    None => {
                        // Stamped before the read, and the log with the length that was read, so
                        // a write while reading makes the stamps differ and the run is read again.
                        let record_stamp = file_stamp(&dir.join(RUN_FILE));
                        let cleared_stamp = file_stamp(&dir.join(CLEARED_FILE));
                        match self.read_run_state(tree, task, project.clone(), &dir) {
                            Ok(Some((entry, spec, log))) => {
                                let events = spec.attempt_dir.join(crate::runtime::EVENTS_FILE);
                                let log_stamp =
                                    file_stamp(&events).map(|(time, _)| (time, log.len));
                                ObservedRun {
                                    stamps: [record_stamp, log_stamp, cleared_stamp],
                                    entry,
                                    definition: spec.definition,
                                    state: log.state,
                                    branches: log.branches,
                                }
                            }
                            Ok(None) => continue,
                            Err(reason) => {
                                log::debug!("workflows: not showing {}: {reason}", dir.display());
                                continue;
                            }
                        }
                    }
                };
                // A cleared run reads as `Ok(None)` above: its marker changes its stamps.
                if self.runs.iter().any(|entry| entry.id == run.entry.id)
                    || !seen.insert(run.entry.id.clone())
                {
                    continue;
                }
                observed.push(run);
            }
        }
        // Run ids are UUID v7, so their order is the order the runs were created in.
        observed.sort_by(|a, b| a.entry.id.cmp(&b.entry.id));
        let changed = before.len() != observed.len()
            || before
                .iter()
                .zip(&observed)
                .any(|((id, state, record), now)| {
                    *id != now.entry.id || *state != now.state || *record != now.entry.record
                });
        self.observed = observed;
        changed
    }

    /// What the runner is given for `run`'s current attempt.
    pub fn binding(&self, run: &str) -> Option<RunBinding> {
        self.entry(run).ok().map(RunEntry::binding)
    }

    /// What the success end of `run` does when it is a run with no task; `None` for a task run.
    pub fn project_end(&self, run: &str) -> Option<ProjectEnd> {
        let entry = self.entry(run).ok()?;
        if !matches!(entry.record.subject, RunSubject::Project { .. }) {
            return None;
        }
        let merge_into = match &entry.record.tree {
            Some(RunTreeRecord::Repository { merge_into, .. }) => merge_into.clone(),
            _ => None,
        };
        let state = self.runtime.state(run)?;
        let documents = self.runtime.definition(run).and_then(|definition| {
            use crate::outcomes::{self, ProjectDocument, ProjectDocuments, RunOutcome};
            let files_dir = entry.dir.parent()?.parent()?.to_path_buf();
            let documents = outcomes::collect(definition, &state)
                .into_iter()
                .filter_map(|reported| match reported.outcome {
                    RunOutcome::Document { path } => Some(ProjectDocument {
                        root: outcomes::source_root(&entry.worktree, &reported.key, &path),
                        key: reported.key,
                        path,
                    }),
                    _ => None,
                })
                .collect();
            let limits = self.runtime.run_limits(run);
            Some(ProjectDocuments {
                files_dir,
                run_id: entry.id.clone(),
                documents,
                promised: outcomes::promised(definition, &state, &limits)
                    .contains(&bongos_workflow_model::definition::Outcome::Document),
                marker: entry.attempt_dir().join(crate::engine::DELIVERED_FILE),
            })
        });
        Some(ProjectEnd {
            documents,
            merge: merge_into.map(|merge_into| ProjectMergeRequest {
                run_tree: entry.worktree.path.clone(),
                run_git_dir: entry.worktree.git_dir.clone(),
                run_branch: entry.worktree.branch.clone(),
                merge_into,
                run_id: entry.id.clone(),
                workflow: entry.record.workflow.clone(),
            }),
            merged: state
                .merged
                .iter()
                .any(|merged| merged.join == crate::task_link::MERGE_GATE),
        })
    }

    /// The runs held at a succeeded end for the engine since the last call
    /// ([`Runtime::take_settling`]).
    pub fn take_settling(&mut self) -> Vec<RunId> {
        self.runtime.take_settling()
    }

    /// Ends or holds a run taken with [`Lifecycle::take_settling`].
    pub fn settle(&mut self, run: &str, settlement: Settlement) -> Result<(), Refusal> {
        self.settle_noted(run, settlement, None)
    }

    /// [`Self::settle`], with `note` on the run's `Ended` ([`Runtime::settle_noted`]).
    pub fn settle_noted(
        &mut self,
        run: &str,
        settlement: Settlement,
        note: Option<String>,
    ) -> Result<(), Refusal> {
        self.entry(run)?;
        self.runtime
            .settle_noted(run, settlement, note)
            .map_err(Refusal::from)?;
        self.note(run);
        Ok(())
    }

    /// Holds `run`, taken with [`Lifecycle::take_settling`], at its end while its staged graph
    /// edits land ([`Runtime::begin_ending`]): it shows Waiting on you until it is settled.
    pub fn begin_ending(&mut self, run: &str) -> Result<(), Refusal> {
        self.entry(run)?;
        self.runtime.begin_ending(run).map_err(Refusal::from)?;
        self.note(run);
        Ok(())
    }

    /// Records a marker of the verification of `run`'s success end
    /// ([`Runtime::record_end_marker`]).
    pub fn record_end_marker(
        &mut self,
        run: &str,
        event: bongos_workflow_model::Event,
    ) -> Result<(), Refusal> {
        self.entry(run)?;
        self.runtime
            .record_end_marker(run, event)
            .map_err(Refusal::from)?;
        self.note(run);
        Ok(())
    }

    /// Records what the judge of `run`'s success end said ([`Runtime::record_judged`]).
    pub fn record_judged(
        &mut self,
        run: &str,
        verdict: bongos_workflow_model::JudgeVerdict,
        why: String,
    ) -> Result<(), Refusal> {
        self.entry(run)?;
        self.runtime
            .record_judged(run, verdict, why)
            .map_err(Refusal::from)?;
        self.note(run);
        Ok(())
    }

    /// Records what `run`'s attempt started from ([`Runtime::record_start_fingerprint`]).
    pub fn record_start_fingerprint(&mut self, run: &str, digest: String) -> Result<bool, Refusal> {
        self.entry(run)?;
        self.runtime
            .record_start_fingerprint(run, digest)
            .map_err(Refusal::from)
    }

    /// Asks for a verification process of `run` ([`Runtime::request_process`]).
    pub fn request_process(
        &mut self,
        run: &str,
        request: crate::runtime::ProcessRequest,
    ) -> Result<
        futures::channel::oneshot::Receiver<
            Result<crate::runtime::ProcessOutput, bongos_workflow_model::Failure>,
        >,
        Refusal,
    > {
        self.entry(run)?;
        self.runtime
            .request_process(run, request)
            .map_err(Refusal::from)
    }

    /// Records the change the run-end graph edits of `run` were made into
    /// ([`Runtime::record_ending`]).
    pub fn record_ending(&mut self, run: &str, change_id: &str) -> Result<(), Refusal> {
        self.entry(run)?;
        self.runtime
            .record_ending(run, change_id)
            .map_err(Refusal::from)
    }

    /// Records the engine's final merge of `run` ([`Runtime::record_merge`]).
    pub fn record_merge(&mut self, run: &str, join: &str, sha: String) -> Result<(), Refusal> {
        self.entry(run)?;
        self.runtime
            .record_merge(run, join, sha)
            .map_err(Refusal::from)
    }

    /// Settles a run with no task as [`project_settlement`] decided: its merge is recorded first,
    /// so a later settlement never merges again; a merge that cannot be recorded fails the run.
    pub fn settle_project(&mut self, run: &str, settled: ProjectSettled) -> Result<(), Refusal> {
        let mut settlement = settled.settlement;
        if let Some(head) = settled.merged_head
            && let Err(refusal) = self.record_merge(run, crate::task_link::MERGE_GATE, head)
        {
            settlement = Settlement::Fail(bongos_workflow_model::Failure::new(
                bongos_workflow_model::FailureReason::WorktreeUnavailable,
                None,
                refusal.to_string(),
            ));
        }
        self.settle(run, settlement)
    }

    /// Starts a run on the task and todo of `request`. A request whose own fields cannot be
    /// honored (a lane tree, a snapshot or repository tree for a task, lane directories with no
    /// lane, a taken or malformed run id, a definition commit the
    /// layers were not read from) is refused first, and a project subject goes to
    /// [`Self::start_project`], and a group run on a branch group's own branch with no todo named
    /// ([`group_run_tree`]) to [`Self::start_group`]. Then refused, in this order: a group, no open
    /// todo, an active run, an unknown workflow, a definition with errors, a missing required
    /// input, an agent CLI that cannot run, a missing interpreter, an allowed MCP server not
    /// installed, the workflow at its `instances` in the project (a hand start that asks to queue
    /// is let through and waits Queued until a run of the workflow ends), too little free space,
    /// no task worktree. Nothing is written before every check
    /// passed but the last two, which the worktree creation makes.
    pub fn start(
        &mut self,
        request: StartRequest,
        dirs: &LayerDirs,
        context: &StartContext<'_>,
    ) -> Result<RunId, Refusal> {
        self.check_request(&request, context)?;
        let (task_id, todo_index) = match &request.subject {
            StartSubject::Task { id, todo_index } => (id.clone(), *todo_index),
            StartSubject::Project { id } => {
                let id = id.clone();
                return self.start_project(request, &id, dirs, context);
            }
        };
        let tree = context.tree;
        let task = tree.task_by_id(&task_id).ok_or_else(|| {
            Refusal::new(
                RefusalKind::UnknownTask,
                format!("No task {task_id} is loaded."),
                "Pick a task in the Work view.",
            )
        })?;
        self.refuse_moving(&task.dir)?;
        if todo_index.is_none()
            && let Some((repo, group_branch)) = group_run_tree(&request, tree)
        {
            return self.start_group(request, task, repo, group_branch, dirs, context);
        }
        if derive::shape(task, tree) == Shape::Group {
            return Err(Refusal::new(
                RefusalKind::Group,
                "Groups have no todos.",
                "Pick a leaf, or use `task: run`.",
            ));
        }
        let (todo_index, todo) = open_todo(task, todo_index).ok_or_else(|| {
            Refusal::new(
                RefusalKind::NoOpenTodo,
                "This task has no open todo for a workflow to complete.",
                "Add one (todo: add), or reopen one.",
            )
        })?;
        let reported = context.active_run.clone();
        if let Some(refusal) = self.active_refusal(&task_id, reported) {
            return Err(refusal);
        }
        let name = request
            .workflow
            .clone()
            .or_else(|| todo.workflow.clone())
            .ok_or_else(|| {
                Refusal::new(
                    RefusalKind::UnknownWorkflow,
                    format!("The todo '{}' names no workflow.", todo.name),
                    "Set its `workflow`, or name one when starting.",
                )
            })?;
        let (resolved, mut definition) = load_definition(
            dirs,
            &name,
            context.checks.validation(),
            Some(context.checks),
        )?;
        self.apply_start_overrides(&mut definition, &request)?;
        refuse_dispatcher(&name, &definition)?;
        if is_rebalancer(&definition) {
            return Err(Refusal::new(
                RefusalKind::BadRequest,
                "the rebalancer runs on a project, not a task: use graph: rebalance",
                "",
            ));
        }
        let inputs = start_inputs(
            &name,
            &definition,
            Some(task),
            tree,
            Some(todo_index),
            &request.overrides,
            context.checks.merge_method(tree, &task_id).as_deref(),
        )?;
        check_machine(&definition, context.checks)?;
        let project = project_of(tree, &task_id);
        let held_back = self.check_instances(&name, &definition, project.as_deref(), &request)?;

        let file = task.file.as_ref().ok_or_else(|| {
            Refusal::new(
                RefusalKind::NoTaskWorktree,
                "This task has no worktree.",
                "Start the task first (task: start).",
            )
        })?;
        let repositories = bongos_graph_model::repos::task_repositories(file);
        crate::repo_trees::check_worktree_variables(&repositories)?;
        crate::merge_repos::check_definition(&definition, &repositories).map_err(|message| {
            Refusal::new(
                RefusalKind::Invalid,
                format!("The workflow {name} cannot merge this task: {message}."),
                "Name only the task's repositories in the merge node's with.repos.",
            )
        })?;
        let checkout = TaskCheckout::from_task(task.slug.clone(), file);
        let gate = self.gates(&request, &definition);
        let deferred = gate.then(|| DeferredTrees::Task {
            checkout: checkout.clone(),
            primary_repo: bongos_graph_model::repos::task_repositories(file)
                .into_iter()
                .next()
                .unwrap_or_default(),
            repos: context.repos.clone(),
        });
        if gate && !request.seed_files.is_empty() {
            return Err(seed_gate_refusal());
        }
        let id = request.run_id.clone().unwrap_or_else(new_id);
        let (worktree, tree_record) = match &request.tree {
            RunTree::Lane {
                path, common_dir, ..
            } => {
                let worktree = self.lane_worktree(&checkout, &id, path, common_dir.as_deref())?;
                let record = RunTreeRecord::Lane {
                    path: worktree.path.clone(),
                    run_dir: worktree.run_dir.clone(),
                };
                (worktree, Some(record))
            }
            _ => {
                check_repo_sources(&context.repos)?;
                if gate {
                    (RunWorktree::pending(), None)
                } else {
                    (self.create_worktree(&checkout, &id, 1)?, None)
                }
            }
        };
        write_seed_files(&request.seed_files, &worktree.path)?;
        let primary_repo = bongos_graph_model::repos::task_repositories(file)
            .into_iter()
            .next()
            .unwrap_or_default();
        let trees = match &request.tree {
            RunTree::Lane { .. } => lane_repo_trees(&request.trees, &worktree)?,
            _ if gate => Vec::new(),
            _ => {
                self.fresh_repo_trees(&checkout, &id, 1, &primary_repo, &worktree, &context.repos)?
            }
        };
        let dir = task.dir.join(RUNS_DIR).join(&id);
        let created = now().to_string();
        let record = RunToml {
            schema: RUN_SCHEMA,
            id: id.clone(),
            workflow: name,
            layer: resolved.layer.label().to_string(),
            subject: RunSubject::Task {
                id: task_id.clone(),
            },
            task_id: task_id.clone(),
            created: created.clone(),
            started_by: request.started_by,
            parent: request.parent.clone(),
            lane: request.lane.clone(),
            unattended: request.unattended,
            origin: request.origin.clone(),
            tree: tree_record,
            // A task of a new-format project keeps its `task.toml` under the definitions, the
            // path its agents are told.
            definitions: task.definition.as_ref().and(context.definitions.clone()),
            env: request.env.clone(),
            lane_dirs: request.lane_dirs,
            todo: Some(TodoRef {
                index: todo_index,
                name: todo.name.clone(),
            }),
            repos: context.repos.clone(),
            inputs: inputs
                .into_iter()
                .map(|input| RecordedInput {
                    name: input.name,
                    source: input.source,
                    value: input.value,
                })
                .collect(),
            attempts: Vec::new(),
            test_mode: request.test_mode,
            pass_limits: request.pass_limits.clone(),
            node_tiers: request.node_tiers.clone(),
        };
        let mut setup = setup_of(&record, tree, &task.dir, &self.checkouts);
        setup.trees = trees;
        let mut entry = RunEntry {
            id: id.clone(),
            task_id,
            project,
            task: checkout,
            dir,
            record,
            worktree,
            rev: 0,
            setup,
        };
        let commit = context
            .definition_commit
            .clone()
            .filter(|_| resolved.layer == Layer::Project);
        self.begin_attempt(
            &mut entry,
            1,
            &resolved.dir,
            definition,
            created,
            commit,
            request.start_at.as_deref(),
        )?;
        self.hold_for_start(&id, held_back, gate, deferred);
        self.runs.push(entry);
        self.note(&id);
        Ok(id)
    }

    /// A group run: a task run on the branch-owning group `task` in a fresh tree of the checkout
    /// `repo`, cut from `group_branch` as the remote has it ([`group_run_tree`]). The workflow comes
    /// from the request (a group has no todos), its inputs read no todo, and it must give the run
    /// back with a `group-give-back` node, which is its merge node. Then the same refusals as
    /// [`Self::start`] in the same order (an active run, the definition, its inputs, the machine,
    /// `instances`), and the tree ([`RunWorktrees::group_run`]), made at once even when the
    /// start waits on its preflight. The record names the repository and the group branch as its
    /// base and no todo, so its end completes none.
    fn start_group(
        &mut self,
        request: StartRequest,
        task: &Task,
        repo: PathBuf,
        group_branch: String,
        dirs: &LayerDirs,
        context: &StartContext<'_>,
    ) -> Result<RunId, Refusal> {
        let tree = context.tree;
        let task_id = task.id().unwrap_or_default().to_string();
        if let Some(refusal) = self.active_refusal(&task_id, context.active_run.clone()) {
            return Err(refusal);
        }
        let name = request.workflow.clone().ok_or_else(|| {
            Refusal::new(
                RefusalKind::UnknownWorkflow,
                "A group run has no todo to name its workflow.",
                "Name the workflow when starting.",
            )
        })?;
        let (resolved, mut definition) = load_definition(
            dirs,
            &name,
            context.checks.validation(),
            Some(context.checks),
        )?;
        self.apply_start_overrides(&mut definition, &request)?;
        refuse_dispatcher(&name, &definition)?;
        if is_rebalancer(&definition) {
            return Err(Refusal::new(
                RefusalKind::BadRequest,
                "the rebalancer runs on a project, not a task: use graph: rebalance",
                "",
            ));
        }
        if !crate::task_link::has_group_give_back(&definition) {
            return Err(Refusal::new(
                RefusalKind::Invalid,
                "a group workflow must end with group-give-back",
                "Add a `use = \"group-give-back\"` node before the workflow's success end.",
            ));
        }
        let inputs = start_inputs(
            &name,
            &definition,
            Some(task),
            tree,
            None,
            &request.overrides,
            context.checks.merge_method(tree, &task_id).as_deref(),
        )?;
        check_machine(&definition, context.checks)?;
        let project = project_of(tree, &task_id);
        let held_back = self.check_instances(&name, &definition, project.as_deref(), &request)?;

        let checkout = TaskCheckout {
            slug: task.slug.clone(),
            worktree: Some(repo.clone()),
            branch: Some(group_branch.clone()),
        };
        let gate = self.gates(&request, &definition);
        let id = request.run_id.clone().unwrap_or_else(new_id);
        let worktree = self
            .worktrees
            .group_run(&repo, &task.slug, &group_branch, &id, 1, &self.settings)
            .map_err(|error| group_tree_refusal(&group_branch, error))?;
        if let Err(refusal) = write_seed_files(&request.seed_files, &worktree.path) {
            if let Err(error) = self.worktrees.discard(
                &TaskCheckout {
                    slug: task.slug.clone(),
                    worktree: Some(repo.clone()),
                    branch: Some(group_branch.clone()),
                },
                &worktree,
            ) {
                log::warn!(
                    "removing the run worktree {} of a refused group run: {error}",
                    worktree.path.display()
                );
            }
            return Err(refusal);
        }
        let dir = task.dir.join(RUNS_DIR).join(&id);
        let created = now().to_string();
        let record = RunToml {
            schema: RUN_SCHEMA,
            id: id.clone(),
            workflow: name,
            layer: resolved.layer.label().to_string(),
            subject: RunSubject::Task {
                id: task_id.clone(),
            },
            task_id: task_id.clone(),
            created: created.clone(),
            started_by: request.started_by,
            parent: request.parent.clone(),
            lane: request.lane.clone(),
            unattended: request.unattended,
            origin: request.origin.clone(),
            tree: Some(RunTreeRecord::Repository {
                repo,
                base: group_branch,
                merge_into: None,
            }),
            definitions: task.definition.as_ref().and(context.definitions.clone()),
            env: request.env.clone(),
            lane_dirs: request.lane_dirs,
            todo: None,
            repos: Vec::new(),
            inputs: inputs
                .into_iter()
                .map(|input| RecordedInput {
                    name: input.name,
                    source: input.source,
                    value: input.value,
                })
                .collect(),
            attempts: Vec::new(),
            test_mode: request.test_mode,
            pass_limits: request.pass_limits.clone(),
            node_tiers: request.node_tiers.clone(),
        };
        let setup = setup_of(&record, tree, &task.dir, &self.checkouts);
        let mut entry = RunEntry {
            id: id.clone(),
            task_id,
            project,
            task: checkout,
            dir,
            record,
            worktree,
            rev: 0,
            setup,
        };
        let commit = context
            .definition_commit
            .clone()
            .filter(|_| resolved.layer == Layer::Project);
        if let Err(refusal) = self.begin_attempt(
            &mut entry,
            1,
            &resolved.dir,
            definition,
            created,
            commit,
            request.start_at.as_deref(),
        ) {
            if let Err(error) = self.worktrees.discard(&entry.task, &entry.worktree) {
                log::warn!(
                    "removing the run worktree {} of a refused group run: {error}",
                    entry.worktree.path.display()
                );
            }
            return Err(refusal);
        }
        // The tree is made already: a preflight that holds the start has nothing left to make.
        self.hold_for_start(&id, held_back, gate, None);
        self.runs.push(entry);
        self.note(&id);
        Ok(id)
    }

    /// Whether the start of `request` of `definition` waits for its start preflight: gating is on
    /// and the run is none of another source's (a lane's, a trigger's, a landing check's, the
    /// dispatcher's), which that source checks itself.
    fn gates(&self, request: &StartRequest, definition: &Definition) -> bool {
        self.gating
            && !definition.dispatcher
            && !matches!(request.tree, RunTree::Lane { .. })
            && !matches!(
                request.started_by,
                StartedBy::Lane | StartedBy::Trigger | StartedBy::Landing
            )
    }

    /// Holds a new run `id` back: for its instance slot when `held_back`, and for its start
    /// preflight when `gate`.
    fn hold_for_start(
        &mut self,
        id: &str,
        held_back: bool,
        gate: bool,
        trees: Option<DeferredTrees>,
    ) {
        if held_back || gate {
            self.runtime.hold_back(id);
        }
        if gate {
            self.gated
                .insert(id.to_string(), Gated { held_back, trees });
        }
    }

    /// Makes start preflights hold the starts that are checked from now on.
    pub fn set_gating(&mut self, gating: bool) {
        self.gating = gating;
    }

    /// The project slug and the record of run `id` while it waits for its start preflight.
    pub fn gate_subject(&self, run: &str) -> Option<(String, RunToml)> {
        if !self.gated.contains_key(run) {
            return None;
        }
        let entry = self.entry(run).ok()?;
        Some((entry.project.clone()?, entry.record.clone()))
    }

    /// Whether run `id` waits for its start preflight.
    pub fn is_gated(&self, run: &str) -> bool {
        self.gated.contains_key(run)
    }

    /// The start preflight of `run` passed: makes the trees the start left, then lets the run
    /// start. A tree that cannot be made refuses the start instead.
    pub fn release_gate(&mut self, run: &str) {
        let Some(gated) = self.gated.remove(run) else {
            return;
        };
        // A run cancelled while its preflight ran gets no tree and never starts.
        if !self.status(run).is_some_and(RunStatus::is_active) {
            return;
        }
        if let Some(trees) = gated.trees
            && let Err(refusal) = self.make_deferred(run, trees)
        {
            self.refuse_start_of(
                run,
                bongos_workflow_model::FailureReason::WorktreeUnavailable,
                refusal.message,
            );
            return;
        }
        if !gated.held_back {
            self.runtime.let_start(run);
        }
        self.note(run);
    }

    /// The start preflight of `run` refused it with `detail`: the run ends failed with `reason`
    /// and is cancelled, so it never counts as active and no tree, branch or process is made.
    pub fn refuse_gate(
        &mut self,
        run: &str,
        reason: bongos_workflow_model::FailureReason,
        detail: String,
    ) {
        // A run no longer gated (cancelled or restarted meanwhile) is left alone.
        if self.gated.remove(run).is_none() {
            return;
        }
        self.refuse_start_of(run, reason, detail);
    }

    /// The start preflight of `run` refused it with `failure`, and the run waits on the
    /// environment instead of ending: the trees its start left are written to its log, then a
    /// wait of the whole run (action `Ask`, since now by the lifecycle's clock). It stays held
    /// with no tree, worktree, pool, session or run slot until [`Self::clear_wait`] of the `None`
    /// key makes its trees ([`Self::release_gate`]); the preflight is not asked again. Whether
    /// the run waits now: `false` for a run no longer gated (cancelled meanwhile), and for one
    /// whose wait could not be written, which ends as [`Self::refuse_gate`] ends it.
    pub fn wait_gate(&mut self, run: &str, failure: Failure) -> bool {
        let Some(gated) = self.gated.get(run) else {
            return false;
        };
        if !self.status(run).is_some_and(RunStatus::is_active) {
            self.gated.remove(run);
            return false;
        }
        let trees = DeferredTrees::to_record(gated.trees.as_ref());
        let wait = bongos_workflow_model::EnvWait::for_failure(
            &failure,
            WaitAction::Ask,
            consent::rfc3339((self.clock)()),
        );
        if let Err(error) = self.runtime.wait_start(run, trees, wait) {
            log::warn!("workflows: run {run} could not wait on the environment: {error}");
            self.gated.remove(run);
            self.refuse_start_of(run, failure.reason, failure.detail);
            return false;
        }
        log::info!("workflows: run {run} waits on the environment at its start: {failure}");
        self.note(run);
        true
    }

    /// The problems of the wait of the whole run `run` holds while its start waits on the
    /// environment ([`Self::wait_gate`]); `None` for any other run.
    pub fn start_wait(&self, run: &str) -> Option<String> {
        if !self.gated.contains_key(run) {
            return None;
        }
        self.state(run)?
            .env_waits
            .get(&None)
            .map(|wait| wait.waits_for.clone())
    }

    /// The wait of the whole run `run` held at its start is over (cleared or resumed): its
    /// trees are made now and it starts as a run whose preflight passed. The run is held back
    /// meanwhile, so nothing of it starts before its trees are there.
    fn resume_gate(&mut self, run: &str) {
        if !self.gated.contains_key(run) {
            return;
        }
        self.runtime.hold_back(run);
        // A run that has not begun waits for its workflow's instance limit like a new start.
        let limited = self.limited_before_begun(run);
        if let Some(gated) = self.gated.get_mut(run) {
            gated.held_back |= limited;
        }
        self.release_gate(run);
        self.release_instances();
    }

    fn refuse_start_of(
        &mut self,
        run: &str,
        reason: bongos_workflow_model::FailureReason,
        detail: String,
    ) {
        // A run cancelled while its preflight ran has ended already.
        if !self.status(run).is_some_and(RunStatus::is_active) {
            return;
        }
        let failure = bongos_workflow_model::Failure::new(reason, None, detail);
        if let Err(error) = self.runtime.refuse_start(run, failure) {
            log::warn!("workflows: could not refuse the start of run {run}: {error}");
        }
        self.note(run);
    }

    /// Makes the trees a gated start of `run` left and records them on its first attempt. A
    /// refusal removes every tree made for it, so nothing is left behind.
    fn make_deferred(&mut self, run: &str, trees: DeferredTrees) -> Result<(), Refusal> {
        let mut made = Vec::new();
        let result = self
            .deferred_trees(run, trees, &mut made)
            .and_then(|(worktree, repo_trees)| self.record_deferred(run, worktree, repo_trees));
        if result.is_err() {
            for (task, tree) in made.iter().rev() {
                if let Err(error) = self.worktrees.discard(task, tree) {
                    log::warn!(
                        "removing the run worktree {} of a refused start: {error}",
                        tree.path.display()
                    );
                }
            }
        }
        result
    }

    /// The trees of [`Self::make_deferred`]; each one made is pushed to `made` with the checkout
    /// it was made from.
    fn deferred_trees(
        &mut self,
        run: &str,
        trees: DeferredTrees,
        made: &mut Vec<(TaskCheckout, RunWorktree)>,
    ) -> Result<(RunWorktree, Vec<RepoTree>), Refusal> {
        match trees {
            DeferredTrees::Task {
                checkout,
                primary_repo,
                repos,
            } => {
                let worktree = self.create_worktree(&checkout, run, 1)?;
                made.push((checkout.clone(), worktree.clone()));
                if repos.is_empty() {
                    return Ok((worktree, Vec::new()));
                }
                let further = self.further_repo_trees(&checkout, run, 1, &repos, made)?;
                let mut trees = vec![RepoTree {
                    repo: primary_repo,
                    path: worktree.path.clone(),
                    branch: worktree.branch.clone(),
                }];
                trees.extend(further);
                Ok((worktree, trees))
            }
            DeferredTrees::Project { checkout } => {
                let worktree = self.create_project_worktree(&checkout, run)?;
                made.push((checkout, worktree.clone()));
                Ok((worktree, Vec::new()))
            }
        }
    }

    /// Records the trees [`Self::deferred_trees`] made on the first attempt of `run`.
    fn record_deferred(
        &mut self,
        run: &str,
        worktree: RunWorktree,
        repo_trees: Vec<RepoTree>,
    ) -> Result<(), Refusal> {
        let entry = self
            .runs
            .iter_mut()
            .find(|entry| entry.id == run)
            .ok_or_else(|| Refusal::io(format!("No run {run}.")))?;
        if let Some(attempt) = entry.record.attempts.last_mut() {
            attempt.worktree = worktree.path.to_string_lossy().into_owned();
            attempt.branch = worktree.branch.clone();
            attempt.git_dir = Some(worktree.git_dir.to_string_lossy().into_owned())
                .filter(|git_dir| !git_dir.is_empty());
            attempt.trees = repo_trees.clone();
        }
        write_record(&entry.dir, &entry.record).map_err(Refusal::io)?;
        entry.worktree = worktree;
        entry.setup.trees = repo_trees;
        let binding = entry.binding();
        self.runtime.bind(run, binding);
        Ok(())
    }

    /// The active runs of workflow `name` in `project`, in start order. Active is what holds a
    /// task ([`RunStatus::is_active`]): queued, running, pausing, paused, halted, waiting on you
    /// or failed.
    fn active_instances(&self, name: &str, project: Option<&str>) -> Vec<&RunEntry> {
        self.runs
            .iter()
            .filter(|entry| entry.record.workflow == name && entry.project.as_deref() == project)
            .filter(|entry| self.status(&entry.id).is_some_and(RunStatus::is_active))
            .collect()
    }

    /// The instance limit of a start: a definition with no `instances` has none. At the limit a
    /// hand start that asks to queue is let through held back (`Ok(true)`); any other start is
    /// refused naming an active run (one already let start first).
    fn check_instances(
        &self,
        name: &str,
        definition: &Definition,
        project: Option<&str>,
        request: &StartRequest,
    ) -> Result<bool, Refusal> {
        let Some(limit) = definition.instances else {
            return Ok(false);
        };
        let active = self.active_instances(name, project);
        if active.len() < limit as usize {
            return Ok(false);
        }
        let by_hand = request.started_by.counts_toward_run_limit();
        if by_hand && request.queue {
            return Ok(true);
        }
        let named = active
            .iter()
            .find(|entry| !self.runtime.is_held_back(&entry.id))
            .or(active.first());
        let (run, task) = named.map_or((String::new(), String::new()), |entry| {
            (worktrees::short_id(&entry.id), entry.task.slug.clone())
        });
        let mut refusal = Refusal::new(
            RefusalKind::InstanceLimit,
            format!(
                "Workflow '{name}' already runs {} of its {limit} allowed in this project: run \
                 {run} on task {task}.",
                active.len()
            ),
            if by_hand {
                "Queue this run to start when one ends, or cancel that run first."
            } else {
                "Start it again once a run of it ends."
            },
        );
        if by_hand && let Some(entry) = named {
            refusal.offers = vec![Offer::Queue, Offer::Cancel(entry.id.clone())];
        }
        Err(refusal)
    }

    /// Lets each held-back run start while its workflow runs fewer than its `instances` in its
    /// project, oldest first (run ids are UUID v7, so time-ordered). A halted held-back run keeps
    /// waiting until it is resumed. Whether any was let start.
    fn release_instances(&mut self) -> bool {
        let mut released = false;
        let mut waiting: Vec<RunId> = self
            .runs
            .iter()
            .filter(|entry| {
                // A run waiting for its start preflight is let start by the gate alone.
                !self.gated.contains_key(&entry.id)
                    && self.runtime.is_held_back(&entry.id)
                    && self.runtime.is_queued(&entry.id)
            })
            .map(|entry| entry.id.clone())
            .collect();
        waiting.sort();
        for id in waiting {
            let Ok(entry) = self.entry(&id) else {
                continue;
            };
            let limit = self
                .runtime
                .definition(&id)
                .and_then(|definition| definition.instances);
            let running = self
                .active_instances(&entry.record.workflow, entry.project.as_deref())
                .iter()
                .filter(|other| {
                    // A run waiting for its preflight that was not held back for a slot has one.
                    !self.runtime.is_held_back(&other.id)
                        || self
                            .gated
                            .get(&other.id)
                            .is_some_and(|gated| !gated.held_back)
                })
                .count();
            if limit.is_none_or(|limit| running < limit as usize) {
                self.runtime.let_start(&id);
                released = true;
            }
        }
        released
    }

    /// Applies the overrides a run's record kept to a definition read again (a relaunch or a
    /// reload), which the run's start already checked against the same workflow.
    fn reapply_start_overrides(&self, definition: &mut Definition, record: &RunToml) {
        if let Err(message) = crate::start_overrides::apply(
            definition,
            &record.pass_limits,
            &record.node_tiers,
            self.settings.limits.loop_bound,
        ) {
            log::warn!(
                "workflows: run {} keeps an override its definition no longer has: {message}",
                record.id
            );
        }
    }

    /// Applies the request's pass limits and node tiers to the loaded `definition`, refusing a
    /// start that names a route or node the workflow does not have.
    fn apply_start_overrides(
        &self,
        definition: &mut Definition,
        request: &StartRequest,
    ) -> Result<(), Refusal> {
        crate::start_overrides::apply(
            definition,
            &request.pass_limits,
            &request.node_tiers,
            self.settings.limits.loop_bound,
        )
        .map_err(|message| {
            Refusal::new(
                RefusalKind::BadRequest,
                message,
                "Name only routes and nodes of the workflow.",
            )
        })
    }

    /// The checks of a request's own fields, before anything is read: a tree this version cannot
    /// make yet (a lane's tree for a run with no task or with a second tree, start or merge
    /// target; a snapshot or a named repository for a task run), a lane's tree or lane
    /// directories with no lane, a base or merge target with no repository, a reserved run id that is not a UUID v7 or is taken, and a definition commit the
    /// caller did not read the layers from. A request that sets none of these passes.
    fn check_request(
        &self,
        request: &StartRequest,
        context: &StartContext<'_>,
    ) -> Result<(), Refusal> {
        check_seed_files(request)?;
        if request.test_mode {
            let merges = matches!(
                &request.tree,
                RunTree::Fresh {
                    merge_into: Some(_),
                    ..
                } | RunTree::Lane {
                    merge_into: Some(_),
                    ..
                }
            );
            if request.lane.is_some() || matches!(request.tree, RunTree::Lane { .. }) || merges {
                return Err(Refusal::new(
                    RefusalKind::BadRequest,
                    "A test run belongs to no lane and merges into no branch.",
                    "Start it with no lane and no branch to merge into.",
                ));
            }
            // Test mode fails closed: with no test-mode rules its agents and command waits
            // would be refused nothing.
            if self.runtime.test_mode_rules().is_empty() {
                return Err(Refusal::new(
                    RefusalKind::BadRequest,
                    "No test-mode rules are loaded, so a test run cannot be kept on this machine.",
                    "Turn supervision on so its test-mode rules load, then start the test run again.",
                ));
            }
        }
        match (&request.tree, &request.subject) {
            (
                RunTree::Fresh {
                    repo: None,
                    base: None,
                    merge_into: None,
                },
                _,
            )
            | (RunTree::Fresh { repo: Some(_), .. }, StartSubject::Project { .. })
            | (RunTree::Snapshot { .. }, StartSubject::Project { .. })
            | (RunTree::Existing { .. }, StartSubject::Project { .. }) => {}
            (RunTree::Fresh { repo: None, .. }, StartSubject::Project { .. }) => {
                return Err(Refusal::new(
                    RefusalKind::BadRequest,
                    "The run names a base or a branch to merge into, but no repository.",
                    "Name the repository too, or neither.",
                ));
            }
            // A branch group's run on its own group branch ([`group_run_tree`]).
            (RunTree::Fresh { .. }, StartSubject::Task { .. })
                if group_run_tree(request, context.tree).is_some() => {}
            (RunTree::Fresh { .. }, StartSubject::Task { .. }) => {
                return Err(unsupported(
                    "A task run makes its worktree from the task's own repository and branch.",
                ));
            }
            (
                RunTree::Lane {
                    base: None,
                    start: None,
                    merge_into: None,
                    ..
                },
                StartSubject::Task { .. },
            ) => {
                if request.lane.is_none() {
                    return Err(Refusal::new(
                        RefusalKind::BadRequest,
                        "The run names a lane's tree but no lane.",
                        "Name the lane, or no lane tree.",
                    ));
                }
            }
            (RunTree::Lane { .. }, _) => {
                return Err(unsupported(
                    "Only a task run may run in a lane's tree, with no second tree, start or \
                     merge target yet.",
                ));
            }
            (RunTree::Snapshot { .. }, StartSubject::Task { .. }) => {
                return Err(unsupported(
                    "A task run works in its own run worktree, not on a snapshot.",
                ));
            }
            (RunTree::Existing { .. }, StartSubject::Task { .. }) => {
                return Err(unsupported(
                    "A task run works in its own run worktree, not in an existing directory.",
                ));
            }
        }
        if !request.trees.is_empty() && !matches!(request.tree, RunTree::Lane { .. }) {
            return Err(Refusal::new(
                RefusalKind::BadRequest,
                "The run names the trees of its repositories but no lane tree.",
                "Name the lane's tree too, or no trees.",
            ));
        }
        if !request.lane_dirs.is_empty() && request.lane.is_none() {
            return Err(Refusal::new(
                RefusalKind::BadRequest,
                "The run names lane directories but no lane.",
                "Name the lane, or no directories.",
            ));
        }
        if let Some(id) = &request.run_id {
            if !is_uuid_v7(id) {
                return Err(Refusal::new(
                    RefusalKind::BadRequest,
                    format!("The run id '{id}' is not a UUID v7."),
                    "Reserve a new run id.",
                ));
            }
            if self.runs.iter().any(|entry| &entry.id == id) {
                return Err(Refusal::new(
                    RefusalKind::BadRequest,
                    format!("A run {id} already exists."),
                    "Reserve a new run id.",
                ));
            }
        }
        if let Some(commit) = &request.definition_commit
            && context.definition_commit.as_deref() != Some(commit.0.as_str())
        {
            return Err(Refusal::new(
                RefusalKind::BadRequest,
                format!(
                    "The run asks for the definitions of commit {}, which were not read.",
                    commit.0
                ),
                "Start it from a project whose repository has that commit.",
            ));
        }
        Ok(())
    }

    /// Refuses to go on with the test-mode run `run` (a resume, retry or restart) while no
    /// test-mode rules are loaded, as [`Self::check_request`] refuses to start one: its agents
    /// would be refused nothing. A run that is not in test mode passes.
    fn check_test_mode_rules(&self, run: &str) -> Result<(), Refusal> {
        let test_mode = self.runtime.is_test_mode(run) || self.is_test_run(run);
        if test_mode && self.runtime.test_mode_rules().is_empty() {
            return Err(Refusal::new(
                RefusalKind::BadRequest,
                "No test-mode rules are loaded, so a test run cannot be kept on this machine.",
                "Turn supervision on so its test-mode rules load, then try again.",
            ));
        }
        Ok(())
    }

    /// A start with a project subject: the project must be loaded, the workflow named, and every
    /// input given in `overrides` or `literal:`; a workflow with a `task.*` or `todo.*` input is
    /// refused naming it. Then the workflow's `instances`, and the tree:
    /// - `RunTree::Fresh` with a repository: a run worktree of that repository on a new run branch
    ///   ([`worktrees::run_branch_name`]) from `base`, by default the branch its main checkout has
    ///   out. The success end merges the run branch into `merge_into` when it is set
    ///   ([`crate::builtin_merge::merge_project_run`]), never before.
    /// - `RunTree::Snapshot`: the nodes run in the snapshot, which no program may write; there is
    ///   no run branch and nothing is merged.
    /// - `RunTree::Fresh` with no repository: no worktree and no branch; the nodes run in the
    ///   run's work directory ([`project_work_dir`]), the only part of the project folder its
    ///   programs may write, and nothing is merged.
    ///
    /// The record is written under the
    /// project's own folder, `runs/<id>`; the agents are pointed at the snapshot, else at
    /// [`StartContext::definitions`].
    fn start_project(
        &mut self,
        request: StartRequest,
        project_id: &str,
        dirs: &LayerDirs,
        context: &StartContext<'_>,
    ) -> Result<RunId, Refusal> {
        let tree = context.tree;
        let Some(project) = tree
            .projects
            .iter()
            .find(|project| project.task.id() == Some(project_id))
        else {
            return Err(Refusal::new(
                RefusalKind::UnknownProject,
                format!("No project {project_id} is loaded."),
                "Pick a project in the Work view.",
            ));
        };
        self.refuse_moving(&project.task.dir)?;
        let name = request.workflow.clone().ok_or_else(|| {
            Refusal::new(
                RefusalKind::UnknownWorkflow,
                "A run with no task has no todo to name its workflow.",
                "Name the workflow when starting.",
            )
        })?;
        let (resolved, mut definition) = load_definition(
            dirs,
            &name,
            context.checks.validation(),
            Some(context.checks),
        )?;
        self.apply_start_overrides(&mut definition, &request)?;
        // A dispatcher is refused on a task but starts on a project: the lanes' dispatcher run
        // is a project run.
        if let Some(problem) = project_subject_problems(&definition).into_iter().next() {
            return Err(Refusal::new(
                RefusalKind::NeedsTask,
                problem.message,
                "Start it on a task, or pick a workflow that does not read one.",
            ));
        }
        let on_snapshot = matches!(request.tree, RunTree::Snapshot { .. });
        // A rebalancer always runs on a snapshot of the tree it rebalances (the engine gives a
        // start that names none the snapshot of its pinned master); a snapshot is never merged.
        if is_rebalancer(&definition) && !on_snapshot {
            return Err(Refusal::new(
                RefusalKind::BadRequest,
                "the rebalancer runs on a snapshot of the project's master, and this start has none",
                "Start it with graph: rebalance.",
            ));
        }
        if on_snapshot && has_merge_node(&definition) {
            return Err(Refusal::new(
                RefusalKind::BadRequest,
                format!(
                    "Workflow '{name}' has a merge node, and a run on a snapshot has nothing to merge."
                ),
                "Pick a workflow with no merge node.",
            ));
        }
        let inputs = start_inputs(
            &name,
            &definition,
            None,
            tree,
            None,
            &request.overrides,
            None,
        )?;
        check_machine(&definition, context.checks)?;
        let slug = project.slug.clone();
        let held_back = self.check_instances(&name, &definition, Some(&slug), &request)?;

        let project_dir = project.task.dir.clone();
        let gate = self.gates(&request, &definition);
        let mut deferred = None;
        if gate && !request.seed_files.is_empty() {
            return Err(seed_gate_refusal());
        }
        let id = request.run_id.clone().unwrap_or_else(new_id);
        let (checkout, worktree, record_tree) = match &request.tree {
            RunTree::Snapshot { path } => {
                if !path.is_dir() {
                    return Err(Refusal::new(
                        RefusalKind::BadRequest,
                        format!("The snapshot {} is not a directory.", path.display()),
                        "Materialize the snapshot first.",
                    ));
                }
                let scratch = project_work_dir(&project_dir, &id);
                let writable = [project_dir.as_path(), scratch.as_path()]
                    .into_iter()
                    .chain(request.lane_dirs.values().map(PathBuf::as_path));
                if let Some(shared) = snapshot_overlap(path, writable) {
                    return Err(Refusal::new(
                        RefusalKind::BadRequest,
                        format!(
                            "The snapshot {} overlaps {}, which the run may write.",
                            path.display(),
                            shared.display()
                        ),
                        "Materialize the snapshot outside the project folder and the lane directories.",
                    ));
                }
                let checkout = TaskCheckout {
                    slug: slug.clone(),
                    worktree: None,
                    branch: None,
                };
                let worktree = RunWorktree {
                    run_dir: scratch,
                    path: path.clone(),
                    branch: String::new(),
                    // No repository of the run's: nothing for host git to name.
                    git_dir: PathBuf::new(),
                };
                let record = RunTreeRecord::Snapshot { path: path.clone() };
                (checkout, worktree, record)
            }
            RunTree::Fresh {
                repo: Some(repo),
                base,
                merge_into,
            } => {
                let base = match base.clone().or_else(|| self.worktrees.base_branch(repo)) {
                    Some(base) => base,
                    None => {
                        return Err(Refusal::new(
                            RefusalKind::BadRequest,
                            format!(
                                "The repository {} has no branch checked out to start from.",
                                repo.display()
                            ),
                            "Name the base branch.",
                        ));
                    }
                };
                let checkout = TaskCheckout {
                    slug: slug.clone(),
                    worktree: Some(repo.clone()),
                    branch: Some(base.clone()),
                };
                let worktree = if gate {
                    deferred = Some(DeferredTrees::Project {
                        checkout: checkout.clone(),
                    });
                    RunWorktree::pending()
                } else {
                    self.create_project_worktree(&checkout, &id)?
                };
                let record = RunTreeRecord::Repository {
                    repo: repo.clone(),
                    base,
                    merge_into: merge_into.clone(),
                };
                (checkout, worktree, record)
            }
            RunTree::Fresh {
                repo: None,
                base: None,
                merge_into: None,
            } => {
                let work = project_work_dir(&project_dir, &id);
                // The work directory is the only part of the project folder the run may write:
                // a lane directory may not share files with the rest of it.
                let folder = crate::lifecycle::resolved(&project_dir);
                let own = crate::lifecycle::resolved(&work);
                if let Some(shared) = request.lane_dirs.values().find(|dir| {
                    let dir = crate::lifecycle::resolved(dir);
                    folder.starts_with(&dir) || (dir.starts_with(&folder) && !dir.starts_with(&own))
                }) {
                    return Err(Refusal::new(
                        RefusalKind::BadRequest,
                        format!(
                            "The lane directory {} overlaps the project folder {}, which holds \
                             the project's runs.",
                            shared.display(),
                            project_dir.display()
                        ),
                        "Keep the lane directories outside the project folder.",
                    ));
                }
                let work = create_project_work_dir(&project_dir, &id).map_err(|error| {
                    Refusal::new(
                        RefusalKind::BadRequest,
                        format!(
                            "The work directory {} cannot be made: {error}.",
                            work.display()
                        ),
                        "Make the project's work folder a plain directory.",
                    )
                })?;
                let checkout = TaskCheckout {
                    slug: slug.clone(),
                    worktree: None,
                    branch: None,
                };
                let worktree = RunWorktree {
                    run_dir: work.clone(),
                    path: work,
                    branch: String::new(),
                    git_dir: PathBuf::new(),
                };
                (checkout, worktree, RunTreeRecord::Work)
            }
            RunTree::Existing { path } => {
                if !path.is_dir() {
                    return Err(Refusal::new(
                        RefusalKind::BadRequest,
                        format!("The directory {} does not exist.", path.display()),
                        "Name a directory the run is to work in.",
                    ));
                }
                let checkout = TaskCheckout {
                    slug: slug.clone(),
                    worktree: None,
                    branch: None,
                };
                let worktree = RunWorktree {
                    run_dir: project_work_dir(&project_dir, &id),
                    path: path.clone(),
                    branch: String::new(),
                    git_dir: PathBuf::new(),
                };
                let record = RunTreeRecord::Existing { path: path.clone() };
                (checkout, worktree, record)
            }
            RunTree::Fresh { repo: None, .. } | RunTree::Lane { .. } => {
                return Err(unsupported(
                    "A run with no task cannot be made in this tree.",
                ));
            }
        };
        if let Err(refusal) = write_seed_files(&request.seed_files, &worktree.path) {
            if matches!(record_tree, RunTreeRecord::Work) {
                remove_project_work_dir(&project_dir, &id).ok();
            }
            return Err(refusal);
        }
        let definitions = match &record_tree {
            RunTreeRecord::Snapshot { path } => path.clone(),
            RunTreeRecord::Repository { .. }
            | RunTreeRecord::Work
            | RunTreeRecord::Existing { .. }
            | RunTreeRecord::Lane { .. } => context
                .definitions
                .clone()
                .unwrap_or_else(|| project_dir.clone()),
        };
        let dir = project_dir.join(RUNS_DIR).join(&id);
        let created = now().to_string();
        let subject = RunSubject::Project {
            id: project_id.to_string(),
        };
        let record = RunToml {
            schema: RUN_SCHEMA,
            id: id.clone(),
            workflow: name,
            layer: resolved.layer.label().to_string(),
            task_id: subject.task_id_mirror(),
            subject,
            created: created.clone(),
            started_by: request.started_by,
            parent: request.parent.clone(),
            lane: request.lane.clone(),
            unattended: request.unattended,
            origin: request.origin.clone(),
            tree: Some(record_tree),
            definitions: Some(definitions),
            env: request.env.clone(),
            lane_dirs: request.lane_dirs,
            todo: None,
            repos: Vec::new(),
            inputs: inputs
                .into_iter()
                .map(|input| RecordedInput {
                    name: input.name,
                    source: input.source,
                    value: input.value,
                })
                .collect(),
            attempts: Vec::new(),
            test_mode: request.test_mode,
            pass_limits: request.pass_limits.clone(),
            node_tiers: request.node_tiers.clone(),
        };
        let setup = setup_of(&record, tree, &project_dir, &self.checkouts);
        let mut entry = RunEntry {
            id: id.clone(),
            task_id: String::new(),
            project: Some(slug),
            task: checkout,
            dir,
            record,
            worktree,
            rev: 0,
            setup,
        };
        let commit = context
            .definition_commit
            .clone()
            // A rebalancer reads the master its start pinned whatever layer defines it.
            .filter(|_| resolved.layer == Layer::Project || is_rebalancer(&definition));
        if let Err(refusal) = self.begin_attempt(
            &mut entry,
            1,
            &resolved.dir,
            definition,
            created,
            commit,
            request.start_at.as_deref(),
        ) {
            // The run never began: its empty work directory goes with it.
            if entry.setup.work_dir {
                remove_project_work_dir(&project_dir, &id).ok();
            }
            return Err(refusal);
        }
        self.hold_for_start(&id, held_back, gate, deferred);
        self.runs.push(entry);
        self.note(&id);
        Ok(id)
    }

    /// The run worktree of a project run on a repository, with the refusals named for a
    /// repository rather than a task.
    fn create_project_worktree(
        &mut self,
        checkout: &TaskCheckout,
        run: &str,
    ) -> Result<RunWorktree, Refusal> {
        let repo = checkout
            .worktree
            .as_deref()
            .map(|path| path.display().to_string())
            .unwrap_or_default();
        self.worktrees
            .create(checkout, run, 1, &self.settings)
            .map_err(|error| match error {
                WorktreeError::NotStarted => Refusal::new(
                    RefusalKind::BadRequest,
                    format!("{repo} is not a repository directory."),
                    "Name a repository this machine has.",
                ),
                WorktreeError::LowDiskSpace { .. } => Refusal::new(
                    RefusalKind::LowDiskSpace,
                    format!("Not enough free space: {error}."),
                    "Free some space, or lower workflows.min_free_disk_mb.",
                ),
                other => Refusal::io(other),
            })
    }

    /// Loads the runs a relaunch finds: `runs/<id>/run.toml` under every task directory of `tree`.
    /// A run whose directory holds the `cleared` marker, whose `run.toml` does not parse, that has
    /// no `events.jsonl` (or one that cannot be read or parsed), whose id repeats one already
    /// read in this batch, or whose task directory or record cannot be read is logged and skipped;
    /// the others still load. The definition revision comes from the log's last `DefinitionReloaded`. All loaded runs go to [`Runtime::load_all`] in one call, so orphan
    /// processes die in one grace period and a run with a started key and no finish comes back
    /// interrupted; each is bound to its attempt's worktree. Nothing resumes by itself. With no
    /// `runs/` directory this loads nothing and writes nothing. Takes no lock. A run already
    /// loaded is [`RuntimeError::Duplicate`] and none of these load; a log that cannot be opened
    /// skips only its run.
    pub fn load_runs(&mut self, tree: &WorkTree) -> Result<LoadReport, RuntimeError> {
        self.load_runs_where(tree, None, &[])
    }

    /// [`Self::load_runs`] of every task outside `skip_under` (the files folders of projects whose
    /// writer another process holds: their runs are that process's, and loading them here would
    /// stop its running nodes and write to its logs).
    pub fn load_runs_except(
        &mut self,
        tree: &WorkTree,
        skip_under: &[PathBuf],
    ) -> Result<LoadReport, RuntimeError> {
        self.load_runs_where(tree, None, skip_under)
    }

    /// [`Self::load_runs`] of only `runs`, those of them not loaded yet: what a take-back after a
    /// failed handover loads again (the runs that handover moved), beside the runs that never
    /// left. Runs another handover moved to another process stay there.
    pub fn load_new_runs(
        &mut self,
        tree: &WorkTree,
        runs: &[RunId],
    ) -> Result<LoadReport, RuntimeError> {
        self.load_runs_where(tree, Some(runs), &[])
    }

    fn load_runs_where(
        &mut self,
        tree: &WorkTree,
        only: Option<&[RunId]>,
        skip_under: &[PathBuf],
    ) -> Result<LoadReport, RuntimeError> {
        let skip_loaded = only.is_some();
        let mut report = LoadReport::default();
        let mut entries: Vec<RunEntry> = Vec::new();
        let mut specs: Vec<RunSpec> = Vec::new();
        let mut seen: std::collections::BTreeSet<RunId> = std::collections::BTreeSet::new();
        for task in tree.tasks() {
            if skip_under.iter().any(|files| task.dir.starts_with(files)) {
                continue;
            }
            let runs = bongos_work_model::layout::runs_dir(&task.dir);
            let listing = match fs::read_dir(&runs) {
                Ok(listing) => listing,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    skip(
                        &mut report,
                        &runs,
                        format!("cannot read the runs directory: {error}"),
                    );
                    continue;
                }
            };
            let mut dirs: Vec<PathBuf> = Vec::new();
            for entry in listing {
                match entry {
                    Ok(entry) if entry.path().is_dir() => dirs.push(entry.path()),
                    Ok(_) => {}
                    Err(error) => {
                        skip(&mut report, &runs, format!("cannot read an entry: {error}"))
                    }
                }
            }
            dirs.sort();
            let project = task.id().and_then(|id| project_of(tree, id));
            for dir in dirs {
                match self.read_run(tree, task, project.clone(), &dir) {
                    Ok(Some((entry, _))) if only.is_some_and(|only| !only.contains(&entry.id)) => {}
                    Ok(Some((entry, _)))
                        if skip_loaded && self.runs.iter().any(|run| run.id == entry.id) => {}
                    Ok(Some((entry, _))) if seen.contains(&entry.id) => skip(
                        &mut report,
                        &dir,
                        format!(
                            "run {} is already loaded from another task directory",
                            entry.id
                        ),
                    ),
                    Ok(Some((entry, spec))) => {
                        seen.insert(entry.id.clone());
                        entries.push(entry);
                        specs.push(spec);
                    }
                    Ok(None) => {}
                    Err(reason) => skip(&mut report, &dir, reason),
                }
            }
        }
        let orphans = self.runtime.load_all(specs)?;
        for (entry, orphans) in entries.into_iter().zip(orphans) {
            let orphans = match orphans {
                Ok(orphans) => orphans,
                Err(error) => {
                    skip(&mut report, &entry.dir, error.to_string());
                    continue;
                }
            };
            self.runtime
                .set_started_by(&entry.id, entry.record.started_by);
            self.runtime.set_unattended(
                &entry.id,
                entry.record.unattended.is_some_and(|choice| choice.value),
            );
            self.runtime.bind(&entry.id, entry.binding());
            report.loaded.push(entry.id.clone());
            report.orphans.push((entry.id.clone(), orphans));
            self.runs.push(entry);
        }
        // A run this process drives now is no longer shown from its records.
        self.observed
            .retain(|observed| !report.loaded.contains(&observed.entry.id));
        self.rebuild_start_waits(&report.loaded);
        // A run the app quit with while its start preflight ran has no tree: it never starts in
        // an empty one, but ends failed and cancelled so it holds nothing.
        let unmade: Vec<RunId> = self
            .runs
            .iter()
            .filter(|entry| {
                report.loaded.contains(&entry.id)
                    && !self.gated.contains_key(&entry.id)
                    && entry.worktree.path.as_os_str().is_empty()
                    && !self.runtime.has_begun(&entry.id)
                    && self.status(&entry.id).is_some_and(RunStatus::is_active)
            })
            .map(|entry| entry.id.clone())
            .collect();
        for id in unmade {
            // A crash between the two appends of a refusal left the run ended: only cancel it.
            if self.state(&id).is_some_and(|state| state.ended.is_some()) {
                if let Err(error) = self.runtime.cancel(&id) {
                    log::warn!("workflows: could not close out the unstarted run {id}: {error}");
                }
                continue;
            }
            let failure = bongos_workflow_model::Failure::new(
                bongos_workflow_model::FailureReason::WorktreeUnavailable,
                None,
                "The app quit before the start check of this run answered, so its worktree was \
                 never made. Start it again."
                    .to_string(),
            );
            if let Err(error) = self.runtime.refuse_start(&id, failure) {
                log::warn!("workflows: could not close out the unstarted run {id}: {error}");
            }
        }
        // A run queued at its workflow's instance limit waits again: every active loaded run that
        // has not begun (queued, or halted before it began) is held back, then the queued ones
        // are let start while their workflow has room, oldest first.
        for id in &report.loaded {
            if self.limited_before_begun(id) && self.status(id).is_some_and(RunStatus::is_active) {
                self.runtime.hold_back(id);
            }
        }
        self.release_instances();
        self.note_all();
        Ok(report)
    }

    /// Holds again each of `loaded` whose start waits on the environment: its log has the trees
    /// its start left (`StartDeferred`) and no node started. One whose wait of the whole run is
    /// open waits again, held with nothing made, for [`Self::clear_wait`]; one whose wait cleared
    /// before its trees were made (a crash between the two) has them made now. One whose wait was
    /// never written (a crash between the deferral and its wait) is left for the closeout of an
    /// unmade run. The preflight is not asked again either way.
    fn rebuild_start_waits(&mut self, loaded: &[RunId]) {
        for id in loaded {
            let Some(state) = self.state(id) else {
                continue;
            };
            let Some(deferred) = state.deferred_start.as_ref() else {
                continue;
            };
            if self.runtime.has_begun(id) || !self.status(id).is_some_and(RunStatus::is_active) {
                continue;
            }
            let waiting = state.env_waits.contains_key(&None);
            let unmade = self
                .entry(id)
                .is_ok_and(|entry| entry.worktree.path.as_os_str().is_empty());
            // Without a wait of the whole run ever written, the crash came between the two appends
            // of the deferral: the preflight refused the start, so the run is closed out as unmade.
            let waited = state.env_wait_count.contains_key(&None);
            if !waiting && (!unmade || !waited) {
                continue;
            }
            let trees = DeferredTrees::from_record(deferred);
            let held_back = self.limited_before_begun(id);
            self.gated.insert(id.clone(), Gated { held_back, trees });
            if waiting {
                log::info!("workflows: run {id} waits on the environment at its start again");
            } else {
                self.resume_gate(id);
            }
        }
    }

    /// One run directory: `Ok(None)` for a cleared run.
    fn read_run(
        &self,
        tree: &WorkTree,
        task: &Task,
        project: Option<String>,
        dir: &Path,
    ) -> Result<Option<(RunEntry, RunSpec)>, String> {
        Ok(self
            .read_run_state(tree, task, project, dir)?
            .map(|(entry, spec, _)| (entry, spec)))
    }

    /// [`Self::read_run`] with the replayed log of the current attempt and the number of bytes
    /// of the log that were read. Only reads.
    fn read_run_state(
        &self,
        tree: &WorkTree,
        task: &Task,
        project: Option<String>,
        dir: &Path,
    ) -> Result<Option<(RunEntry, RunSpec, ReadLog)>, String> {
        if dir.join(CLEARED_FILE).exists() {
            return Ok(None);
        }
        let file = dir.join(RUN_FILE);
        let text = fs::read_to_string(&file).map_err(|error| format!("{RUN_FILE}: {error}"))?;
        let record = RunToml::parse(&text).map_err(|error| error.to_string())?;
        if dir
            .file_name()
            .is_none_or(|name| name.to_string_lossy() != record.id)
        {
            return Err(format!(
                "{RUN_FILE} names run {}, not this directory",
                record.id
            ));
        }
        let attempt = record
            .current_attempt()
            .ok_or_else(|| format!("{RUN_FILE} has no attempt"))?;
        let attempt_dir = attempt_dir(dir, attempt.n);
        if !attempt_dir.join(crate::runtime::EVENTS_FILE).is_file() {
            return Err(format!(
                "no {} in attempt {}",
                crate::runtime::EVENTS_FILE,
                attempt.n
            ));
        }
        // The log is authoritative for the revision: a `definition/<n>` directory with no
        // `DefinitionReloaded` is a reload that did not finish. This parse only reads; the
        // runtime's own open repairs a cut tail later.
        let events_path = attempt_dir.join(crate::runtime::EVENTS_FILE);
        let bytes = fs::read(&events_path)
            .map_err(|error| format!("{}: {error}", crate::runtime::EVENTS_FILE))?;
        let parsed =
            bongos_workflow_model::record::parse_log(&bytes).map_err(|error| error.to_string())?;
        let state = bongos_workflow_model::record::replay(&parsed.events);
        let rev = state.definition_rev.unwrap_or(0);
        let mut definition = read_definition(&definition_copy_dir(&attempt_dir, rev))?;
        self.reapply_start_overrides(&mut definition, &record);
        let checkout = match (&record.tree, &task.file) {
            (Some(RunTreeRecord::Repository { repo, base, .. }), _) => TaskCheckout {
                slug: task.slug.clone(),
                worktree: Some(repo.clone()),
                branch: Some(base.clone()),
            },
            (
                Some(
                    RunTreeRecord::Snapshot { .. }
                    | RunTreeRecord::Work
                    | RunTreeRecord::Existing { .. },
                ),
                _,
            )
            | (None | Some(RunTreeRecord::Lane { .. }), None) => TaskCheckout {
                slug: task.slug.clone(),
                worktree: None,
                branch: None,
            },
            (None | Some(RunTreeRecord::Lane { .. }), Some(file)) => {
                TaskCheckout::from_task(task.slug.clone(), file)
            }
        };
        let worktree = match &record.tree {
            Some(RunTreeRecord::Snapshot { .. }) => RunWorktree {
                // The snapshot is no run directory: the run's own directory is its work directory.
                // It is no repository of the run's, so no git directory is recorded or looked up.
                run_dir: project_work_dir(&task.dir, &record.id),
                path: PathBuf::from(&attempt.worktree),
                branch: attempt.branch.clone(),
                git_dir: PathBuf::new(),
            },
            Some(RunTreeRecord::Existing { path }) => RunWorktree {
                // The directory is the caller's, and no repository of the run's.
                run_dir: project_work_dir(&task.dir, &record.id),
                path: path.clone(),
                branch: String::new(),
                git_dir: PathBuf::new(),
            },
            Some(RunTreeRecord::Work) => {
                // The work directory is where the project folder has it, whatever the record says.
                let work = project_work_dir(&task.dir, &record.id);
                RunWorktree {
                    run_dir: work.clone(),
                    path: work,
                    branch: String::new(),
                    git_dir: PathBuf::new(),
                }
            }
            _ => {
                let mut worktree = attempt_worktree(attempt, &checkout)?;
                // The attempt that ran in the lane's tree keeps its own run directory beside it.
                if let Some(RunTreeRecord::Lane { path, run_dir }) = &record.tree
                    && *path == worktree.path
                {
                    worktree.run_dir = run_dir.clone();
                }
                worktree
            }
        };
        let setup = setup_of(&record, tree, &task.dir, &self.checkouts);
        let task_id = record.task_id.clone();
        let spec = RunSpec {
            id: record.id.clone(),
            definition,
            attempt_dir,
            loop_bound: attempt
                .loop_bound
                .unwrap_or(self.settings.limits.loop_bound),
        };
        let entry = RunEntry {
            id: record.id.clone(),
            task_id,
            project,
            task: checkout,
            dir: dir.to_path_buf(),
            record,
            worktree,
            rev,
            setup,
        };
        let branches = crate::runs_panel::branch_jobs(&parsed.events, &|_, _| None);
        Ok(Some((
            entry,
            spec,
            ReadLog {
                state,
                len: bytes.len() as u64,
                branches,
            },
        )))
    }

    /// `workflow: clear finished`, the first half: every run that ended succeeded or was
    /// cancelled leaves the lifecycle. A run with no repository has its work directory removed
    /// first ([`remove_project_work_dir`], nothing outside it). Its `cleared` marker is written
    /// (and synced), then the run is dropped from the runtime; a run whose work directory or
    /// marker cannot be written stays listed and is reported in [`ClearOutcome::failed`]. A failed run counts as active and stays, and so does
    /// every other active run: the status is read again here, so a run that became active again
    /// is never cleared. A second call finds nothing to do. The caller holds the lifecycle lock,
    /// which serializes this against a tick or a command. Nothing is written when no run is
    /// finished.
    pub fn clear_finished(&mut self) -> ClearOutcome {
        let finished: Vec<RunId> = self
            .runs
            .iter()
            .filter(|entry| {
                self.status(&entry.id)
                    .is_some_and(|status| !status.is_active())
            })
            .map(|entry| entry.id.clone())
            .collect();
        let mut outcome = ClearOutcome::default();
        for id in finished {
            let Some(index) = self.runs.iter().position(|entry| entry.id == id) else {
                continue;
            };
            if self.status(&id).is_none_or(RunStatus::is_active) {
                continue;
            }
            // A run with no repository takes its work directory with it, before its marker, so
            // a directory that cannot be removed leaves the run listed to clear again.
            if self.runs[index].setup.work_dir {
                let entry = &self.runs[index];
                let removed = entry
                    .dir
                    .parent()
                    .filter(|runs| runs.file_name().is_some_and(|name| name == RUNS_DIR))
                    .and_then(Path::parent)
                    .ok_or_else(|| {
                        std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            format!("{} is not in a runs directory", entry.dir.display()),
                        )
                    })
                    .and_then(|project_dir| remove_project_work_dir(project_dir, &entry.id));
                if let Err(error) = removed {
                    log::error!(
                        "workflows: could not remove the work directory of run {id}: {error}"
                    );
                    outcome.failed.push((id, error.to_string()));
                    continue;
                }
            }
            let marker = self.runs[index].dir.join(CLEARED_FILE);
            if let Err(error) = fs::File::create(&marker).and_then(|file| file.sync_all()) {
                log::error!(
                    "workflows: could not mark run {id} cleared ({}): {error}",
                    marker.display()
                );
                outcome.failed.push((id, error.to_string()));
                continue;
            }
            self.runtime.remove(&id);
            self.runs.remove(index);
            self.statuses.remove(&id);
            outcome.cleared.push(id);
        }
        outcome
    }

    /// The output fields of the held result of `key`, for `workflow: approve` with an edit: the
    /// fields its node declares that the result has, in declaration order. Empty when the node or
    /// its result is not there.
    pub fn gate_fields(&self, run: &str, key: &NodeKey) -> Vec<GateField> {
        let Some(state) = self.state(run) else {
            return Vec::new();
        };
        let Some(node) = self
            .runtime
            .definition(run)
            .and_then(|definition| definition.node(&key.node))
        else {
            return Vec::new();
        };
        let Some(Value::Object(result)) = state
            .last_finish(key)
            .and_then(|finished| finished.result.clone())
        else {
            return Vec::new();
        };
        node.output
            .iter()
            .filter_map(|field| {
                Some(GateField {
                    name: field.name.clone(),
                    field_type: field.field_type.clone(),
                    value: result.get(&field.name)?.clone(),
                })
            })
            .collect()
    }

    /// The text of `workflow: dump engine`: every loaded run with its id, status, keys in flight,
    /// queue position and cost against the cap, then the tries in flight per kind of node.
    pub fn dump_text(&self) -> String {
        use std::fmt::Write as _;
        let cap = self.runtime.limits().run_max_cost_usd;
        let mut text = String::from("workflow engine\n");
        let _ = writeln!(text, "runs: {}", self.runs.len());
        let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
        for entry in &self.runs {
            let state = self.state(&entry.id);
            let status = state
                .as_ref()
                .map_or("unknown", |state| RunStatus::of(state).label());
            let cost = state.as_ref().map_or(0.0, |state| state.cost_usd);
            let queue = match self.runtime.queue_position(&entry.id) {
                Some(position) => format!("queue position {position}"),
                None => "not queued".to_string(),
            };
            let cap_text = match cap {
                Some(cap) => format!("cap ${cap:.2}"),
                None => "no cap".to_string(),
            };
            let in_flight = self.runtime.in_flight(&entry.id);
            let keys = if in_flight.is_empty() {
                "none".to_string()
            } else {
                in_flight
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let _ = writeln!(
                text,
                "run {} task {} workflow {}: {status}; in flight: {keys}; {queue}; cost ${cost:.2}, {cap_text}",
                entry.id, entry.task_id, entry.record.workflow
            );
            let definition = self.runtime.definition(&entry.id);
            for key in &in_flight {
                let kind = definition
                    .and_then(|definition| {
                        definition.node(&key.node).map(|node| (definition, node))
                    })
                    .map_or_else(
                        || "unknown".to_string(),
                        |(definition, node)| match node.kind.value {
                            NodeKind::Agent => {
                                format!("agent ({:?})", agent_of(definition, node)).to_lowercase()
                            }
                            NodeKind::Program => match &node.use_node {
                                Some(name) => format!("built-in {}", name.value),
                                None => "program".to_string(),
                            },
                        },
                    );
                *kinds.entry(kind).or_default() += 1;
            }
        }
        if kinds.is_empty() {
            text.push_str("tries in flight: none\n");
        } else {
            text.push_str("tries in flight by kind:\n");
            for (kind, count) in &kinds {
                let _ = writeln!(text, "  {kind}: {count}");
            }
        }
        text
    }

    /// Quit: stops every process of every run (within 5 s) and records `Interrupted` with the
    /// keys in flight. Nothing starts afterwards.
    pub fn quit(&mut self) {
        self.runtime.quit();
        self.note_all();
    }

    /// Workflows turned off: stops every process of every run and records `Interrupted` with the
    /// keys in flight ([`Runtime::interrupt_all`]). Later starts still work. Whether any run was
    /// interrupted.
    pub fn interrupt_all(&mut self) -> bool {
        let changed = self.runtime.interrupt_all();
        if changed {
            self.note_all();
        }
        changed
    }

    /// "Interrupt them now" at a handover: the processes of `runs` stop and each run with a node
    /// in flight gets `Interrupted` with those keys, as at quit. The other runs go on. Whether
    /// any run was interrupted.
    pub fn interrupt_runs(&mut self, runs: &[RunId]) -> bool {
        let changed = self.runtime.interrupt_runs(runs);
        if changed {
            self.note_all();
        }
        changed
    }

    /// The handover of `runs` to the process `to_pid`: `HandedOver { to_pid }` to each that is
    /// not over, then each leaves this lifecycle without another event
    /// ([`Self::unload`]), so nothing here writes to them again, a later quit included.
    pub fn hand_over_runs(&mut self, to_pid: u32, runs: &[RunId]) {
        self.runtime.hand_over_runs(to_pid, runs);
        for run in runs {
            self.unload(run);
        }
    }

    /// Drops `run` from this lifecycle and its runtime without appending any event or stopping
    /// anything: it belongs to another process now. Whether it was loaded.
    pub fn unload(&mut self, run: &str) -> bool {
        let Some(index) = self.runs.iter().position(|entry| entry.id == run) else {
            return false;
        };
        self.runtime.unload(run);
        self.runs.remove(index);
        self.statuses.remove(run);
        true
    }

    /// The runs whose directory is under `dir` (a project's files), in start order.
    pub fn runs_under(&self, dir: &Path) -> Vec<RunId> {
        self.runs
            .iter()
            .filter(|entry| entry.dir.starts_with(dir))
            .map(|entry| entry.id.clone())
            .collect()
    }

    /// Pauses `run`: no new node starts, the running ones finish, then it reads Paused.
    pub fn pause(&mut self, run: &str) -> Result<(), Refusal> {
        let status = self.status_of(run)?;
        if !matches!(
            status,
            RunStatus::Queued | RunStatus::Running | RunStatus::WaitingOnYou
        ) {
            return Err(wrong_state(status, "pause"));
        }
        self.runtime.pause(run).map_err(Refusal::from)?;
        self.note(run);
        Ok(())
    }

    /// Halts `run`: stops every running process (within 5 s) and marks it Halted. The stopped
    /// keys rerun from their start on resume.
    pub fn halt(&mut self, run: &str) -> Result<(), Refusal> {
        let status = self.status_of(run)?;
        if !status.is_active() || matches!(status, RunStatus::Halted | RunStatus::Failed) {
            return Err(wrong_state(status, "halt"));
        }
        self.runtime.halt(run).map_err(Refusal::from)?;
        self.note(run);
        Ok(())
    }

    /// Stops the try of `key` of `run` and finishes it as failed with `reason` (see
    /// [`Runtime::stop_try`]); the node's own `retries` follow as `stop` says. The rest of the
    /// run goes on.
    pub fn stop_try(
        &mut self,
        run: &str,
        key: &NodeKey,
        reason: FailureReason,
        stop: StopOptions,
    ) -> Result<(), Refusal> {
        let status = self.status_of(run)?;
        if !matches!(status, RunStatus::Running) {
            return Err(wrong_state(status, "stop a try of"));
        }
        self.runtime
            .stop_try(run, key, reason, stop)
            .map_err(Refusal::from)?;
        self.note(run);
        Ok(())
    }

    /// The run worktree of `run` and its fan-out branch worktrees (`b-*` in the attempt's
    /// directory), for editing a halted run by hand; none for a run on a snapshot.
    pub fn halt_worktrees(&self, run: &str) -> Option<HaltWorktrees> {
        let entry = self.entry(run).ok()?;
        // A snapshot is read-only to its run: there is nothing to edit by hand.
        if entry.setup.snapshot {
            return None;
        }
        // A work directory has no branches; its run directory is the tree itself.
        if entry.setup.work_dir {
            return Some(HaltWorktrees {
                run: entry.worktree.path.clone(),
                branches: Vec::new(),
            });
        }
        let mut branches: Vec<PathBuf> = fs::read_dir(&entry.worktree.run_dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|item| item.path())
            .filter(|path| {
                path.is_dir()
                    && path
                        .file_name()
                        .is_some_and(|name| name.to_string_lossy().starts_with("b-"))
            })
            .collect();
        branches.sort();
        Some(HaltWorktrees {
            run: entry.worktree.path.clone(),
            branches,
        })
    }

    /// Resumes a paused, halted, interrupted or held run, or one waiting on the environment.
    /// Each key a halt stopped, a quit interrupted, a check without a verdict held or an
    /// environment wait parked reruns from its start in the same worktree, as a new try that does
    /// not count against `retries`; completed keys are not rerun. A resume is a person clearing
    /// every environment wait of the run. A run its judge halted is refused: only a person
    /// passes a judge's halt ([`Self::resume_as`]).
    pub fn resume(&mut self, run: &str) -> Result<(), Refusal> {
        self.resume_as(run, None)
    }

    /// [`Self::resume`] by `person`, a person at a window (`None` for anyone else). A run whose
    /// judge halted it is resumed only by a person: the pass is recorded as
    /// `Verified { Pre, PassedByPerson }` first ([`Runtime::pass_judge_halt`]), so its success
    /// end goes on after its checks before the advance with neither them nor the judge run again.
    pub fn resume_as(&mut self, run: &str, person: Option<&str>) -> Result<(), Refusal> {
        let state = self.entry(run).and_then(|_| self.state_of(run))?;
        self.check_test_mode_rules(run)?;
        let judge_halted = state.judge_halt().is_some();
        if judge_halted && person.is_none() {
            return Err(Refusal::new(
                RefusalKind::WrongState,
                JUDGE_HALT_NEEDS_PERSON,
                "",
            ));
        }
        let status = RunStatus::of(&state);
        let resumable = state.paused
            || state.halted
            || !state.interrupted.is_empty()
            || !state.held.is_empty()
            || !state.env_waits.is_empty();
        if !resumable || !status.is_active() {
            return Err(wrong_state(status, "resume"));
        }
        // A run that has not begun waits for its workflow's instance limit like a new start.
        if self.limited_before_begun(run) {
            self.runtime.hold_back(run);
        }
        match person.filter(|_| judge_halted) {
            Some(by) => self.runtime.pass_judge_halt(run, by),
            None => self.runtime.resume(run),
        }
        .map_err(Refusal::from)?;
        // A start waiting on the environment goes on at its trees.
        if state.env_waits.contains_key(&None) {
            self.resume_gate(run);
        }
        self.release_instances();
        self.note(run);
        Ok(())
    }

    /// Whether run `run` has not begun and its definition limits its `instances`.
    fn limited_before_begun(&self, run: &str) -> bool {
        self.runtime
            .definition(run)
            .is_some_and(|definition| definition.instances.is_some())
            && !self.runtime.has_begun(run)
    }

    /// Cancels `run`: stops every process within 5 s and marks it Cancelled. On a Failed run it
    /// closes it out.
    pub fn cancel(&mut self, run: &str) -> Result<(), Refusal> {
        let status = self.status_of(run)?;
        if !status.is_active() {
            return Err(wrong_state(status, "cancel"));
        }
        self.runtime.cancel(run).map_err(Refusal::from)?;
        // Its start preflight, if it still runs, no longer makes trees or lets it start.
        self.gated.remove(run);
        self.note(run);
        Ok(())
    }

    /// Reruns the failed key of a failed run, reusing every other result. `node` picks one when
    /// several failed; with none and several failed it is refused, listing them. With
    /// `fresh_definition` the latest definition is first copied to a new `definition/<rev>/` and
    /// the run continues on it, refused when it would lose a completed result. `commit` is the
    /// commit the project layer of `dirs` was read from; a fresh retry records it on the
    /// attempt, a retry without it keeps the attempt's own.
    pub fn retry(
        &mut self,
        run: &str,
        node: Option<NodeKey>,
        fresh_definition: bool,
        dirs: &LayerDirs,
        commit: Option<String>,
    ) -> Result<(), Refusal> {
        let state = self.entry(run).and_then(|_| self.state_of(run))?;
        self.check_test_mode_rules(run)?;
        let status = RunStatus::of(&state);
        // A blocked step is retried from its start, in a new session.
        if !state.blocked.is_empty() && !state.is_over() {
            let blocked: Vec<NodeKey> = state.blocked.keys().cloned().collect();
            let key = match node {
                Some(key) if blocked.contains(&key) => key,
                Some(key) => {
                    return Err(Refusal::new(
                        RefusalKind::WrongState,
                        format!("The step {key} is not blocked."),
                        format!("Retry one of: {}.", key_list(&blocked)),
                    ));
                }
                None => match blocked.as_slice() {
                    [only] => only.clone(),
                    several => {
                        return Err(Refusal::new(
                            RefusalKind::SeveralFailed,
                            format!("Several steps are blocked: {}.", key_list(several)),
                            "Pick the one to retry.",
                        ));
                    }
                },
            };
            self.runtime.rerun(run, key).map_err(Refusal::from)?;
            self.note(run);
            return Ok(());
        }
        if status != RunStatus::Failed {
            return Err(wrong_state(status, "retry a step of"));
        }
        let definition = self
            .runtime
            .definition(run)
            .cloned()
            .ok_or_else(|| unknown_run(run))?;
        let failed = retry_set(&definition, &state, &self.runtime.run_limits(run));
        let key = match node {
            Some(key) if failed.contains(&key) => key,
            Some(key) => {
                return Err(Refusal::new(
                    RefusalKind::WrongState,
                    format!("The step {key} did not fail."),
                    format!("Retry one of: {}.", key_list(&failed)),
                ));
            }
            None => match failed.as_slice() {
                [] => {
                    return Err(Refusal::new(
                        RefusalKind::WrongState,
                        "No step of this run can be retried.",
                        "Restart it instead (workflow: restart).",
                    ));
                }
                [only] => only.clone(),
                several => {
                    return Err(Refusal::new(
                        RefusalKind::SeveralFailed,
                        format!("Several steps failed: {}.", key_list(several)),
                        "Pick the one to retry.",
                    ));
                }
            },
        };
        if fresh_definition {
            self.reload_definition(run, &definition, &state, dirs, commit)?;
        }
        self.runtime.rerun(run, key).map_err(Refusal::from)?;
        self.note(run);
        Ok(())
    }

    /// Reruns the failed `key` of `run` on the definition read fresh from `dirs`, whose project
    /// layer was read at `commit`: a [`Self::retry`] with `fresh_definition` and an explicit
    /// commit, which the attempt records as its `definition_commit`. Every other result is kept.
    /// Only a run that is still Failed is rerun; one whose new graph drops a completed node is
    /// refused with the reason and the restart offer (`workflow: restart`).
    pub fn retry_fresh_at(
        &mut self,
        run: &str,
        key: NodeKey,
        dirs: &LayerDirs,
        commit: Option<String>,
    ) -> Result<(), Refusal> {
        let status = self.status_of(run)?;
        if status != RunStatus::Failed {
            return Err(wrong_state(status, "rerun a step of"));
        }
        self.retry(run, Some(key), true, dirs, commit)
    }

    /// Starts `run` over as a new attempt: the latest definition, a fresh run worktree and
    /// branch, the same todo and inputs, and no earlier results. An attempt still active is
    /// cancelled first; earlier attempts stay on disk. The run keeps its id and its one record.
    /// `commit` is the commit the project layer of `dirs` was read from; the new attempt records
    /// it when the definition comes from that layer.
    pub fn restart(
        &mut self,
        run: &str,
        dirs: &LayerDirs,
        commit: Option<String>,
    ) -> Result<RunId, Refusal> {
        let index = self.index(run)?;
        self.refuse_moving(&self.runs[index].dir)?;
        self.check_test_mode_rules(run)?;
        let status = self.status_of(run)?;
        if status == RunStatus::Succeeded {
            return Err(wrong_state(status, "restart"));
        }
        if !status.is_active() {
            let task = self.runs[index].task_id.clone();
            // A run with no task holds no task, so no other run refuses it.
            if !task.is_empty() && self.active_run_id(&task).is_some() {
                if let Some(refusal) = self.active_refusal(&task, None) {
                    return Err(refusal);
                }
            }
        }
        let name = self.runs[index].record.workflow.clone();
        let validation = self
            .settings
            .validation_context(&self.wiring)
            .with_needs(self.needs.clone());
        let (resolved, definition) = load_definition(dirs, &name, validation, None)?;
        let attempt = self.runs[index].attempt() + 1;
        let checkout = self.runs[index].task.clone();
        // A snapshot is read, never made, and a work directory is the run's own: the new attempt
        // runs in the same one.
        let worktree = if self.runs[index].setup.branchless() {
            self.runs[index].worktree.clone()
        } else if let Some((repo, group_branch)) = group_run_of(&self.runs[index].record) {
            // A group run's new attempt is cut from the group branch as the remote has it now.
            let slug = checkout.slug.clone();
            self.worktrees
                .group_run(&repo, &slug, &group_branch, run, attempt, &self.settings)
                .map_err(|error| group_tree_refusal(&group_branch, error))?
        } else {
            check_repo_sources(&self.runs[index].record.repos)?;
            self.create_worktree(&checkout, run, attempt)?
        };
        // The further repositories get fresh run worktrees too, from the task's own trees the
        // first attempt recorded; the primary keeps its name.
        let primary_repo = self.runs[index]
            .setup
            .trees
            .first()
            .map(|tree| tree.repo.clone())
            .unwrap_or_default();
        let repos = self.runs[index].record.repos.clone();
        let trees = if self.runs[index].setup.branchless() {
            Vec::new()
        } else {
            self.fresh_repo_trees(&checkout, run, attempt, &primary_repo, &worktree, &repos)?
        };
        let old_definition = self.runtime.definition(run).cloned();
        let old_loop_bound = self.runtime.run_limits(run).loop_bound;
        let old_attempt_dir = self.runs[index].attempt_dir();
        if status.is_active() {
            self.runtime.cancel(run).map_err(Refusal::from)?;
        }
        // A restarted run is no longer waiting for its start check.
        self.gated.remove(run);
        self.runtime.remove(run);
        let mut entry = self.runs.remove(index);
        let (old_record, old_worktree, old_rev, old_trees) = (
            entry.record.clone(),
            entry.worktree.clone(),
            entry.rev,
            entry.setup.trees.clone(),
        );
        entry.worktree = worktree;
        entry.setup.trees = trees;
        entry.record.layer = resolved.layer.label().to_string();
        // A rebalancer reads the master its start pinned whatever layer defines it.
        let commit =
            commit.filter(|_| resolved.layer == Layer::Project || is_rebalancer(&definition));
        let result = self.begin_attempt(
            &mut entry,
            attempt,
            &resolved.dir,
            definition,
            now().to_string(),
            commit,
            None,
        );
        if result.is_err() {
            // Put the old attempt back so the run does not drop out.
            entry.record = old_record;
            entry.worktree = old_worktree;
            entry.rev = old_rev;
            entry.setup.trees = old_trees;
            self.runtime.remove(run);
            if let Some(definition) = old_definition {
                self.runtime
                    .add(RunSpec {
                        id: run.to_string(),
                        definition,
                        attempt_dir: old_attempt_dir,
                        loop_bound: old_loop_bound,
                    })
                    .ok();
                self.runtime.set_started_by(run, entry.record.started_by);
                self.runtime.set_unattended(
                    run,
                    entry.record.unattended.is_some_and(|choice| choice.value),
                );
                self.runtime.bind(run, entry.binding());
            }
        }
        self.runs.insert(index, entry);
        result?;
        self.note(run);
        Ok(run.to_string())
    }

    /// Approves the open gate of `key`. `edit` sets one output field of the held result first,
    /// checked against the node's output schema.
    pub fn approve(
        &mut self,
        run: &str,
        key: &NodeKey,
        edit: Option<(String, Value)>,
    ) -> Result<(), Refusal> {
        let state = self.open_gate(run, key)?;
        if edit.is_some() && state.person_only_gates.contains(key) {
            return Err(start_gate_as_is());
        }
        let edit = match edit {
            Some((field, value)) => Some(self.checked_edit(run, key, &state, field, value)?),
            None => None,
        };
        self.runtime
            .close_gate(run, key.clone(), BY_PERSON, edit, None)
            .map_err(Refusal::from)?;
        self.note(run);
        Ok(())
    }

    /// Sends the open gate of `key` back: the node reruns with `comment` appended to its prompt
    /// under "Revision requested:" with its previous result ([`Lifecycle::prompt_for`]).
    pub fn revise(&mut self, run: &str, key: &NodeKey, comment: String) -> Result<(), Refusal> {
        if self.open_gate(run, key)?.person_only_gates.contains(key) {
            return Err(start_gate_as_is());
        }
        let comment = comment.trim().to_string();
        if comment.is_empty() {
            return Err(Refusal::new(
                RefusalKind::WrongState,
                "A revision needs a comment.",
                "Say what to change.",
            ));
        }
        self.runtime
            .close_gate(run, key.clone(), BY_PERSON, None, Some(comment))
            .map_err(Refusal::from)?;
        self.note(run);
        Ok(())
    }

    /// Cancels the start gate of a built-in's `key`: the key fails with `GateCancelled`, never
    /// retried ([`Runtime::cancel_gate`]).
    pub fn cancel_gate(&mut self, run: &str, key: &NodeKey) -> Result<(), Refusal> {
        self.open_gate(run, key)?;
        self.runtime
            .cancel_gate(run, key.clone())
            .map_err(Refusal::from)?;
        self.note(run);
        Ok(())
    }

    /// Refuses closing the gate of `key` for a peer that cannot attest a person (`attested`
    /// false) when the gate is a built-in's start gate: only a person at a window approves it.
    pub fn refuse_unattested(
        &self,
        run: &str,
        key: &NodeKey,
        attested: bool,
    ) -> Result<(), Refusal> {
        refuse_unattested(&self.state_of(run)?, key, attested)
    }

    /// The prompt the next try of `key` gets from `base`: when the last decision on its gate was
    /// a revision, the comment and the previous result follow under "Revision requested:".
    pub fn prompt_for(&self, run: &str, key: &NodeKey, base: &str) -> String {
        match self.state(run) {
            Some(state) => prompt_with_revision(&state, key, base),
            None => base.to_string(),
        }
    }

    /// The shell command that resumes the agent session of `key` (or of the last node with a
    /// session) in its worktree: `claude --resume <id>`.
    pub fn resume_command(&self, run: &str, key: Option<&NodeKey>) -> Result<String, Refusal> {
        let entry = self.entry(run)?;
        let state = self.state_of(run)?;
        let definition = self
            .runtime
            .definition(run)
            .ok_or_else(|| unknown_run(run))?;
        let finished = state
            .finished
            .iter()
            .rev()
            .filter(|finished| key.is_none_or(|key| &finished.key == key))
            .find(|finished| finished.session_id.is_some())
            .ok_or_else(|| {
                Refusal::new(
                    RefusalKind::NoSession,
                    "No agent session of this run has been recorded yet.",
                    "Wait for an agent node to finish a try.",
                )
            })?;
        let session = finished.session_id.as_deref().unwrap_or_default();
        let kind = definition
            .node(&finished.key.node)
            .map(|node| agent_of(definition, node))
            .unwrap_or(AgentKind::Claude);
        // Every key of a run on a snapshot or in a work directory ran in that one tree.
        let directory = match finished.key.branch.last() {
            Some((fan, index)) if !entry.setup.branchless() => {
                branch_worktree_path(&entry.worktree.run_dir, fan, *index)
            }
            _ => entry.worktree.path.clone(),
        };
        let resume = match kind {
            AgentKind::Claude => format!("claude --resume {}", shell_quote(session)),
        };
        Ok(format!(
            "cd {} && {resume}",
            shell_quote(&directory.to_string_lossy())
        ))
    }

    fn active_refusal(&self, task_id: &str, reported: Option<ActiveRun>) -> Option<Refusal> {
        let own = self.active_run_id(task_id);
        let active = reported.or_else(|| self.active_run(task_id))?;
        let at = if active.step.is_empty() {
            String::new()
        } else {
            format!(" at node {}", active.step)
        };
        let mut refusal = Refusal::new(
            RefusalKind::ActiveRun,
            format!(
                "This task already has an active workflow: {}, {}{at}. A task runs one \
                 workflow at a time.",
                active.workflow, active.status
            ),
            "Resume it, or cancel it first.",
        );
        if let Some(id) = own {
            refusal.offers = vec![Offer::Resume(id.clone()), Offer::Cancel(id)];
        }
        Some(refusal)
    }

    fn create_worktree(
        &mut self,
        checkout: &TaskCheckout,
        run: &str,
        attempt: u32,
    ) -> Result<RunWorktree, Refusal> {
        self.worktrees
            .create(checkout, run, attempt, &self.settings)
            .map_err(worktree_refusal)
    }

    /// The trees of attempt `attempt` of a task run in fresh worktrees: none for a task in one
    /// repository (`repos` empty); else the run worktree `primary` of `primary_repo`, then a run
    /// worktree of each repository of `repos`, made from the task's own tree there as the
    /// primary's is ([`worktrees::create_run`]), in a run directory of its own named for the
    /// repository. A refusal removes every tree made for the attempt, the primary's included, so
    /// nothing is left behind ([`RunWorktrees::discard`]).
    fn fresh_repo_trees(
        &mut self,
        checkout: &TaskCheckout,
        run: &str,
        attempt: u32,
        primary_repo: &str,
        primary: &RunWorktree,
        repos: &[RepoTree],
    ) -> Result<Vec<RepoTree>, Refusal> {
        if repos.is_empty() {
            return Ok(Vec::new());
        }
        let mut made = vec![(checkout.clone(), primary.clone())];
        let result = self.further_repo_trees(checkout, run, attempt, repos, &mut made);
        match result {
            Ok(further) => {
                let mut trees = vec![RepoTree {
                    repo: primary_repo.to_string(),
                    path: primary.path.clone(),
                    branch: primary.branch.clone(),
                }];
                trees.extend(further);
                Ok(trees)
            }
            Err(refusal) => {
                for (task, tree) in made.iter().rev() {
                    if let Err(error) = self.worktrees.discard(task, tree) {
                        log::warn!(
                            "removing the run worktree {} of a refused start: {error}",
                            tree.path.display()
                        );
                    }
                }
                Err(refusal)
            }
        }
    }

    /// The run worktree of each repository of `repos` for [`Self::fresh_repo_trees`]; each one
    /// made is pushed to `made` with the task checkout it was made from.
    fn further_repo_trees(
        &mut self,
        checkout: &TaskCheckout,
        run: &str,
        attempt: u32,
        repos: &[RepoTree],
        made: &mut Vec<(TaskCheckout, RunWorktree)>,
    ) -> Result<Vec<RepoTree>, Refusal> {
        let mut trees = Vec::new();
        for source in repos {
            let task = TaskCheckout {
                slug: format!("{}-{}", checkout.slug, source.repo),
                worktree: Some(source.path.clone()),
                branch: Some(source.branch.clone()),
            };
            let tree = self
                .worktrees
                .create(&task, run, attempt, &self.settings)
                .map_err(|error| match error {
                    WorktreeError::NotStarted => Refusal::new(
                        RefusalKind::NoTaskWorktree,
                        format!("This task has no worktree in {}.", source.repo),
                        "Start the task again so each of its repositories gets its worktree.",
                    ),
                    error => {
                        let mut refusal = worktree_refusal(error);
                        refusal.message = format!("{}: {}", source.repo, refusal.message);
                        refusal
                    }
                })?;
            trees.push(RepoTree {
                repo: source.repo.clone(),
                path: tree.path.clone(),
                branch: tree.branch.clone(),
            });
            made.push((task, tree));
        }
        Ok(trees)
    }

    /// The first attempt's run worktree in the lane's tree at `path`.
    fn lane_worktree(
        &mut self,
        checkout: &TaskCheckout,
        run: &str,
        path: &Path,
        common_dir: Option<&Path>,
    ) -> Result<RunWorktree, Refusal> {
        self.worktrees
            .lane(checkout, run, 1, path, common_dir, &self.settings)
            .map_err(worktree_refusal)
    }

    /// Writes attempt `n` of `entry` (the definition copy, `run.toml`) and hands it to the
    /// runtime.
    fn begin_attempt(
        &mut self,
        entry: &mut RunEntry,
        n: u32,
        source: &Path,
        definition: Definition,
        created: String,
        definition_commit: Option<String>,
        start_at: Option<&str>,
    ) -> Result<(), Refusal> {
        let start = resolve_start_at(&definition, Some(source), start_at);
        let attempt_dir = attempt_dir(&entry.dir, n);
        let loop_bound = self.settings.limits.loop_bound;
        let copy = definition_copy_dir(&attempt_dir, 0);
        copy_dir(source, &copy).map_err(Refusal::io)?;
        write_schemas(&attempt_dir, 0, &definition).map_err(Refusal::io)?;
        entry.record.attempts.push(Attempt {
            n,
            created,
            definition_hash: hash_dir(&copy),
            definition_commit,
            worktree: entry.worktree.path.to_string_lossy().into_owned(),
            branch: entry.worktree.branch.clone(),
            git_dir: Some(entry.worktree.git_dir.to_string_lossy().into_owned())
                .filter(|git_dir| !git_dir.is_empty()),
            loop_bound: Some(loop_bound),
            trees: entry.setup.trees.clone(),
            bongos_version: Some(self.bongos_version.clone()),
        });
        entry.rev = 0;
        write_record(&entry.dir, &entry.record).map_err(Refusal::io)?;
        self.runtime
            .add(RunSpec {
                id: entry.id.clone(),
                definition,
                attempt_dir,
                loop_bound,
            })
            .map_err(Refusal::from)?;
        self.runtime
            .record_start_at(&entry.id, &start)
            .map_err(Refusal::from)?;
        self.runtime
            .set_started_by(&entry.id, entry.record.started_by);
        self.runtime.set_unattended(
            &entry.id,
            entry.record.unattended.is_some_and(|choice| choice.value),
        );
        self.runtime.bind(&entry.id, entry.binding());
        Ok(())
    }

    /// Copies the latest definition to the next `definition/<rev>/` and continues the run on
    /// it; refused (and the copy removed) when it would lose a completed result.
    fn reload_definition(
        &mut self,
        run: &str,
        current: &Definition,
        state: &RunState,
        dirs: &LayerDirs,
        commit: Option<String>,
    ) -> Result<(), Refusal> {
        let index = self.index(run)?;
        let name = self.runs[index].record.workflow.clone();
        let validation = self
            .settings
            .validation_context(&self.wiring)
            .with_needs(self.needs.clone());
        let (resolved, _) = load_definition(dirs, &name, validation, None)?;
        let rev = self.runs[index].rev + 1;
        let copy = definition_copy_dir(&self.runs[index].attempt_dir(), rev);
        // `rev` is one past the log's current revision, so a directory here is the leftover of a
        // reload that crashed before `DefinitionReloaded`; nothing references it.
        if copy.exists() {
            fs::remove_dir_all(&copy).map_err(Refusal::io)?;
        }
        copy_dir(&resolved.dir, &copy).map_err(Refusal::io)?;
        let record = self.runs[index].record.clone();
        let fresh = read_definition(&copy)
            .map_err(Refusal::io)
            .map(|mut fresh| {
                self.reapply_start_overrides(&mut fresh, &record);
                fresh
            });
        let checked = fresh.and_then(|fresh| {
            check_fresh_retry(current, &fresh, state)
                .map(|()| fresh)
                .map_err(|refusal| {
                    Refusal::new(
                        RefusalKind::FreshDefinition,
                        refusal.to_string(),
                        "(workflow: restart)",
                    )
                })
        });
        let attempt_dir = self.runs[index].attempt_dir();
        let fresh = match checked {
            Ok(fresh) => write_schemas(&attempt_dir, rev, &fresh)
                .map(|()| fresh)
                .map_err(Refusal::io),
            Err(refusal) => Err(refusal),
        };
        let fresh = match fresh {
            Ok(fresh) => fresh,
            Err(refusal) => {
                fs::remove_dir_all(&copy).ok();
                fs::remove_dir_all(attempt_dir.join("schemas").join(rev.to_string())).ok();
                return Err(refusal);
            }
        };
        self.runtime
            .reload_definition(run, fresh, rev)
            .map_err(Refusal::from)?;
        self.runs[index].rev = rev;
        // The attempt now reads the definition of the commit it was just copied from; a layer
        // that is not a repository's leaves the attempt's own commit as it was.
        let entry = &mut self.runs[index];
        if let Some(commit) = commit.filter(|_| resolved.layer == Layer::Project) {
            let number = entry.attempt();
            if let Some(attempt) = entry
                .record
                .attempts
                .iter_mut()
                .find(|attempt| attempt.n == number)
            {
                attempt.definition_commit = Some(commit);
                write_record(&entry.dir, &entry.record).map_err(Refusal::io)?;
            }
        }
        Ok(())
    }

    fn checked_edit(
        &self,
        run: &str,
        key: &NodeKey,
        state: &RunState,
        field: String,
        value: Value,
    ) -> Result<Value, Refusal> {
        let definition = self
            .runtime
            .definition(run)
            .ok_or_else(|| unknown_run(run))?;
        let node = definition.node(&key.node).ok_or_else(|| unknown_run(run))?;
        if !node
            .schema
            .fields()
            .iter()
            .any(|output| output.name == field)
        {
            return Err(Refusal::new(
                RefusalKind::InvalidEdit,
                format!("Node '{}' has no output field '{field}'.", key.node),
                format!(
                    "Edit one of: {}.",
                    node.schema
                        .fields()
                        .iter()
                        .map(|output| output.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ));
        }
        let held = state
            .last_finish(key)
            .and_then(|finished| finished.result.clone());
        let Some(Value::Object(mut result)) = held else {
            return Err(Refusal::new(
                RefusalKind::InvalidEdit,
                format!("Node '{}' has no result to edit yet.", key.node),
                "Approve without an edit.",
            ));
        };
        result.insert(field.clone(), value.clone());
        schema::check(&node.schema, &Value::Object(result)).map_err(|detail| {
            Refusal::new(
                RefusalKind::InvalidEdit,
                format!(
                    "The new '{field}' does not fit the output of '{}': {detail}.",
                    key.node
                ),
                "Give a value of the field's type.",
            )
        })?;
        let mut edit = serde_json::Map::new();
        edit.insert(field, value);
        Ok(Value::Object(edit))
    }

    fn open_gate(&self, run: &str, key: &NodeKey) -> Result<RunState, Refusal> {
        let state = self.entry(run).and_then(|_| self.state_of(run))?;
        if !state.open_gates.contains_key(key) {
            return Err(Refusal::new(
                RefusalKind::NoGate,
                format!("No gate is open at {key}."),
                "Act on the gate the run is waiting at.",
            ));
        }
        Ok(state)
    }

    /// Drops the todo of `run`'s record, as a test of a record that names none.
    #[cfg(test)]
    pub(crate) fn clear_todo_for_test(&mut self, run: &str) {
        let index = self.index(run).unwrap();
        self.runs[index].record.todo = None;
    }

    fn index(&self, run: &str) -> Result<usize, Refusal> {
        self.runs
            .iter()
            .position(|entry| entry.id == run)
            .ok_or_else(|| unknown_run(run))
    }

    fn entry(&self, run: &str) -> Result<&RunEntry, Refusal> {
        self.index(run).map(|index| &self.runs[index])
    }

    fn state_of(&self, run: &str) -> Result<RunState, Refusal> {
        self.state(run).ok_or_else(|| unknown_run(run))
    }

    fn status_of(&self, run: &str) -> Result<RunStatus, Refusal> {
        self.entry(run)?;
        self.status(run).ok_or_else(|| unknown_run(run))
    }

    /// Queues a `Changed` event for `run` when its status or its set of open gates changed since
    /// the last one.
    fn note(&mut self, run: &str) {
        let (Some(state), Ok(entry)) = (self.state(run), self.entry(run)) else {
            return;
        };
        let status = RunStatus::of(&state);
        let gates: BTreeSet<NodeKey> = state.open_gates.keys().cloned().collect();
        let task_id = entry.task_id.clone();
        let seen = self.decisions_seen.entry(run.to_string()).or_default();
        // A retry's new attempt starts its replayed state afresh: its decisions are new too.
        if state.decisions.len() < *seen {
            *seen = 0;
        }
        for decision in &state.decisions[*seen..] {
            self.new_decisions.push(NewDecision {
                run: run.to_string(),
                task_id: task_id.clone(),
                decision: decision.clone(),
            });
        }
        *seen = state.decisions.len();
        if self.statuses.get(run) != Some(&(status, gates.clone())) {
            self.statuses.insert(run.to_string(), (status, gates));
            self.events.push(WorkflowEvent::Changed {
                run: run.to_string(),
                task_id,
                state: status,
            });
        }
    }

    fn note_all(&mut self) {
        let ids: Vec<RunId> = self.runs.iter().map(|entry| entry.id.clone()).collect();
        for id in ids {
            self.note(&id);
        }
    }
}

/// The todo a run completes: `index` when it names an open todo, else with no index the first
/// open one.
pub fn open_todo(task: &Task, index: Option<usize>) -> Option<(usize, &bongos_work_model::Todo)> {
    let todos = &task.file.as_ref()?.todos;
    match index {
        Some(index) => todos
            .get(index)
            .filter(|todo| todo.state == TodoState::Open)
            .map(|todo| (index, todo)),
        None => todos
            .iter()
            .enumerate()
            .find(|(_, todo)| todo.state == TodoState::Open),
    }
}

/// The directory under a run's tree that seed files go in.
const SEED_DIR: &str = ".bongos-heal";

fn seed_gate_refusal() -> Refusal {
    Refusal::new(
        RefusalKind::BadRequest,
        "A run with seed files cannot wait for a start preflight, which makes its tree later.",
        "Start it with no seed files.",
    )
}

/// Refuses a request whose seed files cannot be honored: one on a snapshot, or with a path that
/// is empty, absolute, or holds anything but plain names (`..`, `.`), or that is the `.gitignore`
/// the directory keeps. Writes nothing.
fn check_seed_files(request: &StartRequest) -> Result<(), Refusal> {
    if request.seed_files.is_empty() {
        return Ok(());
    }
    if matches!(request.tree, RunTree::Snapshot { .. }) {
        return Err(Refusal::new(
            RefusalKind::BadRequest,
            "A run on a snapshot cannot have seed files: the snapshot is read-only.",
            "Start it in a tree the run may write, or with no seed files.",
        ));
    }
    for path in request.seed_files.keys() {
        let plain = !path.is_empty()
            && Path::new(path)
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_)));
        if !plain || path == ".gitignore" {
            return Err(Refusal::new(
                RefusalKind::BadRequest,
                format!(
                    "The seed file path '{path}' must be a relative path of plain names inside {SEED_DIR}/."
                ),
                "Name a path with no `..`, no leading `/` and not `.gitignore`.",
            ));
        }
    }
    Ok(())
}

/// Writes the seed files under `<tree>/.bongos-heal/`, with a `.gitignore` of `*` there. Nothing
/// is written when there are no files.
fn write_seed_files(files: &BTreeMap<String, String>, tree: &Path) -> Result<(), Refusal> {
    if files.is_empty() {
        return Ok(());
    }
    let root = tree.join(SEED_DIR);
    let write = || -> std::io::Result<()> {
        fs::create_dir_all(&root)?;
        fs::write(root.join(".gitignore"), "*\n")?;
        for (path, contents) in files {
            let target = root.join(path);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(target, contents)?;
        }
        Ok(())
    };
    write().map_err(|error| {
        Refusal::new(
            RefusalKind::Io,
            format!(
                "Could not write the seed files in {}: {error}.",
                root.display()
            ),
            "Check the run's tree, then try again.",
        )
    })
}

fn unsupported(message: &str) -> Refusal {
    Refusal::new(RefusalKind::Unsupported, message, "")
}

/// The repository checkout and group branch of a group run: a task start whose task is a
/// branch-owning group and whose tree is `RunTree::Fresh` on a repository, based on exactly that
/// group's branch, with no branch to merge into. `None` for every other start.
pub(crate) fn group_run_tree(request: &StartRequest, tree: &WorkTree) -> Option<(PathBuf, String)> {
    let (
        RunTree::Fresh {
            repo: Some(repo),
            base: Some(base),
            merge_into: None,
        },
        StartSubject::Task { id, .. },
    ) = (&request.tree, &request.subject)
    else {
        return None;
    };
    let declared = tree
        .task_by_id(id)?
        .file
        .as_ref()?
        .group_branch
        .as_deref()?;
    let name = declared.name.trim();
    (!name.is_empty() && name == base).then(|| (repo.clone(), base.clone()))
}

/// The repository checkout and group branch of a group run's record ([`Lifecycle::start_group`]):
/// a task run with no todo, on a repository tree with no branch to merge into.
pub(crate) fn group_run_of(record: &RunToml) -> Option<(PathBuf, String)> {
    match (&record.subject, &record.tree, &record.todo) {
        (
            RunSubject::Task { .. },
            Some(RunTreeRecord::Repository {
                repo,
                base,
                merge_into: None,
            }),
            None,
        ) => Some((repo.clone(), base.clone())),
        _ => None,
    }
}

/// The refusal of a group run whose tree was not made.
fn group_tree_refusal(group_branch: &str, error: WorktreeError) -> Refusal {
    match error {
        WorktreeError::NotStarted => Refusal::new(
            RefusalKind::BadRequest,
            "The group run names a repository that is not a directory here.",
            "Name a checkout of the group's repository this machine has.",
        ),
        WorktreeError::Remote(error) => Refusal::new(
            RefusalKind::Io,
            format!("The group branch {group_branch} could not be read from the remote: {error}."),
            "Check the remote and the group branch, then start the group run again.",
        ),
        other => worktree_refusal(other),
    }
}

/// The slug of the project whose tree holds task `task_id`; `None` for a one-off or an unknown
/// task.
fn project_of(tree: &WorkTree, task_id: &str) -> Option<String> {
    tree.projects
        .iter()
        .find(|project| {
            project
                .task
                .walk()
                .iter()
                .any(|task| task.id() == Some(task_id))
        })
        .map(|project| project.slug.clone())
}

/// Whether a node of `definition` uses the rebalancer's verify built-in: such a definition is the
/// rebalancer, however it is named and whoever starts it.
pub(crate) fn is_rebalancer(definition: &Definition) -> bool {
    definition.nodes.iter().any(|node| {
        node.use_node
            .as_ref()
            .is_some_and(|used| used.value == bongos_workflow_model::validate::REBALANCE_VERIFY)
    })
}

/// Whether a node of `definition` uses the `merge` built-in.
fn has_merge_node(definition: &Definition) -> bool {
    definition.nodes.iter().any(|node| {
        node.use_node
            .as_ref()
            .is_some_and(|used| used.value == "merge")
    })
}

/// Whether the workflow a project start names is a rebalancer, resolved from `dirs` as the start
/// will resolve it (an unreadable definition is the start's own refusal, so `false` here).
pub(crate) fn names_rebalancer(
    dirs: &LayerDirs,
    request: &StartRequest,
    checks: &dyn StartChecks,
) -> bool {
    request.workflow.as_deref().is_some_and(|name| {
        load_definition(dirs, name, checks.validation(), Some(checks))
            .is_ok_and(|(_, definition)| is_rebalancer(&definition))
    })
}

/// A dispatcher is never started as a task run: it has no nodes for the scheduler to drive, and
/// it starts only as a project run (the lanes' dispatcher run), which does not call this.
fn refuse_dispatcher(name: &str, definition: &Definition) -> Result<(), Refusal> {
    if definition.dispatcher {
        return Err(Refusal::new(
            RefusalKind::Unsupported,
            format!("Workflow '{name}' is a dispatcher; it is not started as a run."),
            "Pick another workflow.",
        ));
    }
    Ok(())
}

/// The inputs of a start, resolved for `task` (none for a project subject): refused when one
/// reads a task the run does not have, or when a required one has no value.
fn start_inputs(
    name: &str,
    definition: &Definition,
    task: Option<&Task>,
    tree: &WorkTree,
    todo: Option<usize>,
    overrides: &BTreeMap<String, InputValue>,
    merge_method: Option<&str>,
) -> Result<Vec<bongos_workflow_model::inputs::Input>, Refusal> {
    let inputs = bongos_workflow_model::resolve_declared(
        definition,
        task,
        tree,
        todo,
        overrides,
        merge_method,
    )
    .map_err(|error| {
        Refusal::new(
            RefusalKind::NeedsTask,
            error.to_string(),
            "Start it on a task, or pick a workflow that does not read one.",
        )
    })?;
    if let Some(missing) = inputs.iter().find(|input| input.missing) {
        let fix = if task.is_some() {
            "Fill it in on the task, or give it when starting."
        } else {
            "Give it when starting."
        };
        return Err(Refusal::new(
            RefusalKind::MissingInput,
            format!(
                "Workflow '{name}' needs the input '{}' (from {}), which has no value.",
                missing.name, missing.source
            ),
            fix,
        ));
    }
    Ok(inputs)
}

/// Resolves and checks the definition `name` against `base` (the settings' context, so
/// `programs.allow_network = false` refuses a network entry at every start, restart and fresh
/// retry): refused when unknown or when it has errors. With `checks` that know a CLI's MCP
/// servers, validation leaves that CLI's servers to the start's own MCP check, which comes later
/// in the refusal order; otherwise validation reports them.
fn load_definition(
    dirs: &LayerDirs,
    name: &str,
    base: ValidationContext,
    checks: Option<&dyn StartChecks>,
) -> Result<(bongos_workflow_model::Resolved, Definition), Refusal> {
    let resolved = definitions::find_definition(dirs, Some(name)).map_err(|error| match error {
        DefinitionError::NotFound(_) | DefinitionError::NoDefinitions => Refusal::new(
            RefusalKind::UnknownWorkflow,
            format!("No workflow is named '{name}'."),
            "Check the name, or create it (workflow: new).",
        ),
        other => Refusal::io(other),
    })?;
    let report = definitions::check_definition_in(&resolved, base, |definition, context| {
        let Some(checks) = checks else {
            return;
        };
        for node in &definition.nodes {
            let kind = agent_of(definition, node);
            if checks.mcp_servers(kind).is_none() {
                continue;
            }
            let tools = allowed_tools(definition, node);
            let servers = context.mcp_servers.entry(kind).or_default();
            servers.extend(
                mcp::allowed_servers(&tools)
                    .into_iter()
                    .map(|(server, _)| server),
            );
        }
    });
    let errors = report.error_count();
    if errors > 0 {
        let first = report.first_error();
        let plural = if errors == 1 { "error" } else { "errors" };
        return Err(Refusal::new(
            RefusalKind::Invalid,
            format!(
                "Workflow '{name}' has {errors} {plural}: {}.",
                first.unwrap_or_default()
            ),
            "Fix the definition (workflow: validate lists them).",
        ));
    }
    let definition = read_definition(&resolved.dir).map_err(Refusal::io)?;
    Ok((resolved, definition))
}

pub(crate) fn read_definition(dir: &Path) -> Result<Definition, String> {
    let file = dir.join(DEFINITION_FILE);
    let text = fs::read_to_string(&file).map_err(|error| format!("{}: {error}", file.display()))?;
    let mut definition = parse(&text).map_err(|error| error.to_string())?;
    // A node with `output_schema` takes its fields and its compiled schema from the file in `dir`.
    for node in &mut definition.nodes {
        if node.output_schema.is_some() && node.output.is_empty() {
            let schema = bongos_workflow_model::document(node, dir)
                .map_err(|diagnostic| diagnostic.message)?;
            node.output = schema.fields().to_vec();
            node.schema = std::sync::Arc::new(schema);
        }
    }
    Ok(definition)
}

/// The agent CLIs, the interpreter and the MCP servers the definition needs, in that order.
fn check_machine(definition: &Definition, checks: &dyn StartChecks) -> Result<(), Refusal> {
    let agents: Vec<(&Node, AgentKind)> = definition
        .nodes
        .iter()
        .filter(|node| node.kind.value == NodeKind::Agent)
        .map(|node| (node, agent_of(definition, node)))
        .collect();
    let mut checked = BTreeSet::new();
    for (node, kind) in &agents {
        if !checked.insert(*kind) {
            continue;
        }
        if let Err(fix) = checks.agent(*kind) {
            return Err(Refusal::new(
                RefusalKind::AgentUnavailable,
                format!(
                    "Node '{}' needs {}, which cannot run.",
                    node.name,
                    agent_label(*kind)
                ),
                fix,
            ));
        }
    }
    if let Some(node) = definition
        .nodes
        .iter()
        .find(|node| node.kind.value == NodeKind::Program && node.use_node.is_none())
        && let Err(fix) = checks.interpreter()
    {
        return Err(Refusal::new(
            RefusalKind::InterpreterMissing,
            format!(
                "Node '{}' needs a program interpreter, which is missing.",
                node.name
            ),
            fix,
        ));
    }
    let exclude = checks.mcp_exclude();
    for (node, kind) in &agents {
        let Some(installed) = checks.mcp_servers(*kind) else {
            continue;
        };
        let tools = allowed_tools(definition, node);
        if let Err(failure) = mcp::check_start(*kind, None, &tools, &installed, &exclude) {
            return Err(Refusal::new(
                RefusalKind::McpServerMissing,
                format!("Node '{}' cannot use an MCP server it allows.", node.name),
                failure.detail,
            ));
        }
    }
    Ok(())
}

/// The tools a node allows: its own, else `[defaults]`.
fn allowed_tools(definition: &Definition, node: &Node) -> Vec<String> {
    node.settings
        .allowed_tools
        .clone()
        .or_else(|| definition.defaults.allowed_tools.clone())
        .unwrap_or_default()
}

/// The agent a node runs: its own, then `[defaults]`, then Claude.
pub fn agent_of(definition: &Definition, node: &Node) -> AgentKind {
    node.settings
        .agent
        .or(definition.defaults.agent)
        .unwrap_or(AgentKind::Claude)
}

fn agent_label(kind: AgentKind) -> &'static str {
    match kind {
        AgentKind::Claude => "Claude Code",
    }
}

fn wrong_state(status: RunStatus, verb: &str) -> Refusal {
    Refusal::new(
        RefusalKind::WrongState,
        format!("Cannot {verb} a run that is {}.", status.label()),
        "",
    )
}

fn key_list(keys: &[NodeKey]) -> String {
    keys.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The nodes a run is at, for its chip: the running, interrupted and gated nodes; else the node
/// it failed at; else the last node that finished.
pub fn step_names(state: &RunState) -> String {
    let mut names: Vec<&str> = Vec::new();
    for key in state
        .running
        .keys()
        .chain(state.interrupted.keys())
        .chain(state.open_gates.keys())
    {
        if !names.contains(&key.node.as_str()) {
            names.push(&key.node);
        }
    }
    if names.is_empty() {
        let failed = state
            .ended
            .as_ref()
            .and_then(|(_, failure)| failure.as_ref())
            .and_then(|failure| failure.node.as_ref());
        let last = state.finished.last().map(|finished| &finished.key);
        if let Some(key) = failed.or(last) {
            names.push(&key.node);
        }
    }
    names.join(", ")
}

/// The prompt the next try of `key` gets from `base` in `state`: when the last decision on its
/// gate was a revision, the comment and the previous result follow under "Revision requested:".
pub fn prompt_with_revision(state: &RunState, key: &NodeKey, base: &str) -> String {
    let last_gate = state
        .closed_gates
        .iter()
        .rev()
        .find(|gate| &gate.key == key);
    match last_gate
        .filter(|gate| gate.revises())
        .and_then(|gate| gate.comment.as_deref())
    {
        Some(comment) => {
            let previous = state
                .finished
                .iter()
                .rev()
                .find(|finished| &finished.key == key && finished.succeeded())
                .and_then(|finished| finished.result.as_ref());
            revision_prompt(base, comment, previous)
        }
        None => base.to_string(),
    }
}

/// `base`, then the comment under "Revision requested:" and the previous result.
pub fn revision_prompt(base: &str, comment: &str, previous: Option<&Value>) -> String {
    let mut prompt = base.trim_end().to_string();
    prompt.push_str("\n\n");
    prompt.push_str(REVISION_HEADING);
    prompt.push('\n');
    prompt.push_str(comment.trim());
    prompt.push('\n');
    if let Some(previous) = previous {
        prompt.push_str("\nYour previous result:\n");
        prompt.push_str(
            &serde_json::to_string_pretty(previous).unwrap_or_else(|_| previous.to_string()),
        );
        prompt.push('\n');
    }
    prompt
}

/// `text` in single quotes for a POSIX shell.
fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

fn write_record(run_dir: &Path, record: &RunToml) -> std::io::Result<()> {
    fs::create_dir_all(run_dir)?;
    let path = run_dir.join(RUN_FILE);
    let partial = run_dir.join(format!("{RUN_FILE}.partial"));
    fs::write(&partial, record.to_toml())?;
    fs::rename(partial, path)
}

/// Copies the directory `from` to `to`, which must not exist yet; symbolic links are skipped.
fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    if to.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("{} already exists", to.display()),
        ));
    }
    fs::create_dir_all(to)?;
    for item in fs::read_dir(from)? {
        let item = item?;
        let kind = item.file_type()?;
        let target = to.join(item.file_name());
        if kind.is_dir() {
            copy_dir(&item.path(), &target)?;
        } else if kind.is_file() {
            fs::copy(item.path(), target)?;
        }
    }
    Ok(())
}

/// A stable hash of the files under `dir` (FNV-1a over their relative paths and contents, in
/// path order), as `fnv1a64:<hex>`.
pub(crate) fn hash_dir(dir: &Path) -> String {
    fn walk(root: &Path, dir: &Path, files: &mut Vec<PathBuf>) {
        for item in fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = item.path();
            if path.is_dir() {
                walk(root, &path, files);
            } else if let Ok(relative) = path.strip_prefix(root) {
                files.push(relative.to_path_buf());
            }
        }
    }
    let mut files = Vec::new();
    walk(dir, dir, &mut files);
    let files = files
        .into_iter()
        .map(|file| {
            let bytes = fs::read(dir.join(&file)).unwrap_or_default();
            (file, bytes)
        })
        .collect();
    hash_files(files)
}

/// [`hash_dir`] of a directory holding `files` (relative paths and contents), in any order.
pub(crate) fn hash_files(mut files: Vec<(PathBuf, Vec<u8>)>) -> String {
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    for (file, bytes) in files {
        feed(file.to_string_lossy().as_bytes());
        feed(&[0]);
        feed(&bytes);
        feed(&[0]);
    }
    format!("fnv1a64:{hash:016x}")
}
