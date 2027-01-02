//! The engine runtime (feature 20, D12): the run loop over [`scheduler::step`], the run, session
//! and branch limits, the Queued state, halt, cancel, quit and the load after a relaunch.
//!
//! The runtime owns the live runs, each with its open `events.jsonl` (D5). [`Runtime::tick`] takes
//! the finished tries from the [`Runner`], appends them, then asks [`scheduler::step`] what each
//! executing run does next and carries it out, appending one event per command, until nothing
//! changes. The run state is never kept apart from the log: it is [`replay`] of the events.
//!
//! Limits ([`Limits`], from the `workflows` settings):
//! - Runs: at most `max_concurrent_runs` hand-started runs execute at once. The rest wait Queued
//!   in start order (a `Queued` event) and start when a slot frees. A lane's or a landing check's
//!   run is not counted and never waits for a slot ([`StartedBy::counts_toward_run_limit`]). A run
//!   held back ([`Runtime::hold_back`], a definition at its `instances`) waits Queued until it is
//!   let start. A run holds its slot while it has a process
//!   running or something to do now; gates, sleeping polls and Queued nodes hold no slot (D12), so
//!   a run whose only live work waits on those is parked and frees its slot. A parked run that has
//!   work again (a gate closed, a poll is due) waits for a slot behind the runs already queued,
//!   without a new `Queued` event. A run held for Kyle (ended, cancelled, halted, interrupted)
//!   holds none either.
//! - Sessions: the processes executing across all runs never exceed the session limit; the free
//!   count is the `free` of [`scheduler::step`]. Gates, sleeping polls and Queued runs hold none.
//! - Branches: the scheduler keeps a run's executing branches within `max_parallel_branches`.
//!
//! - Checks: a key of a `use = "checks"` program node holds no session slot (pools govern checks)
//!   and gets no time or output cap.
//!
//! Graph edits: a try whose typed result holds `graph_edits` fields is held at its end before it
//! is routed (it stays running with no process, so it holds no session or run slot) while the
//! engine lands each field through the graph edit sink ([`crate::graph_edits`]); its finish is
//! appended once every field landed, or it fails `GraphEditRefused`. A run that lands at its end
//! only stages each field (`GraphEditsStaged`); at its succeeded end the engine appends `Ending`
//! ([`Runtime::begin_ending`]) and lands them before it settles. Such a run stays held, never
//! queued: a quit does not interrupt it, and a load offers it to the engine again
//! ([`Runtime::take_settling`]) instead of queueing it.
//! Admission ([`NodeAdmission`], set with [`Runtime::set_admission`]): every start of a key asks
//! it first. `Go` starts it; `Wait` appends nothing, keeps the key in the run's `pool_waiting` (no
//! session slot, and a run with nothing else to do now is parked) and asks again at its next start
//! command, so a waiting key never has a `NodeStarted` and its try's time cap begins with its
//! process; `Refused` fails the try `pool request refused` like a runner's start failure. Every
//! end or stop of a try it let go, every wait the scheduler stops offering, and every hold of the
//! run for a person or its end is told to it. With none set every start goes.
//!
//! Built-ins: a key of a program node whose `use` is registered in [`BuiltinNodes`] is started,
//! polled and stopped through that built-in instead of the [`Runner`]; it is recorded with pid 0.
//!
//! Halt and cancel stop the run's processes through [`Runner::stop`], within 5 s (D12). Quit stops
//! every process and appends `Interrupted` with the keys in flight. [`Runtime::load`] never resumes
//! a run by itself: it stops processes a crash left behind (only those whose pid and start time
//! both match the record), marks a run with a started key and no finish interrupted, lets each
//! built-in clean up after its interrupted keys ([`BuiltinNode::recover`]), and gives an
//! interrupted, halted, ended, cancelled or held run no command until Kyle acts.
//!
//! Drain and hand-over: [`Runtime::drain`] starts no new node in any run and resolves once no
//! node process runs (gates and sleeping polls hold none; a checks key whose check was stopped
//! counts as parked once [`Runtime::checks_drained`] recorded it). [`Runtime::hand_over`] then
//! appends `HandedOver` to every live run and [`Runtime::unload`] drops runs without writing.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_hosted::fan::FinishedFile;
use bongos_unattended_model::enforcement::{PolicyStart, Proof};
use bongos_unattended_model::policy::Mode as PolicyMode;
use bongos_work_model::store::Project;
use bongos_workflow_model::inputs::Input;
use bongos_workflow_model::record::{
    JudgeVerdict, RoutedTry, RunningNode, StartedBy, VerifyOutcome, VerifyPhase,
};
use bongos_workflow_model::scheduler::Branch;
use bongos_workflow_model::start_at::StartAt;
use bongos_workflow_model::state_doc::FrozenBranch;
use bongos_workflow_model::unsandboxed::{self, Mode, Permit};
use bongos_workflow_model::{
    Budget, CannotArrive, ClearedBy, Command, DeferredStart, Definition, EnvEdit, EnvWait, Event,
    Failure, FailureReason, LaneRef, Limits, NodeKey, PrereqCleared, PrereqReport, PrereqWait,
    Reply, ResumeWhy, RunState, StopOptions, Tokens, WaitAction, WaitKey, Work, fan_width, record,
    replay, scheduler,
};
use futures::channel::oneshot;
use serde_json::Value;

use crate::WorkflowsSettings;
use crate::admission::{Admission, NodeAdmission, NodeWait};
use crate::builtin_nodes::{BuiltinNode, BuiltinNodes, BuiltinStart};
use crate::consent::{self, ConsentScope, Grant, InMemoryRunConsents, RunConsentStore};
use crate::env_waits::{NodeGo, StartGateQueue, WaitDue};
use crate::fan_placement::{self, FanNews, FanPlacement, FanSpec, Placed};
use crate::gate_policy::{
    BY_POLICY, GateClose, GateFacts, GateRuleSource, RunEndClose, UNATTENDED_REASON, closing_rule,
    run_end_close,
};
use crate::graph_edits::{
    GRAPH_EDITS_OFF, GraphEditReceipt, graph_edit_fields, refs_of_others, refused_detail,
    run_end_batches,
};
use crate::lifecycle::BY_PERSON;
use crate::process::{OrphanOutcome, ProcessRecord, kill_orphans};
use crate::reports::{self, Deletions, UnattendedRules};
use crate::token_policy::{TokenGrantSource, TokenGrants};
use crate::worktrees::{self, Git, RunWorktree, TaskCheckout, WorktreeError};

/// The name of the checkpoint log in an attempt directory (D5).
pub const EVENTS_FILE: &str = "events.jsonl";
/// Who closes a start gate the built-in lifted ([`BuiltinNode::start_gate_lifted`]).
pub const BY_LIFTED: &str = "lifted";

/// Creates the run worktree of a run with the app's settings and the real free-space check
/// ([`worktrees::disk_free_bytes`]); when the free space cannot be read the start goes ahead with
/// a warning.
pub async fn create_run_worktree(
    git: &Git,
    task: &TaskCheckout,
    run_id: &str,
    attempt: u32,
    settings: &WorkflowsSettings,
) -> Result<RunWorktree, WorktreeError> {
    worktrees::create_run(
        git,
        task,
        run_id,
        attempt,
        settings,
        &worktrees::disk_free_bytes,
    )
    .await
}

/// A run handed to the runtime: its id, the definition it runs and its attempt directory, which
/// holds `events.jsonl`.
#[derive(Debug, Clone)]
pub struct RunSpec {
    pub id: String,
    pub definition: Definition,
    pub attempt_dir: PathBuf,
    /// The loop bound of the attempt (`Attempt::loop_bound`, or the setting for an old record):
    /// what the scheduler applies to a loop whose route sets no `max_passes`.
    pub loop_bound: u32,
}

/// A try that ended, as a [`Runner`] reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct Finish {
    pub run: String,
    pub key: NodeKey,
    pub try_number: u32,
    /// The typed result, or the failure.
    pub outcome: Result<Value, Failure>,
    pub cost_usd: f64,
    pub turns: Option<u32>,
    pub elapsed_ms: u64,
    pub session_id: Option<String>,
    /// The writes the confinement refused, each as the annotation naming the rule, then the tool
    /// calls an agent was refused in a try that still ended with a valid result; empty for an
    /// unconfined try with none.
    pub confinement_refusals: Vec<String>,
    /// What an agent's try said beyond its outcome; empty for any other try.
    pub agent: AgentEnd,
}

/// What an agent's try said beyond its outcome.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgentEnd {
    /// The tokens it used, from the agent's `usage`.
    pub tokens: Option<Tokens>,
    /// It stopped at its runner's usage limit; its failure is `UsageLimit`.
    pub limit: Option<LimitStop>,
    /// The session it resumed could not be found or loaded, with what the agent said: the key
    /// reruns from its start.
    pub session_lost: Option<String>,
    /// The policy the runner started it under with the hook, as the runner recorded the start;
    /// `None` when it ran with no hook.
    pub policy: Option<PolicyStart>,
}

/// The usage limit a try stopped at: whose, and when it resets (RFC 3339) when the agent said.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LimitStop {
    pub runner: String,
    pub resets_at: Option<String>,
}

impl Finish {
    /// A try that ended with `result` and no cost.
    pub fn ok(run: impl Into<String>, key: NodeKey, try_number: u32, result: Value) -> Self {
        Self {
            run: run.into(),
            key,
            try_number,
            outcome: Ok(result),
            cost_usd: 0.0,
            turns: None,
            elapsed_ms: 0,
            session_id: None,
            confinement_refusals: Vec::new(),
            agent: AgentEnd::default(),
        }
    }
}

/// Where a run lives and what it was started with: what a runner needs to start its nodes.
#[derive(Debug, Clone, PartialEq)]
pub struct RunBinding {
    pub workflow: String,
    pub task_id: String,
    /// The task's directory.
    pub task_dir: PathBuf,
    /// `<task dir>/runs/<id>`.
    pub run_dir: PathBuf,
    /// The directory of the current attempt.
    pub attempt_dir: PathBuf,
    pub worktree: RunWorktree,
    pub checkout: TaskCheckout,
    /// The run's resolved inputs.
    pub inputs: Vec<Input>,
    /// What the run was started with besides its task; the default is a task run's.
    pub setup: RunSetup,
}

/// What a run was started with besides its task: its lane, its edits to the environment, whether
/// its tree is a read-only snapshot, and for a run with no task where its agents' context comes
/// from. The default is a task run's as it always was: no lane, no edit, a writable run worktree.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunSetup {
    pub lane: Option<LaneRef>,
    /// The lane's named directories, by name.
    pub lane_dirs: BTreeMap<String, PathBuf>,
    /// The run's edits to its nodes' environment, applied in order.
    pub env: Vec<EnvEdit>,
    /// The run works on a snapshot: its worktree is read and never written, and it has no
    /// repository, run branch or fan-out branch worktrees.
    pub snapshot: bool,
    /// The run works in its project's work directory (`work/<run id>` of the project's files
    /// folder): writable, but with no repository, run branch or fan-out branch worktrees, and its
    /// programs run only inside the OS sandbox, which keeps the rest of the folder read-only.
    pub work_dir: bool,
    /// For a project subject: the project, its files folder and the definitions its agents are
    /// pointed at.
    pub project: Option<ProjectSource>,
    /// For a task of a new-format project, the task as the work tree joined it, which its agents
    /// take their context from: its directory is its files folder, which holds no `task.toml`.
    /// `None` when `task.toml` is in the task's directory.
    pub task_source: Option<TaskSource>,
    /// Who started the run and whether it runs unattended, which decide whether a program may
    /// ever run without the OS sandbox.
    pub facts: RunFacts,
    /// The tree of each repository of the current attempt, the primary (the run worktree) first,
    /// for a run in more than one repository; empty for a run in one.
    pub trees: Vec<record::RepoTree>,
    /// The task's repositories in its order (`task_repositories`), the primary first: the order
    /// the `merge` node merges in unless its `with.repos` names one. Empty when the task names
    /// none or was not read.
    pub repositories: Vec<String>,
    /// The task's own tree of each repository after the primary, with its branch there, as the
    /// run's record keeps it (`RunToml::repos`): where the `merge` node merges each of them. Empty
    /// for a lane run, whose further repositories were started branch-only.
    pub repos: Vec<record::RepoTree>,
    /// For a run with no task, the declared code repository its hosted branches clone, resolved
    /// from its tree, the project's repositories and `work.repositories` when the run was bound
    /// ([`crate::fan_placement::declared_repository_of`]), or why there is none. Placement and
    /// adoption on reload both read it. `None` for a task run.
    pub project_repository: Option<Result<String, String>>,
    /// What the run's gates are matched on against the project's `[[gates]]` rules; `None` when
    /// the run's record was not read, and then every gate asks.
    pub gate: Option<GateFacts>,
    /// A detached branch job ([`crate::detached`]): it runs one node away from its run's attempt,
    /// so it has no files folder.
    pub detached: bool,
    /// The token grants of the run's project, read when the node this binding is handed to
    /// started ([`Runtime::token_grants_for`]); off for a binding not handed to a node start.
    pub token_grants: TokenGrants,
    /// The hard cut of the hosted job this engine runs in, in seconds since the Unix epoch, set
    /// when the node this binding is handed to started ([`Runtime::set_job_deadline`]): its nodes
    /// get it as `BONGOS_JOB_DEADLINE`. `None` outside a hosted job.
    pub job_deadline: Option<u64>,
}

/// What `run.toml` says about who is there to answer for a run: whether it runs unattended and
/// who started it. The default knows neither, so a program of it never runs unsandboxed (fail
/// closed).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunFacts {
    pub unattended: bool,
    /// `None` when the run's record was not read.
    pub started_by: Option<StartedBy>,
    /// A test-mode run ([`bongos_workflow_model::RunToml::test_mode`]): it consents to nothing,
    /// so a program of it never runs unsandboxed.
    pub test_mode: bool,
}

/// Where the agents of a project-subject run take their context from.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectSource {
    pub project: Project,
    pub files_dir: PathBuf,
    pub definitions: PathBuf,
}

/// Where the agents of a run on a task of a new-format project take their context from: the
/// task's file as the work tree joined its definition and its state, its `task.toml` in the
/// definitions, and its group's goal.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskSource {
    pub task_toml: PathBuf,
    pub file: bongos_work_model::TaskFile,
    pub parent_goal: Option<String>,
}

/// `BONGOS_LANE_DIR_<NAME>`: the name upper-cased, every character that is not an ASCII letter or
/// digit replaced with `_`.
pub fn lane_dir_variable(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("BONGOS_LANE_DIR_{name}")
}

impl RunSetup {
    /// The run has no branches: it works on a snapshot or in its project's work directory, so
    /// every key runs in its one tree and a join has nothing to merge.
    pub fn branchless(&self) -> bool {
        self.snapshot || self.work_dir
    }

    /// Why a node of this run is refused: a variable of the run's environment is bound to a
    /// secret only the engine may hold. `None` when no variable is.
    pub fn refused_env(&self) -> Option<String> {
        self.env.iter().find_map(|edit| match edit {
            EnvEdit::Refused { name, secret } => Some(format!(
                "variable {name} is bound to the engine-only secret {secret}, which no node may get"
            )),
            _ => None,
        })
    }

    /// The edits every node of the run gets, in order: the run's own, less any that names one of
    /// bongos's own `BONGOS_*` variables, then for a lane run `BONGOS_LANE`, `BONGOS_LANE_KIND`
    /// and one `BONGOS_LANE_DIR_<NAME>` per named directory, then in a hosted job
    /// `BONGOS_JOB_DEADLINE`. So no edit changes a `BONGOS_*` variable, a run with no lane has
    /// none of the lane's and a run outside a hosted job has no deadline. Empty for a run with no
    /// lane, no deadline and no edit.
    pub fn env_edits(&self) -> Vec<EnvEdit> {
        let mut edits: Vec<EnvEdit> = self
            .env
            .iter()
            .filter(|edit| match edit {
                EnvEdit::Set { name, .. }
                | EnvEdit::SetSecret { name, .. }
                | EnvEdit::Refused { name, .. }
                | EnvEdit::Unset { name } => !name.starts_with("BONGOS_"),
                EnvEdit::PrependPath { .. } => true,
            })
            .cloned()
            .collect();
        if let Some(lane) = &self.lane {
            let set = |name: String, value: String| EnvEdit::Set { name, value };
            edits.push(set("BONGOS_LANE".to_string(), lane.id.clone()));
            edits.push(set("BONGOS_LANE_KIND".to_string(), lane.kind.clone()));
            for (name, dir) in &self.lane_dirs {
                edits.push(set(
                    lane_dir_variable(name),
                    dir.to_string_lossy().into_owned(),
                ));
            }
        }
        if let Some(deadline) = self.job_deadline {
            edits.push(EnvEdit::Set {
                name: "BONGOS_JOB_DEADLINE".to_string(),
                value: deadline.to_string(),
            });
        }
        edits
    }

    /// The directories a program of the run may write besides its worktree and scratch: the
    /// lane's named directories, none for a run with no lane.
    pub fn writable_dirs(&self) -> Vec<PathBuf> {
        if self.lane.is_none() {
            return Vec::new();
        }
        self.lane_dirs.values().cloned().collect()
    }
}

/// One try a runner is asked to start, with the context of its run.
pub struct NodeStart<'a> {
    pub run: &'a str,
    pub definition: &'a Definition,
    pub key: &'a NodeKey,
    pub try_number: u32,
    pub state: &'a RunState,
    /// What is left of the run's cost cap; `None` when the run has none.
    pub budget_left_usd: Option<f64>,
    /// The run's binding, when the lifecycle bound it.
    pub binding: Option<&'a RunBinding>,
    /// A person's grant to run this run's programs without the OS sandbox, from the runtime's
    /// consent store; `None` when there is none.
    pub grant: Option<Grant>,
    /// The agent session this try resumes instead of starting a new one; set only when the
    /// runner said it can resume the key ([`Runner::can_resume`]).
    pub resume: Option<String>,
    /// What the try is told after its question, decision or stop was answered: the reply's
    /// `text` when it resumes its session, else its `answered` appended to its prompt under
    /// "Answered:". `None` for any other try.
    pub reply: Option<Reply>,
    /// Where model routing sent this try ([`Runner::route`]); `None` when it is not routed.
    pub routed: Option<RoutedTry>,
    /// What a branch of a spread program fan-out reads in place of the run's state
    /// ([`fan_placement::frozen_branch`]); `None` for every other try.
    pub frozen: Option<&'a FrozenBranch>,
}

/// A process a check of a run's success end asks the runtime to run
/// ([`Runtime::request_process`]): what to run, where, and with what added to its environment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProcessRequest {
    pub program: String,
    pub args: Vec<String>,
    /// The directory it runs in; the run's worktree when `None`.
    pub dir: Option<PathBuf>,
    pub env: Vec<(String, String)>,
    /// A file its standard input reads; nothing when `None`.
    pub stdin: Option<PathBuf>,
    /// Whether it holds a session slot while it runs, as an agent node's try does (the judge of
    /// a success end); it then starts only once a session slot is free too.
    pub session: bool,
}

/// How a process of [`ProcessRequest`] ended: its exit code (`None` when a signal ended it) and
/// what it wrote to its standard output and error, in order. The runner reports it as the typed
/// result of the process's finish.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProcessOutput {
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub output: String,
}

impl ProcessOutput {
    pub fn succeeded(&self) -> bool {
        self.exit_code == Some(0)
    }
}

/// What runs node tries: the agent runners, the program runner and the built-ins, or a fake in
/// tests. The runtime decides; the runner only starts, reports and stops.
pub trait Runner {
    /// Starts try `try_number` of `key` of run `run`; the process it started, or why it could not.
    fn start(
        &mut self,
        run: &str,
        definition: &Definition,
        key: &NodeKey,
        try_number: u32,
    ) -> Result<ProcessRecord, Failure>;

    /// Records the context of `run`, when an attempt begins and when a run is loaded.
    fn bind(&mut self, _run: &str, _binding: RunBinding) {}

    /// Forgets the context of `run`, when the runtime drops it.
    fn unbind(&mut self, _run: &str) {}

    /// The effective `workflows.programs.unsandboxed` mode of `run`, which its built-ins start
    /// under; the default reads no setting.
    fn unsandboxed_mode(&self, _run: &str) -> Mode {
        Mode::default()
    }

    /// Where model routing sends the next try of the agent node `key`; `None` when nothing is
    /// routed (no routing source, or not an agent node). The runtime records it before the try's
    /// `NodeStarted` and hands it to [`Runner::start_node`] as [`NodeStart::routed`].
    fn route(
        &mut self,
        _run: &str,
        _definition: &Definition,
        _key: &NodeKey,
        _state: &RunState,
    ) -> Option<RoutedTry> {
        None
    }

    /// [`Runner::start`] with the run's state and binding; the runtime calls this one.
    fn start_node(&mut self, node: NodeStart<'_>) -> Result<ProcessRecord, Failure> {
        self.start(node.run, node.definition, node.key, node.try_number)
    }

    /// Whether a try of `key` can resume an agent session ([`NodeStart::resume`]): the node runs
    /// on an agent whose CLI offers resuming. A key that cannot reruns from its start instead.
    fn can_resume(&self, _definition: &Definition, _key: &NodeKey) -> bool {
        false
    }

    /// The files the finished try of `key` of `run` left deleted in its tree against the run's
    /// start, with what its task allows; `None` when that cannot be told (no tree, no git).
    fn deletions(&mut self, _run: &str, _key: &NodeKey) -> Option<Deletions> {
        None
    }

    /// The stop the tool-call policy hook made in try `try_number` of `key` of `run` (a secret
    /// pattern or a `stop` rule), as the detail of the stop list's `secret` item; `None` when it
    /// made none.
    fn policy_stop(&mut self, _run: &str, _key: &NodeKey, _try_number: u32) -> Option<String> {
        None
    }

    /// The proof that try `try_number` of `key` of `run`, which the runner started as `start`,
    /// ran under its tool-call policy: every `tool_use` of its stream that ran paired with a
    /// hook line, and the hook's lines summed. `None` when the try ran under no policy.
    fn policy_proof(
        &mut self,
        _run: &str,
        _key: &NodeKey,
        _try_number: u32,
        _start: Option<&PolicyStart>,
    ) -> Option<Proof> {
        None
    }

    /// Starts try `try_number` of the verification process `request` of run `run` under the
    /// pseudo key `key` ([`NodeKey::verify_pre`]); it is reported by [`Runner::poll`] with a
    /// [`ProcessOutput`] as its result and stopped by [`Runner::stop`] like a node's try. The
    /// default runs nothing.
    fn start_process(
        &mut self,
        _run: &str,
        key: &NodeKey,
        _try_number: u32,
        _request: &ProcessRequest,
    ) -> Result<ProcessRecord, Failure> {
        Err(Failure::new(
            FailureReason::ProgramInterpreterMissing,
            Some(key.clone()),
            "this runner runs no verification process",
        ))
    }

    /// The tries that ended since the last call.
    fn poll(&mut self) -> Vec<Finish>;

    /// Stops the processes of these tries, all within 5 s ([`crate::process::stop_all`]). A
    /// stopped try is never reported by [`Runner::poll`].
    fn stop(&mut self, tries: &[(String, NodeKey)]);

    /// Merges a finished fan-out branch into the run branch before its join runs; the merge
    /// commit, or the failure (`merge conflict` naming the files).
    fn merge_branch(&mut self, run: &str, join: &str, branch: &Branch) -> Result<String, Failure>;
}

impl<R: Runner + ?Sized> Runner for Box<R> {
    fn start(
        &mut self,
        run: &str,
        definition: &Definition,
        key: &NodeKey,
        try_number: u32,
    ) -> Result<ProcessRecord, Failure> {
        (**self).start(run, definition, key, try_number)
    }

    fn bind(&mut self, run: &str, binding: RunBinding) {
        (**self).bind(run, binding)
    }

    fn unbind(&mut self, run: &str) {
        (**self).unbind(run)
    }

    fn unsandboxed_mode(&self, run: &str) -> Mode {
        (**self).unsandboxed_mode(run)
    }

    fn start_node(&mut self, node: NodeStart<'_>) -> Result<ProcessRecord, Failure> {
        (**self).start_node(node)
    }

    fn can_resume(&self, definition: &Definition, key: &NodeKey) -> bool {
        (**self).can_resume(definition, key)
    }

    fn deletions(&mut self, run: &str, key: &NodeKey) -> Option<Deletions> {
        (**self).deletions(run, key)
    }

    fn policy_stop(&mut self, run: &str, key: &NodeKey, try_number: u32) -> Option<String> {
        (**self).policy_stop(run, key, try_number)
    }

    fn policy_proof(
        &mut self,
        run: &str,
        key: &NodeKey,
        try_number: u32,
        start: Option<&PolicyStart>,
    ) -> Option<Proof> {
        (**self).policy_proof(run, key, try_number, start)
    }

    fn start_process(
        &mut self,
        run: &str,
        key: &NodeKey,
        try_number: u32,
        request: &ProcessRequest,
    ) -> Result<ProcessRecord, Failure> {
        (**self).start_process(run, key, try_number, request)
    }

    fn poll(&mut self) -> Vec<Finish> {
        (**self).poll()
    }

    fn stop(&mut self, tries: &[(String, NodeKey)]) {
        (**self).stop(tries)
    }

    fn merge_branch(&mut self, run: &str, join: &str, branch: &Branch) -> Result<String, Failure> {
        (**self).merge_branch(run, join, branch)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    /// Waiting for a run slot.
    Queued,
    /// Holding a run slot: the scheduler is asked what it does next.
    Executing,
    /// Holding no slot: nothing runs and the scheduler had nothing to do (the run waits on gates
    /// or sleeping polls). Checked each tick; once it has work it is queued for a slot again.
    Parked,
    /// Waiting for Kyle or done: halted, interrupted, ended or cancelled. Gets no command.
    Held,
}

struct LiveRun {
    id: String,
    definition: Definition,
    log: File,
    events: Vec<Event>,
    status: Status,
    /// Tries this runtime started whose finish it has not seen.
    in_flight: BTreeSet<NodeKey>,
    /// The keys of `in_flight` a built-in runs, with that built-in.
    builtins: BTreeMap<NodeKey, Arc<dyn BuiltinNode>>,
    /// The run's context, once bound ([`Runtime::bind`]).
    binding: Option<RunBinding>,
    /// The attempt's loop bound; a later settings change reaches only new attempts.
    loop_bound: u32,
    /// Who started the run ([`Runtime::set_started_by`]); a person until told otherwise.
    started_by: StartedBy,
    /// The keys whose try finished with graph edits still landing: the try stays running, holds
    /// no session slot, and its finish is appended once every field's landing ended.
    landing: BTreeMap<NodeKey, Landing>,
    /// Keys whose start the admission answered `Wait`: nothing was appended for them and they hold
    /// no session slot.
    pool_waiting: BTreeMap<NodeKey, PoolWait>,
    /// The keys whose session reported an outcome ([`Runtime::mark_reported`]) during the try now
    /// running or the session it resumes; a key leaves it when a try of it starts in a new
    /// session, so a retry try needs its own report, while a resumed try (after a usage limit or
    /// a reply) keeps the report its session already made.
    reported: BTreeSet<NodeKey>,
    /// Keys a start gate answered `Wait` for, with why, until their environment wait is
    /// appended ([`Runtime::record_env_waits`]). In memory only: after a crash the key is simply
    /// asked again.
    gate_waits: BTreeMap<NodeKey, Failure>,
    /// Whether the run is unattended when [`Runtime::set_unattended`] said so; else its binding's
    /// facts say.
    unattended: Option<bool>,
    /// A verification process asked for and not started yet (no run slot was free, or a drain
    /// is in force).
    process_pending: Option<PendingProcess>,
    /// The verification process running now under [`NodeKey::verify_pre`]: its request, kept so
    /// a drain can start it again afterwards, and where its output goes.
    process_running: Option<PendingProcess>,
    /// Counted up each time a verification process of the run is stopped for good (a halt, a
    /// cancel, a quit): a check that ran one before then is not taken as the run's verdict.
    process_stops: u32,
    /// Whether the run is a test-mode run when [`Runtime::set_test_mode`] said so; else its
    /// binding's facts say.
    test_mode: Option<bool>,
    /// The scripted results of agent nodes, by node name, in the order their tries take them
    /// ([`Runtime::set_script`]): such a node's tries finish with them and run no process.
    scripts: BTreeMap<String, VecDeque<Value>>,
}

/// A verification process asked for by a check, with where its output is answered.
struct PendingProcess {
    request: ProcessRequest,
    reply: oneshot::Sender<Result<ProcessOutput, Failure>>,
}

/// A try held while its graph edits land, one field at a time.
struct Landing {
    /// The try's finish, appended once every field landed.
    finish: Finish,
    /// The fields still to submit, in order, after the one landing now.
    rest: VecDeque<(String, Value)>,
    /// The changes of earlier fields whose landing ended: a late word of one is not recorded.
    ended: BTreeSet<String>,
    /// A run that lands at its end: the earlier fields of the try already staged, with the ids
    /// their creates got.
    staged: Vec<Value>,
    staged_created: BTreeMap<String, String>,
    /// The batch of the field landing or staging now.
    current: Option<Value>,
}

/// One `graph_edits` field of a held try, for the engine to hand to the graph edit sink.
#[derive(Debug, Clone, PartialEq)]
pub struct GraphEditSubmission {
    pub run: String,
    pub key: NodeKey,
    pub field: String,
    pub batch: Value,
    /// The refs the run's other nodes created: what `@<ref>` names in the batch.
    pub refs: BTreeMap<String, String>,
    /// For a run that lands at its end: the batches staged before this one, in order.
    pub earlier: Vec<Value>,
    /// The node of each of `earlier`, in the same order.
    pub earlier_nodes: Vec<String>,
}

/// A key waiting for its admission.
struct PoolWait {
    wait: NodeWait,
    /// Started by a resume or a retry step, which the scheduler does not offer again: the runtime
    /// asks it again each round itself.
    forced: bool,
}

impl LiveRun {
    fn state(&self) -> RunState {
        replay(&self.events)
    }

    /// Appends `event` to the log (one line, then `sync_data`) and to the events in memory. A
    /// failed write is logged; the event is still applied, since what it records already
    /// happened.
    fn append(&mut self, event: Event) {
        if let Err(error) = record::append(&mut self.log, &event) {
            log::error!(
                "workflows: could not append to the log of run {}: {error}",
                self.id
            );
        }
        self.events.push(event);
    }

    /// Appends `events` to the log in one write (their lines together, then `sync_data`) and to
    /// the events in memory. A failed write is logged as [`Self::append`]'s is.
    fn append_all(&mut self, events: Vec<Event>) {
        let lines: String = events.iter().map(Event::to_line).collect();
        let written = std::io::Write::write_all(&mut self.log, lines.as_bytes())
            .and_then(|()| self.log.sync_data());
        if let Err(error) = written {
            log::error!(
                "workflows: could not append to the log of run {}: {error}",
                self.id
            );
        }
        self.events.extend(events);
    }

    /// What a built-in started for this run is told of it: its binding's facts, unattended as
    /// [`Runtime::set_unattended`] said and started by whom [`Runtime::set_started_by`] said when
    /// either was said. A run that was told neither and has no binding is a person's.
    fn facts(&self) -> RunFacts {
        let bound = self
            .binding
            .as_ref()
            .map(|binding| binding.setup.facts)
            .unwrap_or_default();
        let started_by = if self.started_by != StartedBy::Person {
            Some(self.started_by)
        } else {
            bound.started_by.or(Some(StartedBy::Person))
        };
        RunFacts {
            unattended: self.unattended.unwrap_or(bound.unattended),
            started_by,
            test_mode: bound.test_mode,
        }
    }

    /// Appends `event` only when the write succeeds: on a failed write the event is neither in
    /// memory nor taken as done, so the caller can refuse what it records.
    fn try_append(&mut self, event: Event) -> std::io::Result<()> {
        record::append(&mut self.log, &event)?;
        self.events.push(event);
        Ok(())
    }

    /// The number of the next try of `key` ([`record::next_try`]).
    fn next_try(&self, key: &NodeKey) -> u32 {
        record::next_try(&self.events, key)
    }

    /// The tries in flight that hold a session slot: every one but a checks node's and the
    /// verification process's, unless that process is an agent's (the judge).
    fn sessions(&self) -> usize {
        let judging = self.in_flight.contains(&NodeKey::verify_pre())
            && self
                .process_running
                .as_ref()
                .is_some_and(|running| running.request.session);
        self.in_flight
            .iter()
            .filter(|key| holds_session(&self.definition, key))
            .count()
            + usize::from(judging)
    }

    /// Whether the run has started anything: a try or a gate.
    fn has_begun(&self) -> bool {
        self.events.iter().any(|event| {
            matches!(
                event,
                Event::NodeStarted { .. } | Event::GateOpened { .. } | Event::BranchMerged { .. }
            )
        })
    }

    /// Whether `key` waits for its admission after a resume or a retry step.
    fn forced(&self, key: &NodeKey) -> bool {
        self.pool_waiting.get(key).is_some_and(|wait| wait.forced)
    }

    /// [`LiveRun::is_held`], less a run whose resume or retry step only waits for its keys'
    /// admission: what holds it (interrupted keys, a failed end) goes once those keys start.
    fn held(&self, state: &RunState) -> bool {
        if !Self::is_held(state) {
            return false;
        }
        if !self.pool_waiting.values().any(|wait| wait.forced)
            || state.cancelled
            || state.halted
            || !state.held.is_empty()
            || !state.env_waits.is_empty()
            || !state.questions.is_empty()
            || !state.blocked.is_empty()
            || !state.prereq_waits.is_empty()
            || state.is_over()
        {
            return true;
        }
        !state.interrupted.keys().all(|key| self.forced(key))
    }

    /// Whether nothing of the run runs: no try in flight, and no key recorded running but the
    /// ones a resume is still waiting to start, the ones landing and the ones placed elsewhere.
    fn idle(&self, state: &RunState) -> bool {
        self.in_flight.is_empty()
            && state.running.keys().all(|key| {
                self.forced(key) || self.landing.contains_key(key) || state.placed.contains_key(key)
            })
    }

    /// Whether the run waits for Kyle or the environment, or is done, so it gets no command and
    /// holds no run slot or session slot: also a run with a held question, a blocked step or a
    /// step parked on a prerequisite.
    fn is_held(state: &RunState) -> bool {
        state.cancelled
            || state.ended.is_some()
            || state.halted
            || !state.interrupted.is_empty()
            || !state.held.is_empty()
            || !state.env_waits.is_empty()
            || !state.questions.is_empty()
            || !state.blocked.is_empty()
            || !state.prereq_waits.is_empty()
    }

    /// Whether the run is held only on its ask to run without the OS sandbox: every held key is
    /// held on the ask, and nothing else holds the run. The other starts of the same step still
    /// go ahead then, so keys that need the same answer join the one ask.
    fn held_on_ask_only(state: &RunState) -> bool {
        !state.cancelled
            && state.ended.is_none()
            && !state.halted
            && state.interrupted.is_empty()
            && state.consent_pending.is_some()
            && state
                .held
                .values()
                .all(|failure| failure.reason == FailureReason::SandboxRequired)
    }
}

/// Why a runtime command was refused.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum RuntimeError {
    #[error("no run {0} is loaded")]
    UnknownRun(String),
    #[error("run {0} is over")]
    Over(String),
    #[error("run {0} is already loaded")]
    Duplicate(String),
    #[error("{0}")]
    Io(String),
    #[error("no gate is open at {0}")]
    NoGate(NodeKey),
    /// A built-in's start gate asks about an exact text: it is approved as is or cancelled.
    #[error("{0}")]
    StartGate(String),
    #[error("workflows are draining: no node starts until the drain is cancelled")]
    Draining,
    #[error(
        "run {run} is over its cost cap: raise workflows.run_max_cost_usd above ${cost:.2} first"
    )]
    OverCap { run: String, cost: f64 },
    #[error("run {0} is not waiting for an answer about running without a sandbox")]
    NothingAsked(String),
    /// No prerequisite wait at the key ([`Runtime::clear_prereq_wait_by`],
    /// [`Runtime::record_prereq_cannot_arrive`]).
    #[error("run {0} has no environment wait at {1}")]
    NoPrereqWait(String, NodeKey),
    /// No environment wait to clear ([`Runtime::clear_wait_at`]); the second field is `at <key>`
    /// or `of the run`.
    #[error("run {0} has no environment wait {wait}", wait = wait_at(.1))]
    NotWaiting(String, WaitKey),
    /// No environment wait to act on ([`Runtime::ask_wait`], [`Runtime::record_cleanup`],
    /// [`Runtime::record_recheck`]); the second field is `at <key>` or `of the run`.
    #[error("run {0} has no environment wait {wait}", wait = wait_at(.1))]
    NoWaitHeld(String, WaitKey),
    #[error("run {0} has no question held at {1}")]
    NoQuestion(String, NodeKey),
    #[error("run {0} has no blocked step {1}")]
    NotBlocked(String, NodeKey),
    #[error("run {0} has no try of {1} in flight")]
    NoTryRunning(String, NodeKey),
}

/// `at <key>` or `of the run`: where an environment wait was looked for.
fn wait_at(key: &WaitKey) -> String {
    key.as_ref()
        .map_or("of the run".to_string(), |key| format!("at {key}"))
}

/// Who a retry step of a blocked step is recorded as letting it go.
pub const RETRY_STEP_BY: &str = "retry step";

impl RuntimeError {
    fn io(path: &Path, error: impl fmt::Display) -> Self {
        Self::Io(format!("{}: {error}", path.display()))
    }
}

/// Why a built-in's start gate takes no edit and no revision.
pub const START_GATE_AS_IS: &str = "This step asks about an exact text: approve it as is, or cancel it and start a new run to change the text.";

/// How the engine settles a run the scheduler would end succeeded ([`Runtime::hold_success`]).
#[derive(Debug, Clone, PartialEq)]
pub enum Settlement {
    /// End it succeeded.
    Succeed,
    /// End it failed with this failure.
    Fail(Failure),
    /// Open a gate on `key` (a key of no node, so the scheduler never walks it) and wait on Kyle;
    /// once it closes, the scheduler offers the end again and the engine settles it again. With
    /// the run's project's unattended approvals on it does not ask
    /// ([`crate::gate_policy::run_end_close`]): `@merge` and `@todo` open and close in one write,
    /// and `@refused` and `@deploy` end the run failed instead.
    Wait { key: NodeKey, question: String },
    /// Wait on the environment as a whole (`EnvWaitStarted` with no key): a check of the run's
    /// success end could not decide. Once the wait clears the engine settles it again, from the
    /// phase its markers name.
    EnvWait(EnvWait),
}

/// The live runs and the loop that drives them.
pub struct Runtime<R: Runner> {
    limits: Limits,
    runner: R,
    /// In start order: that is the queue order and the order runs are stepped.
    runs: Vec<LiveRun>,
    /// Queued runs, oldest first.
    queue: VecDeque<String>,
    /// Set by [`Runtime::quit`]: nothing starts after it.
    quitting: bool,
    /// Whether a succeeded end waits for the engine ([`Runtime::hold_success`]).
    hold_success: bool,
    /// Runs whose succeeded end waits for [`Runtime::settle`], oldest first, not yet taken.
    settling: Vec<String>,
    /// The built-in program nodes, run instead of through `runner`.
    builtins: BuiltinNodes,
    /// Queued runs not admitted until let start ([`Runtime::hold_back`]).
    held_back: BTreeSet<String>,
    /// Run slots taken by a person's test cases, which run in a bench's own runtime.
    case_slots: usize,
    /// Set by [`Runtime::drain`], cleared by [`Runtime::undrain`]: no node starts.
    draining: bool,
    /// The drains waiting for no node process to run.
    drain_waiters: Vec<oneshot::Sender<()>>,
    /// The grants of the live runs, per run and scope, in memory only.
    consents: Arc<dyn RunConsentStore>,
    /// Whether a graph edit sink is set ([`Runtime::set_graph_edits`]); without one a try
    /// returning a `graph_edits` field fails.
    graph_edits: bool,
    /// The graph edit fields of held tries, not yet taken by the engine, in order.
    graph_submissions: Vec<GraphEditSubmission>,
    /// What decides whether a key may start now ([`Runtime::set_admission`]); every start goes
    /// with none.
    admission: Option<Box<dyn NodeAdmission>>,
    /// Whether environment failures wait instead of failing or being retried
    /// (`unattended_runs.enabled`, [`Runtime::set_env_waits`]).
    env_waits: bool,
    /// Whether a start asks the start gates first ([`Runtime::set_start_gates`]); only while
    /// environment waits are on.
    gated: bool,
    /// The start gates' questions and answers ([`StartGateQueue`]).
    start_gates: StartGateQueue,
    /// What the engine does with questions, decisions and stops while environment waits are on
    /// ([`Runtime::set_unattended_rules`]).
    rules: UnattendedRules,
    /// The tool-call rules a test-mode run's agent steps get besides their own
    /// ([`Runtime::set_test_mode_rules`]): their refusals are recorded as `TestModeRefused`, and
    /// a `command` wait of a test-mode run that one refuses never runs.
    test_mode_rules: Vec<bongos_unattended_model::policy::Rule>,
    /// Where a node's gate reads the project's `[[gates]]` rules when it opens
    /// ([`Runtime::set_gate_rules`]); with none every gate asks.
    gate_rules: Option<Box<dyn GateRuleSource>>,
    /// Where a step reads the project's token grants ([`Runtime::set_token_grants`]); with none
    /// the grants read as off.
    token_grants: Option<Box<dyn TokenGrantSource>>,
    /// Where a spreading fan-out is placed ([`Runtime::set_fan_placement`]); with none every
    /// spread is kept here and runs as a plain fan-out.
    fan_placement: Option<Box<dyn FanPlacement>>,
    /// Where the spread limit is read from.
    wiring: Arc<crate::extensions::EngineWiring>,
    /// The runs the placement was told to give up (once each, whichever way the run ended).
    placement_released: BTreeSet<String>,
    /// The runs loaded from disk whose placed fans the placement has not been offered yet.
    to_adopt: Vec<String>,
    /// The runs whose placement gave their task back ([`Runtime::given_back`]), until their
    /// cancel ends them as given back.
    given_back: BTreeMap<String, GivenBack>,
    /// Whether a hosted job drives this runtime ([`Runtime::set_give_back_consumer`]): it reads
    /// each give-back ([`Runtime::given_back`]) and cancels the run, so a give-back end waits for
    /// that cancel. Off, a run reaching a give-back end ends itself.
    give_back_consumer: bool,
    /// The hard cut of the hosted job this engine runs in, in seconds since the Unix epoch
    /// ([`Runtime::set_job_deadline`]); `None` outside a hosted job.
    job_deadline: Option<u64>,
    /// The spreads whose placement answered [`Placed::Wait`]: not offered again until the next
    /// tick, by run and fan.
    spread_waits: BTreeSet<(String, NodeKey)>,
    /// The spreads waiting for their placement since an earlier answer, until another answer
    /// or their run's cancel: a wait is logged once, on the change into waiting.
    spread_waiting: BTreeSet<(String, NodeKey)>,
    /// How many waits were logged.
    #[cfg(test)]
    waits_logged: usize,
    /// `github_lanes.fan_out_checks` ([`Runtime::set_fan_out_checks`]): a spread program node may
    /// be placed, and a branch of it run here reads a frozen document.
    fan_out_checks: bool,
    /// The programs registered as detached built-ins ([`Runtime::set_detached_programs`]): a
    /// [`Runtime::tick`] with no freeze keeps a fan with such a node here.
    detached_programs: BTreeSet<String>,
    /// The placed keys whose finish waits for its bundle to be adopted, by run and key, in this
    /// process only: a crash before the finish is appended leaves the key placed, and the
    /// placement's news after the restart adopts it again.
    /// A key returned unfinished loses its entry, so a later placement of it adopts afresh.
    adopting: BTreeMap<(String, NodeKey), PendingAdoption>,
    /// The adoptions that ended, not yet appended as finishes, in order, by run, key and id.
    adopted: Vec<(String, NodeKey, u64, Result<Value, String>)>,
    /// The id the next pending adoption gets.
    next_adoption: u64,
    /// The files the hosted branch of a placed key reported, by run and key, from its finish's
    /// news until that finish is appended (a finish held for its graph edits keeps them).
    placed_files: BTreeMap<(String, NodeKey), Vec<FinishedFile>>,
}

/// A run's give-back its placement asked for ([`FanNews::GiveBack`], [`Placed::GiveBack`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GivenBack {
    /// The word of the hosted end class the task is given back with (`fan-waited`, or the class
    /// of a loss past its retries).
    pub class: String,
    pub reason: String,
}

impl GivenBack {
    /// The text the run's end records.
    pub fn text(&self) -> String {
        format!("given back ({}): {}", self.class, self.reason)
    }
}

/// A placed key's finish waiting for its bundle to be adopted.
#[derive(Debug, Clone)]
struct PendingAdoption {
    /// Which adoption it is: an adoption's end counts only for the entry it was handed from, not
    /// for a later one of the same key (after the key was returned and placed again).
    id: u64,
    program: Option<String>,
    bundle: String,
    cost_usd: f64,
    elapsed_ms: u64,
    /// The files the branch reported, landed once the adoption ends.
    files: Vec<FinishedFile>,
    /// Whether the engine has taken it ([`Runtime::take_adoptions`]).
    handed: bool,
}

/// A bundle the engine adopts through the detached built-in of `program`
/// ([`crate::builtin_nodes::DetachedBuiltin::adopt`]), then reports with [`Runtime::adopted`].
#[derive(Debug, Clone, PartialEq)]
pub struct Adoption {
    pub run: String,
    pub key: NodeKey,
    /// The `use` of the key's node; `None` when it has none (adopting it fails).
    pub program: Option<String>,
    pub bundle: String,
    /// Which adoption of the key it is; [`Runtime::adopted`] is told it back.
    pub id: u64,
}

/// Why a spread is kept when no placement is set.
pub const NO_PLACEMENT_SEAM: &str = "no placement seam";

/// The most rounds one [`Runtime::tick`] runs; a round that changes nothing ends it sooner.
const MAX_ROUNDS: usize = 10_000;

/// Why a key whose start gates have not answered yet does not start.
const GATE_PENDING_TEXT: &str = "checking the environment before it starts";

impl<R: Runner> Runtime<R> {
    /// Reads the spread limit from `wiring`.
    pub fn set_wiring(&mut self, wiring: Arc<crate::extensions::EngineWiring>) {
        self.wiring = wiring;
    }

    pub fn new(limits: Limits, runner: R) -> Self {
        Self {
            limits,
            runner,
            runs: Vec::new(),
            queue: VecDeque::new(),
            quitting: false,
            hold_success: false,
            settling: Vec::new(),
            builtins: BuiltinNodes::default(),
            held_back: BTreeSet::new(),
            case_slots: 0,
            draining: false,
            drain_waiters: Vec::new(),
            consents: Arc::new(InMemoryRunConsents::default()),
            graph_edits: false,
            graph_submissions: Vec::new(),
            admission: None,
            env_waits: false,
            gated: false,
            start_gates: StartGateQueue::default(),
            rules: UnattendedRules::default(),
            test_mode_rules: Vec::new(),
            gate_rules: None,
            token_grants: None,
            fan_placement: None,
            wiring: Arc::default(),
            placement_released: BTreeSet::new(),
            to_adopt: Vec::new(),
            given_back: BTreeMap::new(),
            give_back_consumer: false,
            job_deadline: None,
            spread_waits: BTreeSet::new(),
            spread_waiting: BTreeSet::new(),
            #[cfg(test)]
            waits_logged: 0,
            fan_out_checks: false,
            detached_programs: BTreeSet::new(),
            adopting: BTreeMap::new(),
            adopted: Vec::new(),
            next_adoption: 0,
            placed_files: BTreeMap::new(),
        }
    }

    /// How many waits for a placement were logged.
    #[cfg(test)]
    pub(crate) fn waits_logged(&self) -> usize {
        self.waits_logged
    }

    /// The give-back the placement asked for run `id`, while the run is not over: the job that
    /// runs it reads this (the lanes' status), sets the class of its task's release and cancels
    /// the run, whose cancel then ends it as given back before the claim is released.
    pub fn given_back(&self, id: &str) -> Option<&GivenBack> {
        let given = self.given_back.get(id)?;
        let index = self.find(id)?;
        (!self.runs[index].state().is_over()).then_some(given)
    }

    /// The bundles of placed keys to adopt that the engine has not taken yet, each handed once.
    pub fn take_adoptions(&mut self) -> Vec<Adoption> {
        self.adopting
            .iter_mut()
            .filter(|(_, pending)| !pending.handed)
            .map(|((run, key), pending)| {
                pending.handed = true;
                Adoption {
                    run: run.clone(),
                    key: key.clone(),
                    program: pending.program.clone(),
                    bundle: pending.bundle.clone(),
                    id: pending.id,
                }
            })
            .collect()
    }

    /// The `adoption` ended with `result`: the next tick appends the key's finish, with that
    /// result, or failed with the reason. Whether it was still adopting; an adoption whose key
    /// was returned since (and perhaps placed and finished again) changes nothing.
    pub fn adopted(&mut self, adoption: &Adoption, result: Result<Value, String>) -> bool {
        let slot = (adoption.run.clone(), adoption.key.clone());
        if self.adopting.get(&slot).map(|pending| pending.id) != Some(adoption.id) {
            return false;
        }
        self.adopted.push((slot.0, slot.1, adoption.id, result));
        true
    }

    /// Appends the finishes of the keys whose adoption ended. Whether anything changed.
    fn take_adopted(&mut self) -> bool {
        let mut changed = false;
        for (run, key, id, result) in std::mem::take(&mut self.adopted) {
            let slot = (run.clone(), key.clone());
            if self.adopting.get(&slot).map(|pending| pending.id) != Some(id) {
                log::warn!(
                    "workflows: a stale adoption of {key} of run {run}, returned since, was dropped"
                );
                continue;
            }
            let Some(pending) = self.adopting.remove(&slot) else {
                continue;
            };
            let placed = self.find(&run).filter(|index| {
                let state = self.runs[*index].state();
                !state.is_over() && state.placed.contains_key(&key)
            });
            let Some(index) = placed else {
                log::warn!(
                    "workflows: the adopted {key} of run {run}, no longer placed, was dropped"
                );
                continue;
            };
            let outcome = result.map_err(|why| {
                Failure::new(
                    FailureReason::ProgramResultInvalid,
                    Some(key.clone()),
                    format!("the branch's work could not be adopted: {why}"),
                )
            });
            self.finish_placed(
                index,
                run,
                key,
                outcome,
                (pending.cost_usd, pending.elapsed_ms),
                pending.files,
            );
            changed = true;
        }
        changed
    }

    /// Sets `github_lanes.fan_out_checks`: while on, a spread program node is offered for
    /// placement, and each branch of it starts with what [`fan_placement::frozen_branch`] froze
    /// for it ([`NodeStart::frozen`]).
    pub fn set_fan_out_checks(&mut self, on: bool) {
        self.fan_out_checks = on;
    }

    /// Sets the programs registered as detached built-ins. A [`Self::tick`], which has no app to
    /// freeze in, keeps a spread fan with a node running one of them here (naming the node),
    /// rather than placing it with nothing frozen for its branches.
    pub fn set_detached_programs(&mut self, programs: BTreeSet<String>) {
        self.detached_programs = programs;
    }

    /// The programs set by [`Self::set_detached_programs`].
    pub fn detached_programs(&self) -> &BTreeSet<String> {
        &self.detached_programs
    }

    /// Reads the project's `[[gates]]` rules from `source` each time a node's gate opens, from now
    /// on ([`crate::gate_policy`]).
    pub fn set_gate_rules(&mut self, source: Box<dyn GateRuleSource>) {
        self.gate_rules = Some(source);
    }

    /// Reads the project's token grants from `source` each time a step asks for them, from now on
    /// ([`crate::token_policy`]).
    pub fn set_token_grants(&mut self, source: Box<dyn TokenGrantSource>) {
        self.token_grants = Some(source);
    }

    /// The token grants of `run`'s project as they are now; [`TokenGrants::Off`] with no source.
    pub fn token_grants_for(&self, run: &str) -> TokenGrants {
        self.token_grants
            .as_ref()
            .map_or(TokenGrants::Off, |source| source.grants(run))
    }

    /// Offers every spreading fan-out to `placement` before its branches start, from now on
    /// ([`crate::fan_placement`]).
    /// A placement is only installed by a hosted job, so it also marks this runtime as driven by
    /// one ([`Self::set_give_back_consumer`]).
    pub fn set_fan_placement(&mut self, placement: Box<dyn FanPlacement>) {
        self.fan_placement = Some(placement);
        self.give_back_consumer = true;
    }

    /// Sets whether a hosted job drives this runtime: one reads each run's give-back
    /// ([`Self::given_back`]) from the lanes' status and cancels the run, whose cancel ends it as
    /// given back. A hosted job sets it whether or not a fan placement is installed; otherwise a
    /// run reaching a give-back end ends itself, as that cancel would end it.
    pub fn set_give_back_consumer(&mut self, on: bool) {
        self.give_back_consumer = on;
    }

    /// Sets the hard cut of the hosted job this engine runs in, in seconds since the Unix epoch:
    /// every node started from now on gets it as `BONGOS_JOB_DEADLINE`. `None` clears it.
    pub fn set_job_deadline(&mut self, deadline: Option<u64>) {
        self.job_deadline = deadline;
    }

    /// How the gate about to open on `key` of run `index` closes (a matching rule, else the
    /// project's unattended approvals); `None` when it asks: no source, the key's node has no
    /// gate of its own, the run's record was not read, or nothing closes it.
    fn gate_policy(&self, index: usize, key: &NodeKey) -> Option<GateClose> {
        let source = self.gate_rules.as_ref()?;
        let run = &self.runs[index];
        run.definition.node(&key.node)?.gate.as_ref()?;
        let facts = run.binding.as_ref()?.setup.gate.as_ref()?;
        let unattended = source.unattended(&run.id);
        closing_rule(
            &source.rules(&run.id),
            facts,
            &key.node,
            unattended.as_deref(),
        )
    }

    /// How the run-end gate about to open on `key` of run `index` is settled without asking
    /// ([`run_end_close`]); `None` when it asks: no source, the run's project not switched on, the
    /// run's record not read, or nothing closes it.
    fn run_end_policy(&self, index: usize, key: &NodeKey, question: &str) -> Option<RunEndClose> {
        let source = self.gate_rules.as_ref()?;
        let run = &self.runs[index];
        let unattended = source.unattended(&run.id)?;
        let facts = run.binding.as_ref()?.setup.gate.as_ref()?;
        run_end_close(
            &source.rules(&run.id),
            facts,
            &key.node,
            question,
            Some(&unattended),
        )
    }

    /// Asks `admission` before every start of a key from now on ([`NodeAdmission`]).
    pub fn set_admission(&mut self, admission: Box<dyn NodeAdmission>) {
        self.admission = Some(admission);
    }

    /// Whether an admission is set.
    pub fn has_admission(&self) -> bool {
        self.admission.is_some()
    }

    /// The keys of run `id` waiting for their admission, with why.
    pub fn pool_waiting(&self, id: &str) -> Vec<(NodeKey, NodeWait)> {
        self.find(id)
            .map(|index| {
                self.runs[index]
                    .pool_waiting
                    .iter()
                    .map(|(key, wait)| (key.clone(), wait.wait.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The admission's answer for `key` of run `index`: `Go` with none set.
    fn admit(&mut self, index: usize, key: &NodeKey) -> Admission {
        let run = &self.runs[index];
        match self.admission.as_mut() {
            Some(admission) => admission.admit(&run.id, &run.definition, key),
            None => Admission::Go,
        }
    }

    /// Tells the admission that `key` of run `id` ended or no longer waits.
    fn admission_finished(&mut self, id: &str, key: &NodeKey) {
        if let Some(admission) = self.admission.as_mut() {
            admission.finished(id, key);
        }
    }

    /// Drops the waiting keys of run `index` and tells the admission: the run is over (`ended`)
    /// or waits for a person.
    fn release_run(&mut self, index: usize, ended: bool) {
        let run = &mut self.runs[index];
        run.pool_waiting.clear();
        if let Some(admission) = self.admission.as_mut() {
            if ended {
                admission.run_ended(&run.id);
            } else {
                admission.run_waiting(&run.id);
            }
        }
    }

    /// The store of the grants to run without the OS sandbox.
    pub fn consents(&self) -> &Arc<dyn RunConsentStore> {
        &self.consents
    }

    /// Keeps the grants in `store` from now on; the grants of the old store are not carried over.
    pub fn set_consents(&mut self, store: Arc<dyn RunConsentStore>) {
        self.consents = store;
    }

    /// Run `id`'s grant to run without the OS sandbox. A heal run and a test-mode run never have
    /// one, whatever the store holds.
    pub fn sandbox_grant(&self, id: &str) -> Option<Grant> {
        if self
            .find(id)
            .is_some_and(|index| self.is_heal(index) || self.run_test_mode(index))
        {
            return None;
        }
        self.consents.granted(id, &ConsentScope::Sandbox)
    }

    /// Whether the run at `index` was started by the healer, by the runtime's word or its facts.
    fn is_heal(&self, index: usize) -> bool {
        let run = &self.runs[index];
        run.started_by == StartedBy::Healer
            || run
                .binding
                .as_ref()
                .is_some_and(|binding| binding.setup.facts.started_by == Some(StartedBy::Healer))
    }

    /// Answers the pending ask of run `id` to run without the OS sandbox: appends
    /// `ConsentAnswered`, and only once it is written grants the run in the store when allowed.
    /// Replay of the answer releases the held keys (allowed: ready to start, here with the grant;
    /// stopped: failed `SandboxRefused`), so the run is queued again. Refused with nothing
    /// pending; a failed write refuses the answer and leaves the ask pending, with no grant.
    pub fn answer_consent(
        &mut self,
        id: &str,
        allowed: bool,
        by: &str,
        at: String,
    ) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        if self.runs[index].state().consent_pending.is_none() {
            return Err(RuntimeError::NothingAsked(id.to_string()));
        }
        let event = Event::ConsentAnswered {
            allowed,
            by: by.to_string(),
            at: at.clone(),
        };
        if let Err(error) = self.runs[index].try_append(event) {
            return Err(RuntimeError::Io(format!(
                "could not record the answer for run {id}: {error}"
            )));
        }
        // A heal run's or a test-mode run's answer is recorded but never granted.
        if allowed && !self.is_heal(index) && !self.run_test_mode(index) {
            self.consents.grant(
                id,
                ConsentScope::Sandbox,
                Grant {
                    at,
                    by: by.to_string(),
                },
            );
        }
        self.requeue(index);
        Ok(())
    }

    /// Records who started run `id`: a lane's or a landing check's run does not count toward
    /// `max_concurrent_runs` ([`StartedBy::counts_toward_run_limit`]).
    pub fn set_started_by(&mut self, id: &str, started_by: StartedBy) {
        if let Some(index) = self.find(id) {
            self.runs[index].started_by = started_by;
        }
    }

    /// Keeps queued run `id` from being admitted (it stays Queued) until [`Runtime::let_start`].
    pub fn hold_back(&mut self, id: &str) {
        if self.find(id).is_some() {
            self.held_back.insert(id.to_string());
        }
    }

    /// Lets a run held back by [`Runtime::hold_back`] be admitted at the next tick.
    pub fn let_start(&mut self, id: &str) {
        self.held_back.remove(id);
    }

    /// Whether run `id` is held back.
    pub fn is_held_back(&self, id: &str) -> bool {
        self.held_back.contains(id)
    }

    /// Whether run `id` has started anything: a try, a gate or a merge.
    pub fn has_begun(&self, id: &str) -> bool {
        self.find(id)
            .is_some_and(|index| self.runs[index].has_begun())
    }

    /// Starts no new node in any run from now on (the running ones finish and are recorded),
    /// until [`Runtime::undrain`]. The receiver resolves once no node process runs: gates and
    /// sleeping polls hold none, and a checks key counts as parked once
    /// [`Runtime::checks_drained`] recorded it. An undrain before then drops it unresolved
    /// (`Canceled`).
    pub fn drain(&mut self) -> oneshot::Receiver<()> {
        self.draining = true;
        // A verification process is a re-read that runs again from its start: a drain stops it
        // at once and keeps its request, which starts again after an undrain (or, after a
        // handover, its run's checks run again in the process it went to).
        for index in 0..self.runs.len() {
            self.stop_process(index, true);
        }
        let (sender, receiver) = oneshot::channel();
        self.drain_waiters.push(sender);
        self.notify_drained();
        receiver
    }

    /// Cancels a drain: nodes start again at the next tick, and the drains still waiting are
    /// dropped unresolved.
    pub fn undrain(&mut self) {
        self.draining = false;
        self.drain_waiters.clear();
    }

    /// Whether a drain is in force.
    pub fn is_draining(&self) -> bool {
        self.draining
    }

    /// The node tries in flight across all runs, checks keys included.
    pub fn nodes_in_flight(&self) -> usize {
        self.runs.iter().map(|run| run.in_flight.len()).sum()
    }

    /// Stops the try of checks key `key` of run `id` for a drain and appends `ChecksDrained`:
    /// the key no longer runs, and the run starts it again from its checkpoint once nodes start
    /// again (here after an undrain, or in the process the run is handed over to).
    pub fn checks_drained(&mut self, id: &str, key: &NodeKey) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        let run = &mut self.runs[index];
        let is_checks = run
            .definition
            .node(&key.node)
            .is_some_and(bongos_workflow_model::definition::Node::is_checks);
        if !is_checks || !run.in_flight.remove(key) {
            return Err(RuntimeError::Io(format!(
                "run {id} has no check of {key} in flight"
            )));
        }
        self.stop_tries(vec![(id.to_string(), key.clone())]);
        self.runs[index].append(Event::ChecksDrained { key: key.clone() });
        self.notify_drained();
        Ok(())
    }

    /// Appends `HandedOver { to_pid }` to every loaded run that is not over, once each.
    pub fn hand_over(&mut self, to_pid: u32) {
        for run in &mut self.runs {
            if !run.state().is_over() {
                run.append(Event::HandedOver { to_pid });
            }
        }
    }

    /// [`Self::hand_over`] for the runs `ids` only: `HandedOver { to_pid }` once to each of
    /// them that is loaded and not over.
    pub fn hand_over_runs(&mut self, to_pid: u32, ids: &[String]) {
        for run in &mut self.runs {
            if ids.contains(&run.id) && !run.state().is_over() {
                run.append(Event::HandedOver { to_pid });
            }
        }
    }

    /// Drops run `id` from the runtime without appending any event or stopping anything (a run
    /// handed over belongs to the other process now). Whether it was loaded.
    pub fn unload(&mut self, id: &str) -> bool {
        let Some(index) = self.find(id) else {
            return false;
        };
        self.forget(index);
        self.notify_drained();
        true
    }

    /// Resolves every drain waiting once nothing is in flight.
    fn notify_drained(&mut self) {
        if self.draining && self.nodes_in_flight() == 0 {
            for waiter in self.drain_waiters.drain(..) {
                waiter.send(()).ok();
            }
        }
    }

    /// What [`scheduler::step`] gives run `index` now, less every start while draining.
    /// The keys waiting for their admission hold no session slot, so the scheduler gets room for
    /// them on top of the free slots; the step starts no more than the free slots
    /// ([`Runtime::step_runs`]).
    fn commands(&self, index: usize, state: &RunState) -> Vec<Command> {
        let run = &self.runs[index];
        let waiting = run
            .pool_waiting
            .keys()
            .filter(|key| holds_session(&run.definition, key))
            .count();
        let mut free = self.limits.free_sessions(self.sessions_in_flight()) + waiting;
        // A scripted key holds no session: the scheduler offers every ready key of a run with a
        // script, and the step starts no more live ones than the free slots.
        if !run.scripts.is_empty() {
            free = usize::MAX / 2;
        }
        let mut commands = scheduler::step(
            &self.runs[index].definition,
            state,
            &self.limits_for(index),
            free,
        );
        if self.draining {
            commands.retain(|command| !matches!(command, Command::Start(_)));
        }
        commands
    }

    /// Runs the program nodes whose `use` is registered in `builtins` through them.
    pub fn set_builtins(&mut self, builtins: BuiltinNodes) {
        self.builtins = builtins;
    }

    pub fn builtins(&self) -> &BuiltinNodes {
        &self.builtins
    }

    /// With `hold` on, a run the scheduler ends succeeded is not ended: it is held for the engine,
    /// which takes it with [`Runtime::take_settling`] (to deliver its outcomes, offer the final
    /// merge and complete its todo) and ends it with [`Runtime::settle`]. Off by default, when the
    /// scheduler's end is appended as it comes.
    pub fn hold_success(&mut self, hold: bool) {
        self.hold_success = hold;
    }

    /// The runs held at a succeeded end since the last call, oldest first. Each is taken once:
    /// it is offered again only after a [`Settlement::Wait`] gate closes.
    pub fn take_settling(&mut self) -> Vec<String> {
        std::mem::take(&mut self.settling)
    }

    /// Ends or holds a run taken with [`Runtime::take_settling`]. Refused when the run is over
    /// (cancelled meanwhile, say) or the scheduler would no longer end it succeeded.
    pub fn settle(&mut self, id: &str, settlement: Settlement) -> Result<(), RuntimeError> {
        self.settle_noted(id, settlement, None)
    }

    /// [`Self::settle`], with `note` on the `Ended` it appends (a gate it opens has none).
    pub fn settle_noted(
        &mut self,
        id: &str,
        settlement: Settlement,
        note: Option<String>,
    ) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        let state = self.runs[index].state();
        let free = self.limits.free_sessions(self.sessions_in_flight());
        let ends_succeeded = scheduler::step(
            &self.runs[index].definition,
            &state,
            &self.limits_for(index),
            free,
        )
        .iter()
        .any(|command| {
            matches!(
                command,
                Command::End {
                    state: record::EndState::Succeeded,
                    ..
                }
            )
        });
        if !ends_succeeded || !state.open_gates.is_empty() || !self.runs[index].in_flight.is_empty()
        {
            return Err(RuntimeError::Io(format!(
                "run {id} is not waiting to end succeeded"
            )));
        }
        let run_end = match &settlement {
            Settlement::Wait { key, question } => self.run_end_policy(index, key, question),
            _ => None,
        };
        let run = &mut self.runs[index];
        match settlement {
            Settlement::Succeed => run.append(Event::Ended {
                state: record::EndState::Succeeded,
                failure: None,
                note,
            }),
            Settlement::Fail(failure) => run.append(Event::Ended {
                state: record::EndState::Failed,
                failure: Some(failure),
                note,
            }),
            Settlement::Wait { key, question } => {
                let opened = Event::GateOpened {
                    key: key.clone(),
                    question: question.clone(),
                    person_only: false,
                };
                match run_end {
                    None => run.append(opened),
                    // Closed by policy: the scheduler offers the end again, as after a person's
                    // approval.
                    Some(RunEndClose::Close(close)) => {
                        run.append_all(policy_close(opened, key, question, close));
                        self.hold(index);
                        self.requeue(index);
                        return Ok(());
                    }
                    Some(RunEndClose::Fail(reason, text)) => run.append(Event::Ended {
                        state: record::EndState::Failed,
                        failure: Some(Failure::new(reason, None, text)),
                        note,
                    }),
                }
            }
            Settlement::EnvWait(wait) => run.append(Event::EnvWaitStarted { key: None, wait }),
        }
        self.hold(index);
        Ok(())
    }

    pub fn runner(&self) -> &R {
        &self.runner
    }

    pub fn runner_mut(&mut self) -> &mut R {
        &mut self.runner
    }

    pub fn set_limits(&mut self, limits: Limits) {
        self.limits = limits;
    }

    /// The limits for run `index`: the current ones with the loop bound of the run's attempt, and
    /// every spread offered to [`Self::spread`] unless a drain is in force (a drain only postpones
    /// placement); a spread with no placement set is kept here (logging `FanKept`), so a kept
    /// branch reads the same frozen document as a placed one.
    fn limits_for(&self, index: usize) -> Limits {
        Limits {
            loop_bound: self.runs[index].loop_bound,
            place_spread: !self.draining,
            ..self.limits
        }
    }

    /// The limits in force for run `id`: the current ones with its attempt's loop bound.
    pub fn run_limits(&self, id: &str) -> Limits {
        self.find(id)
            .map_or(self.limits, |index| self.limits_for(index))
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// How many executing runs count toward `max_concurrent_runs`
    /// ([`StartedBy::counts_toward_run_limit`]), with the slots test cases hold.
    pub fn hand_started_executing(&self) -> usize {
        self.case_slots
            + self
                .runs
                .iter()
                .filter(|run| {
                    run.status == Status::Executing && run.started_by.counts_toward_run_limit()
                })
                .count()
    }

    /// Takes a run slot for a test case that runs in another runtime, until
    /// [`Self::release_case_slot`].
    pub fn take_case_slot(&mut self) {
        self.case_slots += 1;
    }

    pub fn release_case_slot(&mut self) {
        self.case_slots = self.case_slots.saturating_sub(1);
    }

    /// Whether a new hand-started run would be admitted now, under `max_concurrent_runs`.
    pub fn admits_hand_started(&self) -> bool {
        self.limits.admits_run(self.hand_started_executing())
    }

    /// The ids of the loaded runs, in start order.
    pub fn run_ids(&self) -> Vec<String> {
        self.runs.iter().map(|run| run.id.clone()).collect()
    }

    /// The replayed state of run `id`.
    pub fn state(&self, id: &str) -> Option<RunState> {
        self.find(id).map(|index| self.runs[index].state())
    }

    /// The events of run `id`, as in its log.
    pub fn events(&self, id: &str) -> Option<&[Event]> {
        self.find(id)
            .map(|index| self.runs[index].events.as_slice())
    }

    /// The place of run `id` among the runs waiting for a run slot (1 is next), `None` when it
    /// does not wait for one.
    pub fn queue_position(&self, id: &str) -> Option<usize> {
        self.queue
            .iter()
            .position(|queued| queued == id)
            .map(|index| index + 1)
    }

    /// Whether run `id` is waiting for a run slot.
    pub fn is_queued(&self, id: &str) -> bool {
        self.queue.iter().any(|queued| queued == id)
    }

    /// The processes executing across all runs that hold a session slot (a checks node's key
    /// holds none).
    pub fn sessions_in_flight(&self) -> usize {
        self.runs.iter().map(LiveRun::sessions).sum()
    }

    /// Starts a new run: creates its log with `Created` and queues it for a run slot; the next
    /// [`Runtime::tick`] starts it, or appends `Queued` while every slot is taken.
    pub fn add(&mut self, spec: RunSpec) -> Result<(), RuntimeError> {
        if self.find(&spec.id).is_some() {
            return Err(RuntimeError::Duplicate(spec.id));
        }
        let mut run = open_run(spec)?;
        if run.events.is_empty() {
            run.append(Event::Created);
        }
        self.queue.push_back(run.id.clone());
        run.status = Status::Queued;
        self.runs.push(run);
        Ok(())
    }

    /// Keeps `binding` as the context of run `id`, to hand to its node starts, and gives it to
    /// the runner.
    pub fn bind(&mut self, id: &str, binding: RunBinding) {
        if let Some(index) = self.find(id) {
            self.runs[index].binding = Some(binding.clone());
        }
        self.runner.bind(id, binding);
    }

    /// Loads a run after a relaunch; [`Runtime::load_all`] with one run.
    pub fn load(&mut self, spec: RunSpec) -> Result<Vec<(NodeKey, OrphanOutcome)>, RuntimeError> {
        self.load_all(vec![spec])?
            .pop()
            .unwrap_or_else(|| Ok(Vec::new()))
    }

    /// Loads runs after a relaunch. First every process the logs record as running (or
    /// interrupted with a process) is stopped when its pid is alive with the recorded start time,
    /// all runs' processes together in one shared grace period; a pid with another start time is
    /// a different process and is left alone. Then a run with a started key and no finish is
    /// marked interrupted with every such key. An interrupted, halted, ended or cancelled run gets
    /// no command until Kyle acts; any other run (queued, at a gate, with a sleeping poll) waits
    /// for a run slot like a new one. Nothing starts here. A duplicate id loads none of them. A log
    /// that cannot be opened is logged and skips only that run. Returns one entry per spec, in
    /// `specs` order: the run's orphan outcomes, or the error that kept it from loading.
    pub fn load_all(
        &mut self,
        specs: Vec<RunSpec>,
    ) -> Result<Vec<Result<Vec<(NodeKey, OrphanOutcome)>, RuntimeError>>, RuntimeError> {
        let mut runs: Vec<LiveRun> = Vec::with_capacity(specs.len());
        // Per spec: the failed open's error, or `None` for a run that opened (in `runs` order).
        let mut failures: Vec<Option<RuntimeError>> = Vec::with_capacity(specs.len());
        for spec in specs {
            if self.find(&spec.id).is_some() || runs.iter().any(|run| run.id == spec.id) {
                return Err(RuntimeError::Duplicate(spec.id));
            }
            let id = spec.id.clone();
            match open_run(spec) {
                Ok(run) => {
                    runs.push(run);
                    failures.push(None);
                }
                Err(error) => {
                    log::error!("workflows: run {id} not loaded: {error}");
                    failures.push(Some(error));
                }
            }
        }
        let mut keys: Vec<Vec<NodeKey>> = Vec::with_capacity(runs.len());
        let mut records: Vec<ProcessRecord> = Vec::new();
        for run in &runs {
            let state = run.state();
            let (run_keys, run_records): (Vec<NodeKey>, Vec<ProcessRecord>) =
                state
                    .running
                    .iter()
                    // A key placed elsewhere has no process here.
                    .filter(|(key, _)| !state.placed.contains_key(*key))
                    .chain(state.interrupted.iter().filter_map(|(key, running)| {
                        running.as_ref().map(|running| (key, running))
                    }))
                    .map(|(key, running)| (key.clone(), process_record(running)))
                    // A verification process a crash left behind is killed like a node's.
                    .chain(
                        state
                            .verify_running
                            .as_ref()
                            .map(|running| (NodeKey::verify_pre(), process_record(running))),
                    )
                    .unzip();
            keys.push(run_keys);
            records.extend(run_records);
        }
        let mut outcomes = kill_orphans(&records).into_iter();
        let mut orphans = Vec::with_capacity(runs.len());
        for (mut run, run_keys) in runs.into_iter().zip(keys) {
            orphans.push(
                run_keys
                    .into_iter()
                    .zip(outcomes.by_ref())
                    .collect::<Vec<_>>(),
            );
            let state = run.state();
            // A key placed elsewhere still runs there: it is not interrupted.
            let interrupted = local_running(&state);
            if !interrupted.is_empty() && !state.halted && !state.is_over() {
                run.append(Event::Interrupted { keys: interrupted });
            }
            if state.verify_running.is_some() && !state.is_over() {
                // Its phase runs again from its start; the process itself was stopped above.
                run.append(Event::Interrupted {
                    keys: vec![NodeKey::verify_pre()],
                });
            }
            let state = run.state();
            if state.post_passed && state.ended.is_none() && !state.cancelled {
                // Every check passed and only the end was missing: it ends succeeded, and
                // nothing of its settlement runs again.
                run.append(Event::Ended {
                    state: record::EndState::Succeeded,
                    failure: None,
                    note: None,
                });
            }
            let state = run.state();
            // Replay never grants: a run loaded from disk starts with no grant, so a key its
            // log released from an ask asks again.
            self.consents.forget(&run.id);
            self.recover_builtins(&run, &state);
            if LiveRun::is_held(&state) {
                // An uncleared wait of the whole run raised by its checks wins over their
                // markers: the phase runs again only once the wait clears ([`Self::requeue`]).
                run.status = Status::Held;
            } else if self.hold_success
                && (state.ending.is_some() || verifying_end(&state))
                && state.open_gates.is_empty()
            {
                // Waiting at its success end while its graph edits land or its checks run: never
                // queued, so it never executes again; the engine re-enters the landing or the
                // phase its markers name as it settles the run.
                run.status = Status::Held;
                if !self.settling.contains(&run.id) {
                    self.settling.push(run.id.clone());
                }
            } else {
                run.status = Status::Queued;
                self.queue.push_back(run.id.clone());
            }
            if !state.placed.is_empty() {
                self.to_adopt.push(run.id.clone());
            }
            self.runs.push(run);
        }
        let mut orphans = orphans.into_iter();
        Ok(failures
            .into_iter()
            .map(|failure| match failure {
                Some(error) => Err(error),
                None => Ok(orphans.next().unwrap_or_default()),
            })
            .collect())
    }

    /// One pass of the run loop: appends the tries that ended, admits queued runs while run slots
    /// are free, and carries out what [`scheduler::step`] gives each executing run, until nothing
    /// changes. Whether anything changed. With no app to freeze in, a fan with a node running a
    /// detached built-in stays here ([`fan_placement::freeze_without_app`]).
    pub fn tick(&mut self) -> bool {
        let detached = self.detached_programs.clone();
        self.tick_with(&mut fan_placement::freeze_without_app(&detached))
    }

    /// [`Self::tick`], where a spread fan placed elsewhere carries what `freeze` froze for its
    /// built-in nodes ([`fan_placement::frozen_of`]).
    pub fn tick_with(&mut self, freeze: &mut fan_placement::Freeze) -> bool {
        let changed = self.run_rounds(freeze);
        self.notify_drained();
        changed
    }

    fn run_rounds(&mut self, freeze: &mut fan_placement::Freeze) -> bool {
        if self.quitting {
            return false;
        }
        // A spread whose placement asked to wait is offered again from this tick on.
        self.spread_waits.clear();
        let mut changed = self.take_finishes();
        changed |= self.check_caps();
        for _ in 0..MAX_ROUNDS {
            let lifted = self.lift_start_gates();
            let woken = self.wake_parked();
            let admitted = self.start_processes() | self.admit_queued();
            let stepped = self.step_runs(freeze);
            if !lifted && !woken && !admitted && !stepped {
                return changed;
            }
            changed = true;
        }
        log::error!("workflows: the run loop did not settle in {MAX_ROUNDS} rounds");
        changed
    }

    /// Halts run `id`: stops its processes within 5 s and appends `Halted`. The stopped keys stay
    /// recorded as running, so a resume reruns them ([`scheduler::resume_set`]).
    pub fn halt(&mut self, id: &str) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        self.stop_in_flight(&[index]);
        let run = &mut self.runs[index];
        if !run.state().halted {
            run.append(Event::Halted);
            log::info!("{}", halt_line(id, &run.events));
        }
        // A run held back at its workflow's instance limit stays held back while halted, so a
        // resume does not start it past the limit.
        let held_back = self.held_back.contains(id);
        self.hold(index);
        if held_back {
            self.held_back.insert(id.to_string());
        }
        self.notify_drained();
        Ok(())
    }

    /// Stops the try in flight of `key` of run `id` the way [`Self::halt`] stops every try, and
    /// finishes it as failed with `reason`, so the node's own `retries` follow (unless `stop`
    /// holds the retry; an uncounted stop uses none of them). `stop` is recorded on the finish.
    /// Nothing else of the run stops. Refused when `key` has no try in flight.
    pub fn stop_try(
        &mut self,
        id: &str,
        key: &NodeKey,
        reason: FailureReason,
        stop: StopOptions,
    ) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        let run = &mut self.runs[index];
        if key.is_verify() || !run.in_flight.remove(key) {
            return Err(RuntimeError::NoTryRunning(id.to_string(), key.clone()));
        }
        let try_number = run.next_try(key).saturating_sub(1).max(1);
        self.stop_tries(vec![(id.to_string(), key.clone())]);
        self.runs[index].builtins.remove(key);
        self.append_finish_with(
            index,
            Finish {
                run: id.to_string(),
                key: key.clone(),
                try_number,
                outcome: Err(Failure::new(
                    reason,
                    Some(key.clone()),
                    format!("stopped: {}", reason.label()),
                )),
                cost_usd: 0.0,
                turns: None,
                elapsed_ms: 0,
                session_id: None,
                confinement_refusals: Vec::new(),
                agent: AgentEnd::default(),
            },
            stop,
        );
        Ok(())
    }

    /// Cancels run `id` (also closing out a Failed run): stops its processes within 5 s, tells
    /// the placement to give up what of it is placed, and appends `Cancelled`. A run whose
    /// placement gave its task back ([`Self::given_back`]) first gets a failed `Ended` whose
    /// failure and note say so, with its class and reason: its end is written before the job
    /// that cancels it releases the claim.
    pub fn cancel(&mut self, id: &str) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        self.stop_in_flight(&[index]);
        self.release_placed(id);
        self.drop_landings(index);
        self.spread_waiting.retain(|(run, _)| run != id);
        self.end_given_back(index);
        self.runs[index].append(Event::Cancelled);
        self.hold(index);
        self.notify_drained();
        Ok(())
    }

    /// Takes the give-back of run `index` and, when the run is not over, ends it Failed with the
    /// give-back's text as failure and note.
    fn end_given_back(&mut self, index: usize) {
        let id = self.runs[index].id.clone();
        if let Some(given) = self.given_back.remove(&id)
            && !self.runs[index].state().is_over()
        {
            let text = given.text();
            self.runs[index].append(Event::Ended {
                state: record::EndState::Failed,
                failure: Some(Failure::new(
                    FailureReason::InterruptedNotResumed,
                    None,
                    text.clone(),
                )),
                note: Some(text),
            });
        }
    }

    /// Tells the placement once to give up what of run `id` is placed.
    fn release_placed(&mut self, id: &str) {
        if let Some(placement) = self.fan_placement.as_mut()
            && self.placement_released.insert(id.to_string())
        {
            placement.cancel(id);
        }
    }

    /// Gives up what a run that ended (whichever way) had placed, once per run.
    fn release_ended_placements(&mut self) {
        if self.fan_placement.is_none() {
            return;
        }
        let ended: Vec<String> = self
            .runs
            .iter()
            .filter(|run| {
                !self.placement_released.contains(&run.id)
                    && run
                        .events
                        .iter()
                        .any(|event| matches!(event, Event::FanPlaced { .. }))
            })
            // Over, not only with keys still placed: a join that takes its first branch ends
            // the others as failed finishes, which also takes them out of the placed set.
            .filter(|run| {
                let state = run.state();
                state.cancelled || state.ended.is_some()
            })
            .map(|run| run.id.clone())
            .collect();
        for id in ended {
            self.release_placed(&id);
        }
    }

    /// Refuses the start of run `id`: appends a failed `Ended` with `failure`, then `Cancelled`,
    /// which closes the run out so it never counts as active.
    pub fn refuse_start(&mut self, id: &str, failure: Failure) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        self.runs[index].append(Event::Ended {
            state: record::EndState::Failed,
            failure: Some(failure),
            note: None,
        });
        self.runs[index].append(Event::Cancelled);
        self.hold(index);
        self.notify_drained();
        Ok(())
    }

    /// Pauses run `id`: appends `Paused`. No new key starts; the running ones finish, and the
    /// run ends once nothing is left to do (the scheduler's paused rule).
    pub fn pause(&mut self, id: &str) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        if !self.runs[index].state().paused {
            self.runs[index].append(Event::Paused);
        }
        Ok(())
    }

    /// Resumes run `id`: appends `EnvWaitCleared` (by a person) for each environment wait, and
    /// `Resumed` when it was paused, halted or held, then starts a new
    /// try of every key a halt stopped, a quit interrupted or a hold named
    /// ([`scheduler::resume_set`] less the keys still in flight), in the same worktree. A resumed
    /// try does not count against `retries`, and completed keys are not rerun. The run then
    /// waits for a run slot. The keys started.
    pub fn resume(&mut self, id: &str) -> Result<Vec<NodeKey>, RuntimeError> {
        let index = self.live(id)?;
        if self.draining {
            return Err(RuntimeError::Draining);
        }
        let state = self.runs[index].state();
        // The cap is whatever the limits say now (`set_limits` follows the settings), never a
        // value kept from when the run halted.
        if let Some((_, cost)) = cap_crossing(&state, self.limits.run_max_cost_usd) {
            return Err(RuntimeError::OverCap {
                run: id.to_string(),
                cost,
            });
        }
        // A person's resume clears every environment wait of the run: each waiting key reruns.
        for key in state.env_waits.keys() {
            self.runs[index].append(Event::EnvWaitCleared {
                key: key.clone(),
                by: ClearedBy::Person,
                at: None,
            });
        }
        if state.paused || state.halted || !state.held.is_empty() {
            self.runs[index].append(Event::Resumed);
        }
        let keys: Vec<NodeKey> = scheduler::resume_set(&state)
            .into_iter()
            .filter(|key| {
                !self.runs[index].in_flight.contains(key)
                    && !self.runs[index].landing.contains_key(key)
            })
            .collect();
        for key in &keys {
            self.start(index, key.clone(), true);
        }
        self.requeue(index);
        Ok(keys)
    }

    /// Passes the judge's halt of run `id` for the person `by`, then resumes it
    /// ([`Self::resume`]): `Verified { Pre, PassedByPerson { by } }` is written first, so the
    /// run's success end goes on after its checks before the advance and neither they nor the
    /// judge run again, even when a crash comes before the `Resumed`. The caller decides who
    /// may pass it; refused when the run is not halted by its judge.
    pub fn pass_judge_halt(&mut self, id: &str, by: &str) -> Result<Vec<NodeKey>, RuntimeError> {
        let index = self.live(id)?;
        if self.draining {
            return Err(RuntimeError::Draining);
        }
        let state = self.runs[index].state();
        if state.judge_halt().is_none() {
            return Err(RuntimeError::Io(format!(
                "run {id} is not halted by its judge"
            )));
        }
        if let Some((_, cost)) = cap_crossing(&state, self.limits.run_max_cost_usd) {
            return Err(RuntimeError::OverCap {
                run: id.to_string(),
                cost,
            });
        }
        self.runs[index]
            .try_append(Event::Verified {
                phase: VerifyPhase::Pre,
                outcome: VerifyOutcome::PassedByPerson { by: by.to_string() },
            })
            .map_err(|error| {
                RuntimeError::Io(format!("could not record the pass of run {id}: {error}"))
            })?;
        self.resume(id)
    }

    /// Starts a new try of `key` now (a retry step) and queues the run for a slot; a built-in with
    /// a start gate opens it instead and its approval starts the try. On a failed run the start,
    /// or that gate, reopens it and gives the key its full retries again
    /// ([`RunState::retry_floors`]), whatever the earlier tries spent or a cancelled gate failed.
    pub fn rerun(&mut self, id: &str, key: NodeKey) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        if self.draining {
            return Err(RuntimeError::Draining);
        }
        if let Some((_, cost)) =
            cap_crossing(&self.runs[index].state(), self.limits.run_max_cost_usd)
        {
            return Err(RuntimeError::OverCap {
                run: id.to_string(),
                cost,
            });
        }
        // A retry step of a blocked step lets it go and reruns it from its start.
        if self.runs[index].state().blocked.contains_key(&key) {
            self.runs[index].append(Event::Unblocked {
                key: key.clone(),
                by: RETRY_STEP_BY.to_string(),
                answer: None,
                rerun: true,
            });
        }
        self.start(index, key, true);
        self.requeue(index);
        Ok(())
    }

    /// Continues run `id` on `definition`, revision `rev` of the run (`DefinitionReloaded`).
    pub fn reload_definition(
        &mut self,
        id: &str,
        definition: Definition,
        rev: u32,
    ) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        let run = &mut self.runs[index];
        run.definition = definition;
        run.append(Event::DefinitionReloaded { rev });
        Ok(())
    }

    /// Closes the open gate of `key` (`GateClosed`); the run continues at its next tick. Refused
    /// when no gate is open there (a second approval finds none), and for a built-in's start
    /// gate with an edit or a comment: its question is the exact text, so it is approved as is.
    pub fn close_gate(
        &mut self,
        id: &str,
        key: NodeKey,
        by: &str,
        edit: Option<Value>,
        comment: Option<String>,
    ) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        let state = self.runs[index].state();
        if !state.open_gates.contains_key(&key) {
            return Err(RuntimeError::NoGate(key));
        }
        if state.person_only_gates.contains(&key) && (edit.is_some() || comment.is_some()) {
            return Err(RuntimeError::StartGate(START_GATE_AS_IS.to_string()));
        }
        self.runs[index].append(Event::GateClosed {
            key,
            by: by.to_string(),
            edit,
            comment,
        });
        self.requeue(index);
        Ok(())
    }

    /// Cancels the start gate of `key`: the key fails with `GateCancelled`, which is never
    /// retried, as one try that never ran (`NodeStarted` with pid 0, then its `NodeFinished`).
    /// The start spends the gate. Refused when no start gate is open at `key`.
    pub fn cancel_gate(&mut self, id: &str, key: NodeKey) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        if !self.runs[index].state().person_only_gates.contains(&key) {
            return Err(RuntimeError::NoGate(key));
        }
        let run = &mut self.runs[index];
        let try_number = run.next_try(&key);
        let failure = Failure::new(
            FailureReason::GateCancelled,
            Some(key.clone()),
            "a person cancelled the step before it started",
        );
        run.append(Event::NodeStarted {
            key: key.clone(),
            try_number,
            pid: 0,
            pid_start_time: 0,
        });
        run.append(Event::NodeFinished {
            key,
            try_number,
            result: None,
            failure: Some(failure),
            cost_usd: 0.0,
            turns: None,
            elapsed_ms: 0,
            session_id: None,
            confinement_refusals: Vec::new(),
            tokens: None,
            stop: Default::default(),
        });
        self.requeue(index);
        Ok(())
    }

    /// Records a merge the engine made for run `id` itself, outside any join (the final merge
    /// of a definition with no merge node): `BranchMerged` with `join` and no branch. The
    /// scheduler matches merges to its joins by name, so it never counts this one.
    pub fn record_merge(&mut self, id: &str, join: &str, sha: String) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        self.runs[index].append(Event::BranchMerged {
            join: join.to_string(),
            branch: Vec::new(),
            sha,
        });
        Ok(())
    }

    /// Drops run `id` from the runtime, stopping its tries in flight first. Its log stays on
    /// disk. Whether it was loaded.
    pub fn remove(&mut self, id: &str) -> bool {
        let Some(index) = self.find(id) else {
            return false;
        };
        self.stop_in_flight(&[index]);
        self.forget(index);
        self.notify_drained();
        true
    }

    /// Drops run `index` from every list, and its binding from the runner.
    fn forget(&mut self, index: usize) {
        // What the run asked for or holds in this process goes with it.
        self.release_run(index, true);
        let run = self.runs.remove(index);
        self.queue.retain(|queued| *queued != run.id);
        self.settling.retain(|settling| *settling != run.id);
        self.held_back.remove(&run.id);
        self.placement_released.remove(&run.id);
        self.start_gates.forget_run(&run.id);
        self.runner.unbind(&run.id);
        // A run dropped here (a restart, a handover) takes its grant with it.
        self.consents.forget(&run.id);
    }

    /// The definition run `id` runs now.
    pub fn definition(&self, id: &str) -> Option<&Definition> {
        self.find(id).map(|index| &self.runs[index].definition)
    }

    /// The keys of run `id` with a try in flight in this runtime.
    pub fn in_flight(&self, id: &str) -> Vec<NodeKey> {
        self.find(id)
            .map(|index| self.runs[index].in_flight.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Queues a held or parked run for a run slot again, after Kyle acted on it.
    fn requeue(&mut self, index: usize) {
        let run = &mut self.runs[index];
        let state = run.state();
        if self.hold_success
            && (state.ending.is_some() || verifying_end(&state))
            && state.open_gates.is_empty()
            && !LiveRun::is_held(&state)
        {
            // A run waiting at its end while its graph edits land, or while its success end is
            // verified (a wait of its checks cleared, say), never executes again: what it waits
            // for is the engine's settlement, offered again here.
            run.status = Status::Held;
            if !self.settling.contains(&run.id) {
                self.settling.push(run.id.clone());
            }
            return;
        }
        if matches!(run.status, Status::Held | Status::Parked) {
            run.status = Status::Queued;
            let id = run.id.clone();
            if !self.queue.contains(&id) {
                self.queue.push_back(id);
            }
        }
    }

    /// Quit: stops every process of every run together (within 5 s) and appends `Interrupted`
    /// with every key in flight to each run that had one. Nothing starts afterwards.
    pub fn quit(&mut self) {
        self.quitting = true;
        self.interrupt_all();
        self.queue.clear();
    }

    /// Marks that the session of `key` in run `id` reported an outcome during its try. A second
    /// report for the key adds nothing. The try's end checks the mark when its node declares an
    /// `outcome_channel`.
    pub fn mark_reported(&mut self, id: &str, key: &NodeKey) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        self.runs[index].reported.insert(key.clone());
        Ok(())
    }

    fn find(&self, id: &str) -> Option<usize> {
        self.runs.iter().position(|run| run.id == id)
    }

    fn live(&self, id: &str) -> Result<usize, RuntimeError> {
        let index = self
            .find(id)
            .ok_or_else(|| RuntimeError::UnknownRun(id.to_string()))?;
        if self.runs[index].state().is_over() {
            return Err(RuntimeError::Over(id.to_string()));
        }
        Ok(index)
    }

    fn hold(&mut self, index: usize) {
        let run = &mut self.runs[index];
        run.status = Status::Held;
        let id = run.id.clone();
        // An ended or cancelled run's grant ends with it: a retry step asks again.
        let state = run.state();
        let ended = state.cancelled || state.ended.is_some();
        if ended {
            self.consents.forget(&id);
        }
        self.queue.retain(|queued| *queued != id);
        self.held_back.remove(&id);
        // A run held for a person holds no step pools and waits for none; one that ended holds
        // nothing at all.
        self.release_run(index, ended);
    }

    /// Stops the tries in flight of the runs at `indices` with one [`Runner::stop`], so they share
    /// one grace period.
    fn stop_in_flight(&mut self, indices: &[usize]) {
        for index in indices {
            self.stop_process(*index, false);
        }
        let mut tries = Vec::new();
        for index in indices {
            let run = &mut self.runs[*index];
            for key in std::mem::take(&mut run.in_flight) {
                tries.push((run.id.clone(), key));
            }
        }
        self.stop_tries(tries);
    }

    /// Stops the verification process of run `index`, if one runs, and appends `Interrupted`
    /// for its pseudo key, so the log no longer names it running. With `keep` (a drain) its
    /// request waits to start again; otherwise it is dropped with any request not started yet,
    /// and the check that asked is told it was stopped.
    fn stop_process(&mut self, index: usize, keep: bool) {
        let key = NodeKey::verify_pre();
        let run = &mut self.runs[index];
        if run.in_flight.remove(&key) {
            run.append(Event::Interrupted {
                keys: vec![key.clone()],
            });
            if run.status == Status::Executing {
                run.status = Status::Held;
            }
            let running = run.process_running.take();
            if keep {
                run.process_pending = running;
            } else {
                run.process_stops += 1;
            }
            let id = run.id.clone();
            self.runner.stop(&[(id, key)]);
        } else if !keep && run.process_pending.take().is_some() {
            run.process_stops += 1;
        }
    }

    /// Stops `tries` (already taken out of their runs' `in_flight`): each built-in's through it,
    /// the rest with one [`Runner::stop`].
    fn stop_tries(&mut self, tries: Vec<(String, NodeKey)>) {
        for (id, key) in &tries {
            self.admission_finished(id, key);
        }
        let mut by_runner = Vec::new();
        let mut by_builtin: Vec<(Arc<dyn BuiltinNode>, Vec<(String, NodeKey)>)> = Vec::new();
        for (id, key) in tries {
            let builtin = self
                .find(&id)
                .and_then(|index| self.runs[index].builtins.remove(&key));
            match builtin {
                Some(builtin) => {
                    match by_builtin
                        .iter_mut()
                        .find(|(node, _)| Arc::ptr_eq(node, &builtin))
                    {
                        Some((_, tries)) => tries.push((id, key)),
                        None => by_builtin.push((builtin, vec![(id, key)])),
                    }
                }
                None => by_runner.push((id, key)),
            }
        }
        for (builtin, tries) in by_builtin {
            builtin.stop(&tries);
        }
        if !by_runner.is_empty() {
            self.runner.stop(&by_runner);
        }
    }

    /// Tells each built-in which of its keys of `run` a crash or a quit left interrupted.
    fn recover_builtins(&self, run: &LiveRun, state: &RunState) {
        let mut by_builtin: Vec<(Arc<dyn BuiltinNode>, Vec<NodeKey>)> = Vec::new();
        for key in state.interrupted.keys() {
            let Some(builtin) = self.builtins.for_key(&run.definition, key) else {
                continue;
            };
            match by_builtin
                .iter_mut()
                .find(|(node, _)| Arc::ptr_eq(node, &builtin))
            {
                Some((_, keys)) => keys.push(key.clone()),
                None => by_builtin.push((builtin, vec![key.clone()])),
            }
        }
        for (builtin, keys) in by_builtin {
            builtin.recover(&run.id, &keys);
        }
    }

    fn take_finishes(&mut self) -> bool {
        let mut changed = false;
        let mut finishes = self.runner.poll();
        let builtins = self.builtins.all();
        for builtin in &builtins {
            finishes.extend(builtin.poll());
        }
        // Taken after the finishes: a built-in records its events before its try's finish, so
        // every event of a finish taken here is taken too, and is appended before it.
        for builtin in &builtins {
            for (run, event) in builtin.take_events() {
                let Some(index) = self.find(&run) else {
                    log::warn!("workflows: an event of unknown run {run} was dropped: {event:?}");
                    continue;
                };
                self.runs[index].append(event);
                changed = true;
            }
        }
        for mut finish in finishes {
            let Some(index) = self.find(&finish.run) else {
                log::warn!("workflows: a try of unknown run {} finished", finish.run);
                continue;
            };
            let run = &mut self.runs[index];
            if !run.in_flight.remove(&finish.key) {
                // Stopped by a halt, a cancel or a join `any`: what it reports does not count.
                continue;
            }
            if finish.key.is_verify() {
                self.finish_process(index, finish);
                changed = true;
                continue;
            }
            run.builtins.remove(&finish.key);
            // Kept past the finish: the key may resume this session ([`RunState::resume_due`]),
            // whose agent will not report again. A fresh try clears it when it starts.
            let reported = run.reported.contains(&finish.key);
            if finish.outcome.is_ok()
                && !reported
                && run
                    .definition
                    .node(&finish.key.node)
                    .is_some_and(|node| node.outcome_channel.is_some())
            {
                finish.outcome = Err(Failure::new(
                    FailureReason::NoOutcomeReported,
                    Some(finish.key.clone()),
                    "",
                ));
            }
            if let Some(admission) = self.admission.as_mut() {
                admission.finished(&run.id, &finish.key);
            }
            self.finish_try(index, finish);
            changed = true;
        }
        changed
    }

    /// Records the end of a try of run `index` whose key is no longer in flight: a try whose
    /// result holds `graph_edits` fields is held while they land (a test-mode run refuses them,
    /// and without a sink they fail), any other is appended.
    fn finish_try(&mut self, index: usize, mut finish: Finish) {
        let run = &self.runs[index];
        let fields = match &finish.outcome {
            Ok(value) => graph_edit_fields(&run.definition, &finish.key, value),
            Err(_) => Vec::new(),
        };
        if !fields.is_empty() {
            if self.run_test_mode(index) {
                let names: Vec<&str> = fields.iter().map(|(name, _)| name.as_str()).collect();
                let detail = format!(
                    "graph edits of {} not landed: a test-mode run lands nothing",
                    names.join(", ")
                );
                self.runs[index].append(Event::TestModeRefused {
                    key: finish.key.clone(),
                    what: test_mode::GRAPH_EDITS.to_string(),
                    detail: detail.clone(),
                });
                finish.outcome = Err(Failure::new(
                    FailureReason::GraphEditRefused,
                    Some(finish.key.clone()),
                    detail,
                ));
            } else if self.graph_edits {
                // Held before routing: the finish waits until every field landed.
                self.hold_for_graph_edits(index, finish, fields);
                return;
            } else {
                finish.outcome = Err(Failure::new(
                    FailureReason::GraphEditRefused,
                    Some(finish.key.clone()),
                    GRAPH_EDITS_OFF,
                ));
            }
        }
        self.append_finish(index, finish);
    }

    /// Halts each run whose finished tries cost at or above the cap: stops its tries, appends
    /// `CapReached` (naming the key whose finish crossed it) and then `Halted`. Runs after every
    /// finish of the tick is appended, so a run halts once however many tries ended together.
    fn check_caps(&mut self) -> bool {
        let Some(cap) = self.limits.run_max_cost_usd else {
            return false;
        };
        let mut changed = false;
        for index in 0..self.runs.len() {
            let state = self.runs[index].state();
            if state.halted || state.is_over() || state.ended.is_some() {
                continue;
            }
            let Some((key, cost)) = cap_crossing(&state, Some(cap)) else {
                continue;
            };
            self.stop_in_flight(&[index]);
            let run = &mut self.runs[index];
            run.append(Event::CapReached {
                cap_usd: cap,
                cost_usd: cost,
                key,
            });
            run.append(Event::Halted);
            log::info!("{}", halt_line(&run.id, &run.events));
            self.hold(index);
            changed = true;
        }
        changed
    }

    /// Stops every process of every run together (within 5 s) and appends `Interrupted` with the
    /// keys in flight to each run that had one, which then waits for a resume. Unlike
    /// [`Runtime::quit`] later starts still work (workflows were turned off, not the app). Whether
    /// any run was interrupted.
    pub fn interrupt_all(&mut self) -> bool {
        let indices: Vec<usize> = (0..self.runs.len()).collect();
        self.interrupt_indices(indices)
    }

    /// [`Self::interrupt_all`] for the runs `ids` only: their processes stop and each with a
    /// key in flight gets `Interrupted` and is held. The others keep running.
    ///
    /// A run whose verification process this stops for good is offered for settling again (its
    /// phase runs again from its start), unless the app quits.
    pub fn interrupt_runs(&mut self, ids: &[String]) -> bool {
        let indices: Vec<usize> = ids.iter().filter_map(|id| self.find(id)).collect();
        let verifying: Vec<usize> = indices
            .iter()
            .copied()
            .filter(|index| {
                let run = &self.runs[*index];
                run.in_flight.contains(&NodeKey::verify_pre()) || run.process_pending.is_some()
            })
            .collect();
        let changed = self.interrupt_indices(indices);
        if !self.quitting {
            for index in verifying {
                if self.wants_settling(&self.runs[index].id.clone()) {
                    self.requeue(index);
                }
            }
        }
        changed
    }

    /// Whether run `id` is held at its success end for the engine's settlement: its end's
    /// landing or verification is under way, and nothing else holds it (no gate, wait, halt or
    /// end).
    pub fn wants_settling(&self, id: &str) -> bool {
        self.find(id).is_some_and(|index| {
            let state = self.runs[index].state();
            self.hold_success
                && (state.ending.is_some() || verifying_end(&state))
                && state.open_gates.is_empty()
                && !LiveRun::is_held(&state)
        })
    }

    fn interrupt_indices(&mut self, indices: Vec<usize>) -> bool {
        self.stop_in_flight(&indices);
        let mut changed = false;
        for index in indices {
            let state = self.runs[index].state();
            // A key placed elsewhere still runs there: it is not interrupted.
            let keys = local_running(&state);
            if keys.is_empty() || state.halted || state.is_over() || state.ending.is_some() {
                // Its waiting keys drop their requests; the scheduler offers them again.
                if !self.runs[index].pool_waiting.is_empty() {
                    self.release_run(index, false);
                }
                continue;
            }
            self.drop_landings(index);
            self.runs[index].append(Event::Interrupted { keys });
            self.hold(index);
            changed = true;
        }
        self.notify_drained();
        changed
    }

    /// Moves queued runs to executing, oldest first: a hand-started run while run slots are free,
    /// a lane's or a landing check's run always; a run held back waits. Appends `Queued` to each
    /// run left waiting that does not have it yet.
    fn admit_queued(&mut self) -> bool {
        let mut changed = false;
        let mut executing = self.hand_started_executing();
        let mut position = 0;
        while position < self.queue.len() {
            let id = &self.queue[position];
            let Some(index) = self.find(id) else {
                self.queue.remove(position);
                continue;
            };
            if self.held_back.contains(id) {
                position += 1;
                continue;
            }
            let counted = self.runs[index].started_by.counts_toward_run_limit();
            if counted && !self.limits.admits_run(executing) {
                position += 1;
                continue;
            }
            self.queue.remove(position);
            self.runs[index].status = Status::Executing;
            if counted {
                executing += 1;
            }
            changed = true;
        }
        for id in &self.queue {
            // A parked run queued again has already started; `Queued` marks only a run that
            // waits to begin.
            if let Some(run) = self.runs.iter_mut().find(|run| &run.id == id)
                && !run.state().queued
                && !run.has_begun()
            {
                run.append(Event::Queued);
                changed = true;
            }
        }
        changed
    }

    /// Closes every open start gate whose built-in says it no longer needs a person (a channel
    /// was allowed since it asked), so the key starts as if it had never asked. A run waiting on
    /// such a gate is parked; once the gate is closed it has work again and [`Self::wake_parked`]
    /// queues it.
    fn lift_start_gates(&mut self) -> bool {
        let mut changed = false;
        for index in 0..self.runs.len() {
            if !matches!(self.runs[index].status, Status::Executing | Status::Parked) {
                continue;
            }
            let state = self.runs[index].state();
            let run = &self.runs[index];
            // As the start gives them: the runner's mode and the run's word on going unsandboxed.
            let mode = self.runner.unsandboxed_mode(&run.id);
            let grant = self.sandbox_grant(&run.id);
            let permit = run.binding.as_ref().map_or(Permit::Refuse, |binding| {
                crate::dispatch_program::program_permit(&binding.setup.facts, mode, grant.as_ref())
            });
            let lifted: Vec<NodeKey> = state
                .person_only_gates
                .iter()
                .filter(|key| state.open_gates.contains_key(*key))
                .filter(|key| {
                    self.builtins
                        .for_key(&run.definition, key)
                        .is_some_and(|builtin| {
                            builtin.start_gate_lifted(&BuiltinStart {
                                run: &run.id,
                                definition: &run.definition,
                                state: &state,
                                key,
                                try_number: run.next_try(key),
                                binding: run.binding.as_ref(),
                                facts: run.facts(),
                                permit: permit.clone(),
                                mode,
                                unattended_approvals: self
                                    .gate_rules
                                    .as_ref()
                                    .is_some_and(|source| source.unattended(&run.id).is_some()),
                            })
                        })
                })
                .cloned()
                .collect();
            for key in lifted {
                self.runs[index].append(Event::GateClosed {
                    key,
                    by: BY_LIFTED.to_string(),
                    edit: None,
                    comment: None,
                });
                changed = true;
            }
        }
        changed
    }

    /// Queues each parked run that has work again (the scheduler gives it a command), so it waits
    /// for a run slot behind the runs already queued; drops a parked run that became held.
    fn wake_parked(&mut self) -> bool {
        let mut changed = false;
        for index in 0..self.runs.len() {
            if self.runs[index].status != Status::Parked {
                continue;
            }
            let state = self.runs[index].state();
            if self.run_held(index, &state) {
                self.hold(index);
                changed = true;
                continue;
            }
            if self.has_work(index, &state) {
                let run = &mut self.runs[index];
                run.status = Status::Queued;
                self.queue.push_back(run.id.clone());
                changed = true;
            }
        }
        changed
    }

    /// Whether parked run `index` can do something now: a command other than a start of a key
    /// still waiting for its admission, or a start that has a session slot. A key waiting for its
    /// admission is asked again here, so a grant wakes the run.
    fn has_work(&mut self, index: usize, state: &RunState) -> bool {
        // A run given back does nothing more until its cancel ends it.
        if self.given_back.contains_key(&self.runs[index].id) {
            return false;
        }
        if !self.draining {
            let forced: Vec<NodeKey> = self.runs[index]
                .pool_waiting
                .iter()
                .filter(|(_, wait)| wait.forced)
                .map(|(key, _)| key.clone())
                .collect();
            for key in forced {
                if self.gate_pending(index, &key) {
                    continue;
                }
                if !matches!(self.admit(index, &key), Admission::Wait(_)) {
                    return true;
                }
            }
        }
        let free = self.limits.free_sessions(self.sessions_in_flight());
        for command in self.commands(index, state) {
            // A spread that waits for its placement has nothing to do until the next tick.
            if let Command::Spread { fan, .. } = &command
                && self
                    .spread_waits
                    .contains(&(self.runs[index].id.clone(), fan.clone()))
            {
                continue;
            }
            let Command::Start(key) = command else {
                return true;
            };
            if holds_session(&self.runs[index].definition, &key)
                && !self.runs[index].scripts.contains_key(&key.node)
                && free == 0
            {
                continue;
            }
            // A key whose start gates have not answered yet has nothing to do until they do.
            if self.gate_pending(index, &key) {
                continue;
            }
            if !self.runs[index].pool_waiting.contains_key(&key)
                || !matches!(self.admit(index, &key), Admission::Wait(_))
            {
                return true;
            }
        }
        false
    }

    /// Drops the waits of run `index` the scheduler no longer offers (another branch failed, a
    /// join `any` took another branch, the run paused, a drain), telling the admission. A wait
    /// started by a resume or a retry step stays: the runtime asks it itself.
    fn drop_stale_waits(&mut self, index: usize, state: &RunState) {
        if self.runs[index].pool_waiting.is_empty() {
            return;
        }
        let ready: BTreeSet<NodeKey> = if self.draining || state.paused {
            BTreeSet::new()
        } else {
            let plan =
                scheduler::plan(&self.runs[index].definition, state, &self.limits_for(index));
            if plan.failure().is_some() {
                BTreeSet::new()
            } else {
                plan.ready.into_iter().collect()
            }
        };
        let stale: Vec<NodeKey> = self.runs[index]
            .pool_waiting
            .iter()
            .filter(|(key, wait)| !wait.forced && !ready.contains(*key))
            .map(|(key, _)| key.clone())
            .collect();
        for key in stale {
            self.runs[index].pool_waiting.remove(&key);
            let id = self.runs[index].id.clone();
            self.admission_finished(&id, &key);
        }
    }

    /// Asks again the keys a resume or a retry step started that wait for their admission;
    /// whether any of them started (or failed).
    fn start_forced(&mut self, index: usize) -> bool {
        if self.draining {
            return false;
        }
        let forced: Vec<NodeKey> = self.runs[index]
            .pool_waiting
            .iter()
            .filter(|(_, wait)| wait.forced)
            .map(|(key, _)| key.clone())
            .collect();
        let mut started = false;
        for key in forced {
            started |= self.start(index, key, true);
        }
        started
    }

    /// Carries out one [`scheduler::step`] for each executing run, in start order, after taking
    /// the placement's news ([`Self::take_fan_news`]). A run with nothing running and nothing to
    /// do now (its only work waits for an admission or runs elsewhere) is parked and frees its
    /// slot.
    fn step_runs(&mut self, freeze: &mut fan_placement::Freeze) -> bool {
        self.adopt_placed();
        let mut changed = self.take_fan_news();
        changed |= self.take_adopted();
        self.release_ended_placements();
        for index in 0..self.runs.len() {
            // A run executing only for a verification process of its success end gets no
            // command: what it waits for is its checks.
            if self.runs[index].status != Status::Executing
                || self.runs[index].process_running.is_some()
            {
                continue;
            }
            let state = self.runs[index].state();
            if self.run_held(index, &state) {
                self.hold(index);
                changed = true;
                continue;
            }
            self.drop_stale_waits(index, &state);
            // A run given back starts nothing and gets no command (its keys in flight still
            // finish) until its cancel ends it.
            let given_back = self.given_back.contains_key(&self.runs[index].id);
            let mut stepped = !given_back && self.start_forced(index);
            let state = if stepped {
                self.runs[index].state()
            } else {
                state
            };
            let commands = if given_back || self.run_held(index, &state) {
                Vec::new()
            } else {
                self.commands(index, &state)
            };
            // The scheduler had room for the waiting keys too; no more than the free slots start.
            let mut free = self.limits.free_sessions(self.sessions_in_flight());
            let mut held = false;
            for command in commands {
                if held {
                    // Held only on the sandbox ask, the step's other starts still go ahead, so
                    // keys that need the same answer join the one ask; anything else waits.
                    let state = self.runs[index].state();
                    if !(LiveRun::held_on_ask_only(&state) && matches!(command, Command::Start(_)))
                    {
                        break;
                    }
                }
                let session = match &command {
                    Command::Start(key) => (holds_session(&self.runs[index].definition, key)
                        && !self.runs[index].scripts.contains_key(&key.node))
                    .then(|| key.clone()),
                    _ => None,
                };
                if session.is_some() && free == 0 {
                    continue;
                }
                let (go_on, did) = self.apply(index, command, freeze);
                stepped |= did;
                if let Some(key) = session
                    && self.runs[index].in_flight.contains(&key)
                {
                    free = free.saturating_sub(1);
                }
                if !go_on {
                    // A merge failed: the rest of this step (more merges, starts) was planned
                    // before it, so it is dropped; the next round asks the scheduler again.
                    break;
                }
                held = self.run_held(index, &self.runs[index].state());
            }
            if self.run_held(index, &self.runs[index].state()) {
                self.hold(index);
                stepped = true;
            } else if !stepped && self.runs[index].idle(&self.runs[index].state()) {
                self.runs[index].status = Status::Parked;
                stepped = true;
            }
            changed |= stepped;
        }
        changed
    }

    /// Carries out one command; whether the rest of the step may still be carried out, and
    /// whether it changed anything (a start that waits for its admission changes nothing).
    fn apply(
        &mut self,
        index: usize,
        command: Command,
        freeze: &mut fan_placement::Freeze,
    ) -> (bool, bool) {
        match command {
            Command::Start(key) => return (true, self.start(index, key, false)),
            Command::OpenGate(key) => {
                // The gate surfaces (toast, card, needs-you count) come with the gates step; the
                // event alone sets the branch waiting on Kyle.
                let question = self.runs[index]
                    .definition
                    .node(&key.node)
                    .and_then(|node| node.gate.as_ref())
                    .map(|gate| gate.question.clone())
                    .unwrap_or_default();
                let opened = Event::GateOpened {
                    key: key.clone(),
                    question: question.clone(),
                    person_only: false,
                };
                match self.gate_policy(index, &key) {
                    // A close by policy: the gate opens and closes in one write, so a log that
                    // ends after the open alone replays as an open gate that asks. An unattended
                    // close also records the decision, for a person to review later.
                    Some(close) => {
                        self.runs[index].append_all(policy_close(opened, key, question, close))
                    }
                    None => self.runs[index].append(opened),
                }
            }
            Command::MergeBranch { join, branch, key } => {
                let run = &mut self.runs[index];
                match self.runner.merge_branch(&run.id, &join, &branch) {
                    Ok(sha) => run.append(Event::BranchMerged { join, branch, sha }),
                    Err(failure) => {
                        // The branches stay as they are. The conflict is a failed try of the
                        // join's key (scheduler.rs, `Command::MergeBranch`): the scheduler fails
                        // the branch, lets running keys finish and ends the run Failed once
                        // nothing runs. The conflict is terminal for the run: a retry step does
                        // not offer the join (`retry_set`), so only a fresh run recovers.
                        let failure = Failure::new(
                            FailureReason::MergeConflict,
                            Some(key.clone()),
                            failure.detail,
                        );
                        let try_number = run.next_try(&key);
                        run.append(Event::NodeStarted {
                            key: key.clone(),
                            try_number,
                            pid: 0,
                            pid_start_time: 0,
                        });
                        run.append(Event::NodeFinished {
                            key,
                            try_number,
                            result: None,
                            failure: Some(failure),
                            cost_usd: 0.0,
                            turns: None,
                            elapsed_ms: 0,
                            session_id: None,
                            confinement_refusals: Vec::new(),
                            tokens: None,
                            stop: Default::default(),
                        });
                        return (false, true);
                    }
                }
            }
            Command::CancelBranch { branch, .. } => self.cancel_branch(index, &branch),
            Command::Hold { key, failure } => {
                self.runs[index].append(Event::Held { key, failure });
            }
            Command::End {
                state: record::EndState::Succeeded,
                ..
            } if self.hold_success => {
                let id = self.runs[index].id.clone();
                if !self.settling.contains(&id) {
                    self.settling.push(id);
                }
                self.hold(index);
                return (false, true);
            }
            Command::End { state, failure } => {
                self.runs[index].append(Event::Ended {
                    state,
                    failure,
                    note: None,
                });
            }
            Command::GiveBack { end, reason, .. } => {
                let id = self.runs[index].id.clone();
                self.give_back(&id, "given-back".into(), format!("{end}: {reason}"));
                // Only a hosted job ([`Self::set_give_back_consumer`]) reads the record and
                // cancels the run; any other run ends itself, the way that cancel would end it.
                if !self.give_back_consumer {
                    self.end_given_back(index);
                }
            }
            Command::Spread { fan, keys } => {
                return (true, self.spread(index, fan, keys, freeze));
            }
            Command::ChooseWidth {
                fan,
                min,
                max,
                local,
                spread,
                work,
                over,
                sides,
            } => self.choose_width(index, fan, (min, max, local), spread, work, (over, sides)),
        }
        (true, true)
    }

    /// Chooses the width of the auto fan `fan` of run `index` once and records it
    /// (`FanWidthChosen`): the placement's answer when the fan spreads and a placement is set,
    /// else `local` (`min(max_width, workflows.fan_out_width)`). `bounds` is `(min, max, local)`.
    fn choose_width(
        &mut self,
        index: usize,
        fan: NodeKey,
        bounds: (u32, u32, u32),
        spread: bool,
        work: Option<Work>,
        over: (String, u32),
    ) {
        let (min, max, local) = bounds;
        let (over, sides) = over;
        let asked = if spread && !self.draining && self.fan_placement.is_some() {
            let run = &self.runs[index];
            let id = run.id.clone();
            // A run whose repository does not resolve keeps its fan here at the local width.
            let repository = match run.binding.as_ref() {
                Some(binding) => fan_placement::repository_of(binding).ok(),
                None => Some(String::new()),
            };
            repository.and_then(|repository| {
                self.fan_placement.as_mut().and_then(|placement| {
                    // A placement that fails leaves the fan at its local width.
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        placement.auto_width(&id, &repository, min, max)
                    }))
                    .ok()
                    .flatten()
                })
            })
        } else {
            None
        };
        let budget = match asked {
            // The sides start beside the items, so the width is chosen from what they leave free.
            Some(free) => Budget::Free(free.saturating_sub(sides)),
            None => Budget::Local(local),
        };
        let width = fan_width(min, max, budget, work);
        self.runs[index].append(Event::FanWidthChosen {
            fan,
            width,
            over: Some(over),
        });
    }

    /// Offers the spread `fan` of run `index` (branch keys `keys`) to the placement: placed, its
    /// `FanPlaced` is one write once the request exists; kept (a drain, no placement, what its
    /// node reads, its width, or a placement that refused or failed), its `FanKept` names why and
    /// the next step starts its keys here. A placement that could not place it now follows the
    /// placement's answer instead: [`Placed::Wait`] records nothing and offers the spread again at
    /// the next tick, [`Placed::GiveBack`] records the run's give-back ([`Self::given_back`]) and
    /// offers the spread no more. A run given back offers no spread. Whether anything changed.
    fn spread(
        &mut self,
        index: usize,
        fan: NodeKey,
        keys: Vec<NodeKey>,
        freeze: &mut fan_placement::Freeze,
    ) -> bool {
        let id = self.runs[index].id.clone();
        if self.given_back.contains_key(&id)
            || self.spread_waits.contains(&(id.clone(), fan.clone()))
        {
            return false;
        }
        let placed = self.place_spread(index, &fan, &keys, freeze);
        let waiting = (id.clone(), fan.clone());
        if !matches!(placed, Err(Placed::Wait(_))) {
            self.spread_waiting.remove(&waiting);
        }
        match placed {
            Ok(request) => {
                // A run a retry reopened can place again: that placement is to be released too.
                self.placement_released.remove(&id);
                self.runs[index].append_all(vec![Event::FanPlaced { fan, request, keys }]);
                true
            }
            Err(Placed::Wait(reason)) => {
                // Logged on the change into waiting; the placement says when it tries again.
                if self.spread_waiting.insert(waiting.clone()) {
                    log::info!("workflows: run {id} waits to place the spread {fan}: {reason}");
                    #[cfg(test)]
                    {
                        self.waits_logged += 1;
                    }
                }
                self.spread_waits.insert(waiting);
                false
            }
            Err(Placed::GiveBack { class, reason }) => {
                self.give_back(&id, class, reason);
                false
            }
            Err(Placed::Kept(reason) | Placed::Request(reason)) => {
                log::info!("workflows: run {id} keeps the spread {fan} here: {reason}");
                self.runs[index].append(Event::FanKept { fan, reason });
                true
            }
        }
    }

    /// Records the give-back of run `id` (the first one stands).
    fn give_back(&mut self, id: &str, class: String, reason: String) {
        log::warn!("workflows: run {id} gives its task back ({class}): {reason}");
        self.given_back
            .entry(id.to_string())
            .or_insert(GivenBack { class, reason });
    }

    /// The request the placement placed the spread `fan` under, or the placement's other answer
    /// ([`Placed::Kept`] for each reason the runtime keeps it here itself).
    fn place_spread(
        &mut self,
        index: usize,
        fan: &NodeKey,
        keys: &[NodeKey],
        freeze: &mut fan_placement::Freeze,
    ) -> Result<String, Placed> {
        if self.draining {
            return Err(Placed::Kept("workflows are draining".to_string()));
        }
        if self.fan_placement.is_none() {
            return Err(Placed::Kept(NO_PLACEMENT_SEAM.to_string()));
        }
        let mut spec = self.fan_spec(index, fan, keys).map_err(Placed::Kept)?;
        // A spread wider than the limit is kept only when it asks for `inside`; `over_limit`
        // `refuse` is the definition validator's, and the runtime keeps such a fan here as well.
        fan_placement::size_check(keys.len(), self.wiring.spread_limit().as_ref())
            .map_err(Placed::Kept)?;
        spec.frozen = fan_placement::frozen_of(&self.runs[index].definition, &spec, freeze)
            .map_err(Placed::Kept)?;
        let placement = self
            .fan_placement
            .as_mut()
            .ok_or_else(|| Placed::Kept(NO_PLACEMENT_SEAM.to_string()))?;
        // A placement that fails keeps the fan here rather than taking the run down with it.
        let placed =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| placement.place(spec)));
        match placed {
            Ok(Placed::Request(request)) => Ok(request),
            Ok(other) => Err(other),
            Err(_) => Err(Placed::Kept("the placement failed".to_string())),
        }
    }

    /// What the placement is handed for the spread `fan` of run `index`, or why it stays here
    /// ([`fan_placement::spec_for`]).
    fn fan_spec(&self, index: usize, fan: &NodeKey, keys: &[NodeKey]) -> Result<FanSpec, String> {
        let run = &self.runs[index];
        fan_placement::spec_for(
            &run.id,
            &run.definition,
            run.binding.as_ref(),
            &run.state(),
            fan,
            keys,
            self.fan_out_checks,
        )
    }

    /// Offers the placement the fans each run loaded from disk still has placed, once per run
    /// ([`FanPlacement::adopt`]); with no placement set they wait for one.
    fn adopt_placed(&mut self) {
        if self.fan_placement.is_none() || self.to_adopt.is_empty() {
            return;
        }
        for id in std::mem::take(&mut self.to_adopt) {
            let Some(index) = self.find(&id) else {
                continue;
            };
            let run = &self.runs[index];
            let fans =
                fan_placement::adoptions(&id, &run.events, run.binding.as_ref(), &run.state());
            let Some(placement) = self.fan_placement.as_mut() else {
                return;
            };
            for fan in fans {
                let adopted =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| placement.adopt(fan)));
                if adopted.is_err() {
                    log::warn!("workflows: run {id}: the placement failed to adopt a fan");
                }
            }
        }
    }

    /// Takes what the placement heard of the keys it placed, on the runtime's thread: a finish
    /// of a placed key is appended as a local try's would be, a returned key gets only its
    /// `FanReturned` (the scheduler starts it again here, as a first try), a fan still waiting
    /// is logged. News of a key no run has placed changes nothing. Whether anything changed.
    fn take_fan_news(&mut self) -> bool {
        let Some(placement) = self.fan_placement.as_mut() else {
            return false;
        };
        let mut changed = false;
        for news in placement.news() {
            changed |= self.apply_fan_news(news);
        }
        changed
    }

    fn apply_fan_news(&mut self, news: FanNews) -> bool {
        let (run, key) = match &news {
            FanNews::Finished { run, key, .. } | FanNews::Returned { run, key, .. } => (run, key),
            FanNews::Waited { run, fan, minutes } => {
                log::info!(
                    "workflows: the spread {fan} of run {run} has waited {minutes} minutes for its branches"
                );
                return false;
            }
            FanNews::WaitedLong {
                run,
                request,
                minutes,
                policy,
            } => {
                log::info!(
                    "workflows: request {request} of run {run} has waited {minutes} minutes for a hosted job and still waits (wait policy {policy})"
                );
                return false;
            }
            FanNews::GiveBack {
                run,
                request,
                class,
                reason,
            } => {
                let live = self
                    .find(run)
                    .is_some_and(|index| !self.runs[index].state().is_over());
                if !live {
                    log::warn!(
                        "workflows: the give-back of request {request} of run {run}, which is not live, was dropped"
                    );
                    return false;
                }
                let (run, class, reason) = (run.clone(), class.clone(), reason.clone());
                self.give_back(&run, class, format!("request {request}: {reason}"));
                return false;
            }
        };
        let placed = self.find(run).filter(|index| {
            let state = self.runs[*index].state();
            !state.is_over() && state.placed.contains_key(key)
        });
        let Some(index) = placed else {
            log::warn!("workflows: news of {key} of run {run}, which is not placed, was dropped");
            return false;
        };
        match news {
            FanNews::Finished {
                run,
                key,
                outcome: Ok(_),
                cost_usd,
                elapsed_ms,
                bundle: Some(bundle),
                files,
            } => {
                // Its finish waits for the adoption; news told again meanwhile adopts nothing more.
                let slot = (run, key);
                if self.adopting.contains_key(&slot) {
                    return false;
                }
                let program = self.runs[index]
                    .definition
                    .node(&slot.1.node)
                    .and_then(|node| node.program())
                    .map(str::to_string);
                let id = self.next_adoption;
                self.next_adoption += 1;
                self.adopting.insert(
                    slot,
                    PendingAdoption {
                        id,
                        program,
                        bundle,
                        cost_usd,
                        elapsed_ms,
                        files,
                        handed: false,
                    },
                );
                return false;
            }
            FanNews::Finished {
                run,
                key,
                outcome,
                cost_usd,
                elapsed_ms,
                bundle: _,
                files,
            } => self.finish_placed(index, run, key, outcome, (cost_usd, elapsed_ms), files),
            FanNews::Returned {
                run,
                key,
                reason,
                lost,
                ..
            } => {
                // An adoption of the returned try no longer counts: the key runs again, and its
                // next finish is adopted afresh.
                let slot = (run, key);
                self.adopting.remove(&slot);
                self.runs[index].append(Event::FanReturned {
                    key: slot.1,
                    reason,
                    lost,
                });
            }
            FanNews::Waited { .. } | FanNews::WaitedLong { .. } | FanNews::GiveBack { .. } => {
                return false;
            }
        }
        true
    }

    /// Appends the finish of the placed `key` of run `index`, as a local try's would be, with
    /// its `cost_usd` and `elapsed_ms`. The `files` its branch reported land just before it
    /// ([`Self::append_finish_with`]); no worktree of it is read here.
    fn finish_placed(
        &mut self,
        index: usize,
        run: String,
        key: NodeKey,
        outcome: Result<Value, Failure>,
        (cost_usd, elapsed_ms): (f64, u64),
        files: Vec<FinishedFile>,
    ) {
        let try_number = self.runs[index]
            .state()
            .running
            .get(&key)
            .map_or(1, |running| running.try_number);
        self.placed_files.insert((run.clone(), key.clone()), files);
        let finish = Finish {
            run,
            key,
            try_number,
            outcome,
            cost_usd,
            turns: None,
            elapsed_ms,
            session_id: None,
            confinement_refusals: Vec::new(),
            agent: AgentEnd::default(),
        };
        self.finish_try(index, finish);
    }

    /// Starts a try of `key`. The process is spawned before its `NodeStarted` is appended, since
    /// the event records the pid: a crash between the two leaves a process no log names, which
    /// the next load cannot find (an orphan until it exits), and the key is not marked
    /// interrupted. The window is one `fork`/`exec` and one fsynced line; closing it would take a
    /// record written before the spawn (an intent line) and is not done in v1.
    ///
    /// A key of a registered built-in is started through it, with no process of its own: it is
    /// recorded with pid 0. When the built-in asks a question first ([`BuiltinNode::start_gate`]),
    /// the key starts only once a person approved exactly that question since its last start;
    /// otherwise a `person_only` gate with the question is opened and the key waits on it (what
    /// the admission let go is given back). A failed write of that gate still holds the key, so it
    /// never starts without the approval.
    ///
    /// The admission is asked first: a key it makes wait appends nothing and is kept in
    /// `pool_waiting` (`forced` for a resume or a retry step, which the scheduler does not offer
    /// again); a refused one fails like a start failure, `pool request refused`. Whether anything
    /// was appended.
    fn start(&mut self, index: usize, key: NodeKey, forced: bool) -> bool {
        if self.env_waits && self.run_unattended(index) {
            let run = &self.runs[index];
            if let Some(stop) =
                reports::fix_round_stop(&run.definition, &run.state(), &key, &self.rules)
            {
                log::info!("workflows: run {} stops before {key}: fix rounds", run.id);
                let run = &mut self.runs[index];
                run.pool_waiting.remove(&key);
                run.append(stop);
                self.hold(index);
                return true;
            }
        }
        if self.env_waits && self.gated {
            let id = self.runs[index].id.clone();
            match self.start_gates.ask(&id, &key) {
                None => {
                    // Asked; nothing is appended until every gate answers. A resume's or a
                    // retry step's key is kept, since the scheduler does not offer it again.
                    if forced || self.runs[index].forced(&key) {
                        self.runs[index].pool_waiting.insert(
                            key,
                            PoolWait {
                                wait: NodeWait {
                                    text: GATE_PENDING_TEXT.to_string(),
                                },
                                forced: true,
                            },
                        );
                    }
                    return false;
                }
                Some(NodeGo::Go) => {}
                Some(NodeGo::Wait(failure)) => {
                    // No session: the key waits on the environment from here, once its wait is
                    // appended ([`Runtime::record_env_waits`]); until then the run is held.
                    let run = &mut self.runs[index];
                    run.pool_waiting.remove(&key);
                    run.gate_waits.insert(key, failure);
                    self.hold(index);
                    return true;
                }
            }
        }
        match self.admit(index, &key) {
            Admission::Go => {
                self.runs[index].pool_waiting.remove(&key);
                if self.finish_without_process(index, &key) {
                    return true;
                }
            }
            Admission::Wait(wait) => {
                let run = &mut self.runs[index];
                let forced = forced || run.forced(&key);
                run.pool_waiting.insert(key, PoolWait { wait, forced });
                return false;
            }
            Admission::Refused(text) => {
                let run = &mut self.runs[index];
                run.pool_waiting.remove(&key);
                let try_number = run.next_try(&key);
                let failure = Failure::new(FailureReason::PoolRefused, Some(key.clone()), text);
                run.append(Event::NodeStarted {
                    key: key.clone(),
                    try_number,
                    pid: 0,
                    pid_start_time: 0,
                });
                run.append(Event::NodeFinished {
                    key: key.clone(),
                    try_number,
                    result: None,
                    failure: Some(failure),
                    cost_usd: 0.0,
                    turns: None,
                    elapsed_ms: 0,
                    session_id: None,
                    confinement_refusals: Vec::new(),
                    tokens: None,
                    stop: Default::default(),
                });
                let id = run.id.clone();
                self.admission_finished(&id, &key);
                return true;
            }
        }
        let grant = self.sandbox_grant(&self.runs[index].id);
        let builtin = self.builtins.for_key(&self.runs[index].definition, &key);
        // A node that reads landed files never runs with one of them gone or changed.
        let files_gap = self.files_gap(index, &key, builtin.is_some());
        // Every node start reads the grants afresh, so the nodes of one run may differ; its
        // binding is handed on with them.
        let token_grants = self.token_grants_for(&self.runs[index].id);
        let job_deadline = self.job_deadline;
        let wiring = &*self.wiring;
        let run = &mut self.runs[index];
        // The hosted job's deadline is handed on the same way.
        let node_binding = match (token_grants, job_deadline) {
            (TokenGrants::Off, None) => None,
            (grants, job_deadline) => run.binding.clone().map(|mut binding| {
                binding.setup.token_grants = grants;
                binding.setup.job_deadline = job_deadline;
                binding
            }),
        };
        // A built-in asking for a token the run does not hold fails before it starts; the agent
        // and program kinds check it themselves, as they need the node's edits.
        let files_gap = files_gap.or_else(|| {
            let binding = node_binding
                .as_ref()
                .or(run.binding.as_ref())
                .filter(|_| builtin.is_some())?;
            crate::token_policy::node_edits_for(binding, &run.definition, &key.node, wiring)
                .err()
                .map(|refusal| refusal.failure(&key))
        });
        let try_number = run.next_try(&key);
        // A key whose usage wait cleared resumes the session it stopped in, when its runner can;
        // else it reruns from its start in a new one.
        let mut resumed: Option<(String, ResumeWhy, u32)> = None;
        let mut routed: Option<RoutedTry> = None;
        let started = match (&builtin, files_gap) {
            (_, Some(failure)) => Err(failure),
            (Some(builtin), None) => {
                let state = run.state();
                // The runner knows the setting and the run's project, which can only tighten it.
                let mode = self.runner.unsandboxed_mode(&run.id);
                let permit = run.binding.as_ref().map_or(Permit::Refuse, |binding| {
                    crate::dispatch_program::program_permit(
                        &binding.setup.facts,
                        mode,
                        grant.as_ref(),
                    )
                });
                let switch_on = self
                    .gate_rules
                    .as_ref()
                    .is_some_and(|source| source.unattended(&run.id).is_some());
                let mut start = BuiltinStart {
                    run: &run.id,
                    definition: &run.definition,
                    state: &state,
                    key: &key,
                    try_number,
                    binding: node_binding.as_ref().or(run.binding.as_ref()),
                    facts: run.facts(),
                    permit,
                    mode,
                    unattended_approvals: false,
                };
                // With the switch on a built-in may refuse where it would have asked, and then it
                // has no question to match. A person's approval of the question it asks with the
                // switch off still sends: only a key nobody approved is subject to the switch.
                if switch_on {
                    let approved = builtin.start_gate(&start).is_some_and(|question| {
                        record::start_gate_approved(&run.events, &key, &question, BY_PERSON)
                    });
                    start.unattended_approvals = !approved;
                }
                if let Some(question) = builtin.start_gate(&start)
                    && !record::start_gate_approved(&run.events, &key, &question, BY_PERSON)
                {
                    // Not a try: what the admission let go is given back; the key is admitted
                    // again once the gate is approved.
                    if let Some(admission) = self.admission.as_mut() {
                        admission.finished(&run.id, &key);
                    }
                    if state.open_gates.contains_key(&key) {
                        return false;
                    }
                    run.append(Event::GateOpened {
                        key,
                        question,
                        person_only: true,
                    });
                    return true;
                }
                checks_branch_tree(&run.definition, run.binding.as_ref(), &key)
                    .and_then(|()| builtin.start(start))
                    .map(|()| ProcessRecord {
                        pid: 0,
                        start_time: 0,
                    })
            }
            (None, None) => {
                let state = run.state();
                let budget_left_usd = self
                    .limits
                    .run_max_cost_usd
                    .map(|cap| (cap - state.cost_usd).max(0.0));
                resumed = state
                    .resume_due(&key)
                    .filter(|_| self.runner.can_resume(&run.definition, &key))
                    .map(|(session, why)| {
                        let n = state.resumes.get(&key).copied().unwrap_or(0) + 1;
                        (session, why, n)
                    });
                routed = self.runner.route(&run.id, &run.definition, &key, &state);
                // A branch of a spread program fan-out reads what was frozen for it.
                let program = run.definition.node(&key.node).is_some_and(|node| {
                    node.kind.value == bongos_workflow_model::definition::NodeKind::Program
                });
                let fan = (self.fan_out_checks && program)
                    .then(|| fan_placement::spread_fan_of(&state, &key))
                    .flatten();
                let frozen = fan.map(|fan| {
                    fan_placement::frozen_branch(
                        &run.id,
                        &run.definition.name,
                        run.binding.as_ref(),
                        &state,
                        &fan,
                        &key,
                    )
                });
                self.runner.start_node(NodeStart {
                    run: &run.id,
                    definition: &run.definition,
                    key: &key,
                    try_number,
                    state: &state,
                    budget_left_usd,
                    binding: node_binding.as_ref().or(run.binding.as_ref()),
                    grant,
                    resume: resumed.as_ref().map(|(session, _, _)| session.clone()),
                    reply: state.replies.get(&key).cloned(),
                    routed: routed.clone(),
                    frozen: frozen.as_ref(),
                })
            }
        };
        // Fail closed: a run nobody can answer for (unattended, a heal run, or one never bound)
        // never asks, whoever returned the ask.
        let askable = run.binding.as_ref().is_some_and(|binding| {
            crate::dispatch_program::program_permit(&binding.setup.facts, Mode::Ask, None)
                == Permit::Ask
        });
        let started = started.map_err(|failure| {
            if failure.reason == FailureReason::SandboxRequired && !askable {
                let reason = consent::probe_reason(&failure.detail).to_string();
                Failure::new(
                    FailureReason::SandboxRefused,
                    failure.node,
                    format!("{} ({reason})", unsandboxed::REFUSED_TEXT),
                )
            } else {
                failure
            }
        });
        match started {
            Err(failure) if failure.reason == FailureReason::SandboxRequired => {
                // Not a try: the key is held on the run's one ask (a later key joins the pending
                // one) until a person answers. The question names the node with
                // `unsandboxed::ask_text` over the probe's reason recorded here.
                let reason = consent::probe_reason(&failure.detail).to_string();
                log::info!(
                    "workflows: run {} asks to run {key} without the OS sandbox: {reason}",
                    run.id
                );
                // What the admission let go is given back; the key is asked again once answered.
                if let Some(admission) = self.admission.as_mut() {
                    admission.finished(&run.id, &key);
                }
                run.append(Event::ConsentAsked { key, reason });
            }
            Ok(process) => {
                if let Some(builtin) = builtin {
                    run.builtins.insert(key.clone(), builtin);
                }
                if resumed.is_none() {
                    // A new session: an earlier try's report does not count for it.
                    run.reported.remove(&key);
                }
                if let Some((session_id, why, n)) = resumed {
                    run.append(Event::SessionResumed {
                        key: key.clone(),
                        session_id,
                        n,
                        why,
                    });
                }
                if let Some(routed) = routed {
                    run.append(Event::NodeRouted {
                        key: key.clone(),
                        route: routed.route,
                        commit: routed.commit,
                        effort_dropped: routed.effort_dropped,
                    });
                }
                run.append(Event::NodeStarted {
                    key: key.clone(),
                    try_number,
                    pid: process.pid,
                    pid_start_time: process.start_time,
                });
                if let Some(admission) = self.admission.as_mut() {
                    admission.started(&run.id, &key, process);
                }
                run.in_flight.insert(key);
            }
            Err(failure) => {
                // The start failed after the admission let it go: what it holds goes now.
                if let Some(admission) = self.admission.as_mut() {
                    admission.finished(&run.id, &key);
                }
                if let Some(routed) = routed {
                    run.append(Event::NodeRouted {
                        key: key.clone(),
                        route: routed.route,
                        commit: routed.commit,
                        effort_dropped: routed.effort_dropped,
                    });
                }
                run.append(Event::NodeStarted {
                    key: key.clone(),
                    try_number,
                    pid: 0,
                    pid_start_time: 0,
                });
                run.append(Event::NodeFinished {
                    key,
                    try_number,
                    result: None,
                    failure: Some(failure),
                    cost_usd: 0.0,
                    turns: None,
                    elapsed_ms: 0,
                    session_id: None,
                    confinement_refusals: Vec::new(),
                    tokens: None,
                    stop: Default::default(),
                });
            }
        }
        true
    }

    /// A join `any` took another branch: stops the branch's tries and records each as
    /// interrupted and not resumed (the convention of the scheduler's fake).
    fn cancel_branch(&mut self, index: usize, branch: &Branch) {
        let run = &mut self.runs[index];
        let stopped: Vec<(NodeKey, u32)> = run
            .state()
            .running
            .iter()
            .filter(|(key, _)| key.branch.starts_with(branch))
            .map(|(key, running)| (key.clone(), running.try_number))
            .collect();
        let tries: Vec<(String, NodeKey)> = stopped
            .iter()
            .filter(|(key, _)| run.in_flight.remove(key))
            .map(|(key, _)| (run.id.clone(), key.clone()))
            .collect();
        self.stop_tries(tries);
        // Its keys still waiting for their admission drop their requests.
        let waiting: Vec<NodeKey> = self.runs[index]
            .pool_waiting
            .keys()
            .filter(|key| key.branch.starts_with(branch))
            .cloned()
            .collect();
        for key in waiting {
            self.runs[index].pool_waiting.remove(&key);
            let id = self.runs[index].id.clone();
            self.admission_finished(&id, &key);
        }
        for (key, try_number) in stopped {
            let failure = Failure::new(
                FailureReason::InterruptedNotResumed,
                Some(key.clone()),
                "cancelled by a join any",
            );
            self.runs[index].append(Event::NodeFinished {
                key,
                try_number,
                result: None,
                failure: Some(failure),
                cost_usd: 0.0,
                turns: None,
                elapsed_ms: 0,
                session_id: None,
                confinement_refusals: Vec::new(),
                tokens: None,
                stop: Default::default(),
            });
        }
    }
}

/// Graph edits (feature 52, D4): a try that returns `graph_edits` fields is held at its end while
/// the engine lands each field through the sink, then finished or failed by the receipt.
impl<R: Runner> Runtime<R> {
    /// Whether a graph edit sink is set: without one a try returning a `graph_edits` field fails
    /// [`GRAPH_EDITS_OFF`]. The engine sets it before every tick.
    pub fn set_graph_edits(&mut self, on: bool) {
        self.graph_edits = on;
    }

    /// The graph edit fields of held tries since the last call, in order: one per held key at a
    /// time, the next once the one before it landed.
    pub fn take_graph_edit_submissions(&mut self) -> Vec<GraphEditSubmission> {
        std::mem::take(&mut self.graph_submissions)
    }

    /// The keys of run `id` whose graph edits are landing.
    pub fn landing_graph_edits(&self, id: &str) -> Vec<NodeKey> {
        self.find(id)
            .map(|index| self.runs[index].landing.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Records that the change of a field of held key `key` is made, before its landing is asked
    /// for (`GraphEditsSubmitted`). `Ok(true)` when recorded now, `Ok(false)` when the record had
    /// it already; `Err` with the cause for a key no longer held (or a change whose landing ended)
    /// and for a write that failed, so the sink does not land a change the record does not name.
    pub fn graph_edits_submitted(
        &mut self,
        id: &str,
        key: &NodeKey,
        project: &str,
        change_id: &str,
    ) -> Result<bool, String> {
        let not_held = || format!("{key} no longer lands graph edits");
        let index = self.find(id).ok_or_else(not_held)?;
        let held = self.runs[index]
            .landing
            .get(key)
            .is_some_and(|landing| !landing.ended.contains(change_id));
        if !held {
            return Err(not_held());
        }
        let change = (project.to_string(), change_id.to_string());
        if self.submitted_since_finish(index, key, &change) {
            return Ok(false);
        }
        self.runs[index]
            .try_append(Event::GraphEditsSubmitted {
                key: key.clone(),
                project: change.0,
                change_id: change.1,
            })
            .map_err(|error| format!("recording the submission of change {change_id}: {error}"))?;
        Ok(true)
    }

    /// Whether the record of run `index` names `change` as submitted for `key` since its last
    /// finish.
    fn submitted_since_finish(
        &self,
        index: usize,
        key: &NodeKey,
        change: &(String, String),
    ) -> bool {
        self.runs[index]
            .state()
            .graph_edits_since_finish
            .get(key)
            .is_some_and(|submitted| submitted.contains(change))
    }

    /// Ends the landing of the current field of held key `key` with `receipt`. Landed: appends
    /// `GraphEditsLanded`, then submits the next field, or appends the try's finish once none is
    /// left. Refused: the try fails `GraphEditRefused` with the cause, and the fields after it are
    /// not submitted. Either way the run is queued to go on. Whether the key was held.
    pub fn graph_edits_ended(
        &mut self,
        id: &str,
        key: &NodeKey,
        receipt: GraphEditReceipt,
    ) -> bool {
        let Some(index) = self.find(id) else {
            return false;
        };
        let Some(mut landing) = self.runs[index].landing.remove(key) else {
            return false;
        };
        match receipt {
            GraphEditReceipt::Landed {
                project,
                change_id,
                commit,
                created,
            } => {
                self.graph_edits_submitted_for(index, key, &project, &change_id);
                landing.ended.insert(change_id.clone());
                self.runs[index].append(Event::GraphEditsLanded {
                    key: key.clone(),
                    project,
                    change_id,
                    commit,
                    created,
                });
                if let Some((field, batch)) = landing.rest.pop_front() {
                    let submission = self.submission(index, key, field, batch, &landing);
                    landing.current = Some(submission.batch.clone());
                    self.graph_submissions.push(submission);
                    self.runs[index].landing.insert(key.clone(), landing);
                    return true;
                }
                self.append_finish(index, landing.finish);
            }
            GraphEditReceipt::Staged {
                project: _,
                created,
            } => {
                self.runs[index].append(Event::GraphEditsStaged {
                    key: key.clone(),
                    try_number: landing.finish.try_number,
                    created: created.clone(),
                });
                if let Some((field, batch)) = landing.rest.pop_front() {
                    // The field just staged comes before the next one.
                    if let Some(done) = landing.current.take() {
                        landing.staged.push(done);
                    }
                    landing.staged_created.extend(created);
                    let submission = self.submission(index, key, field, batch, &landing);
                    landing.current = Some(submission.batch.clone());
                    self.graph_submissions.push(submission);
                    self.runs[index].landing.insert(key.clone(), landing);
                    return true;
                }
                self.append_finish(index, landing.finish);
            }
            GraphEditReceipt::Refused { change, cause } => {
                if let Some(change) = change {
                    self.graph_edits_submitted_for(index, key, &change.project, &change.change_id);
                }
                let failure = Failure::new(
                    FailureReason::GraphEditRefused,
                    Some(key.clone()),
                    refused_detail(&cause),
                );
                let finish = Finish {
                    outcome: Err(failure),
                    ..landing.finish
                };
                self.append_finish(index, finish);
            }
        }
        if !self.runs[index].state().is_over() {
            self.requeue(index);
        }
        true
    }

    /// `GraphEditsSubmitted` for a change the receipt names, when it was not recorded yet.
    fn graph_edits_submitted_for(
        &mut self,
        index: usize,
        key: &NodeKey,
        project: &str,
        change_id: &str,
    ) {
        let change = (project.to_string(), change_id.to_string());
        if !self.submitted_since_finish(index, key, &change) {
            self.runs[index].append(Event::GraphEditsSubmitted {
                key: key.clone(),
                project: change.0,
                change_id: change.1,
            });
        }
    }

    /// Holds the try `finish` of run `index` while `fields` land, and submits the first.
    fn hold_for_graph_edits(&mut self, index: usize, finish: Finish, fields: Vec<(String, Value)>) {
        let mut rest: VecDeque<(String, Value)> = fields.into();
        let Some((field, batch)) = rest.pop_front() else {
            return;
        };
        let key = finish.key.clone();
        let mut landing = Landing {
            finish,
            rest,
            ended: BTreeSet::new(),
            staged: Vec::new(),
            staged_created: BTreeMap::new(),
            current: None,
        };
        let submission = self.submission(index, &key, field, batch, &landing);
        landing.current = Some(submission.batch.clone());
        self.graph_submissions.push(submission);
        self.runs[index].landing.insert(key, landing);
    }

    /// The submission of `field` of held key `key`: the refs of the run's other nodes, and the
    /// batches staged before it for the run's end (the other keys' latest tries, then the earlier
    /// fields of this try) with the ids those fields' creates got. Whether a run stages is the
    /// engine's word (`lands_at_end` of its definition and record), told by the receipts: a run
    /// that lands per step stages nothing, so it gets no earlier batch.
    fn submission(
        &self,
        index: usize,
        key: &NodeKey,
        field: String,
        batch: Value,
        landing: &Landing,
    ) -> GraphEditSubmission {
        let run = &self.runs[index];
        let state = run.state();
        let mut refs = refs_of_others(&state, &key.node);
        let (mut earlier, mut earlier_nodes): (Vec<Value>, Vec<String>) =
            run_end_batches(&run.definition, &state)
                .into_iter()
                .filter(|staged| staged.key != *key)
                .map(|staged| (staged.batch, staged.key.node))
                .unzip();
        earlier.extend(landing.staged.iter().cloned());
        earlier_nodes.extend(landing.staged.iter().map(|_| key.node.clone()));
        refs.extend(landing.staged_created.clone());
        GraphEditSubmission {
            run: run.id.clone(),
            key: key.clone(),
            field,
            batch,
            refs,
            earlier,
            earlier_nodes,
        }
    }

    /// Appends `NodeFinished` for `finish` of run `index`; then, for a try that stopped at its
    /// runner's usage limit, `UsageLimited` with the session it stopped in, and for a try whose
    /// resumed session was lost, `SessionLost`.
    fn append_finish(&mut self, index: usize, finish: Finish) {
        self.append_finish_with(index, finish, StopOptions::default());
    }

    /// [`Self::append_finish`] for a try stopped from outside: `stop` is recorded on its
    /// `NodeFinished`.
    fn append_finish_with(&mut self, index: usize, mut finish: Finish, stop: StopOptions) {
        let id = self.runs[index].id.clone();
        // Only an agent step runs under the tool-call policy (a program's try directory has a
        // `policy.json` of its own, the sandbox's). A try placed elsewhere ran under that
        // place's policy: nothing of it is here to read.
        // The placement side owns policy enforcement for a placed branch (see `FanNews`).
        let placed = self.runs[index].state().placed.contains_key(&finish.key);
        let is_agent = self.runs[index]
            .definition
            .node(&finish.key.node)
            .is_some_and(|node| {
                node.kind.value == bongos_workflow_model::definition::NodeKind::Agent
            });
        let proof = if is_agent && !placed {
            self.runner.policy_proof(
                &id,
                &finish.key,
                finish.try_number,
                finish.agent.policy.as_ref(),
            )
        } else {
            None
        };
        if let Some(detail) = proof.as_ref().and_then(Proof::unenforced_detail) {
            // In enforce mode a call ran without the hook: the try fails whatever it produced,
            // a usage limit among them (the resumed session's proof reads only its own stream,
            // so the call would be lost behind the limit's wait). A policy stop does not hide it
            // either: its count comes from the agent-writable log, so a forged stop line must not
            // hide a call that ran without the hook (the stop list's `secret` item still blocks
            // the try, failed or not).
            if proof
                .as_ref()
                .is_some_and(|proof| proof.mode == PolicyMode::Enforce)
            {
                finish.outcome = Err(Failure::new(
                    FailureReason::PolicyUnenforced,
                    Some(finish.key.clone()),
                    detail,
                ));
            } else {
                log::warn!(
                    "workflows: run {id} step {} (audit mode): {detail}",
                    finish.key
                );
            }
        }
        let (result, failure) = match finish.outcome {
            // A prerequisite reported beside a stop or a question is a definition failure.
            Ok(value)
                if self.env_waits
                    && bongos_workflow_model::prereq::more_than_one_report(&value) =>
            {
                (
                    None,
                    Some(Failure::new(
                        FailureReason::NodeOutputInvalid,
                        Some(finish.key.clone()),
                        bongos_workflow_model::prereq::MORE_THAN_ONE_REPORT,
                    )),
                )
            }
            Ok(value) => (Some(value), None),
            Err(failure) => (None, Some(failure)),
        };
        // The files a try that ran here declares land before its finish; a placed key's come
        // from where it ran, as its branch reported them, and its worktree is never read.
        let mut landed = None;
        let hosted = if placed {
            self.placed_files.remove(&(id.clone(), finish.key.clone()))
        } else {
            None
        };
        let landing = if failure.is_some() {
            None
        } else if placed {
            self.land_placed_files(
                index,
                &finish.key,
                finish.try_number,
                &hosted.unwrap_or_default(),
            )
        } else {
            self.land_files(index, &finish.key, finish.try_number)
        };
        let (result, failure) = match landing {
            Some(Ok(event)) => {
                landed = Some(event);
                (result, failure)
            }
            Some(Err(detail)) => (
                None,
                Some(Failure::new(
                    FailureReason::OutputFileInvalid,
                    Some(finish.key.clone()),
                    detail,
                )),
            ),
            None => (result, failure),
        };
        let limited = failure
            .as_ref()
            .is_some_and(|failure| failure.reason == FailureReason::UsageLimit);
        let network_denial = if is_agent {
            None
        } else {
            failure.as_ref().and_then(test_mode::network_denial)
        };
        let key = finish.key;
        let session_id = finish.session_id;
        let AgentEnd {
            tokens,
            limit,
            session_lost,
            policy: _,
        } = finish.agent;
        let run = &mut self.runs[index];
        let finished = Event::NodeFinished {
            key: key.clone(),
            try_number: finish.try_number,
            result,
            failure,
            cost_usd: finish.cost_usd,
            turns: finish.turns,
            elapsed_ms: finish.elapsed_ms,
            session_id: session_id.clone(),
            confinement_refusals: finish.confinement_refusals,
            tokens,
            stop,
        };
        // A landing and its finish are written together, so no log holds one without the other.
        match landed {
            Some(event) => run.append_all(vec![event, finished]),
            None => run.append(finished),
        }
        if limited {
            let limit = limit.unwrap_or_default();
            run.append(Event::UsageLimited {
                key: key.clone(),
                runner: limit.runner,
                resets_at: limit.resets_at,
                session_id,
            });
        }
        if let Some(why) = session_lost {
            run.append(Event::SessionLost {
                key: key.clone(),
                why,
            });
        }
        let refusals = if self.run_test_mode(index) {
            test_mode::finish_refusals(
                &key,
                network_denial.as_ref(),
                proof.as_ref().map(|proof| &proof.tally),
                &self.test_mode_rules,
            )
        } else {
            Vec::new()
        };
        let run = &mut self.runs[index];
        if let Some(proof) = proof {
            run.append(Event::PolicyTally {
                key: key.clone(),
                refused: proof.tally.refused,
                counted: proof.tally.counted,
                stopped: proof.tally.stopped,
                asked: proof.tally.asked,
            });
        }
        for event in refusals {
            run.append(event);
        }
        if self.env_waits {
            self.append_reports(index, &key);
        }
    }

    /// Lands the files try `try_number` of `key` of run `index` declares
    /// ([`crate::branch_files::land_key`]); `None` for a run with no binding or a key with nothing
    /// to land.
    fn land_files(
        &self,
        index: usize,
        key: &NodeKey,
        try_number: u32,
    ) -> Option<Result<Event, String>> {
        let run = &self.runs[index];
        let binding = run.binding.as_ref()?;
        // Checked here too so a finish of a node with no files does not replay the log.
        if run
            .definition
            .node(&key.node)
            .is_none_or(|node| node.files.is_empty())
        {
            return None;
        }
        crate::branch_files::land_key(&run.definition, &run.state(), binding, key, try_number)
    }

    /// Why `key` of run `index` cannot start: it reads landed files (a program node given
    /// `BONGOS_FILES`, or a node whose prompt or `with` names `files.*`) and a present file of
    /// the latest round is gone or changed in the attempt's files folder. Built from the log at
    /// each start; `None` when the node reads none or every file is in place.
    fn files_gap(&self, index: usize, key: &NodeKey, builtin: bool) -> Option<Failure> {
        let run = &self.runs[index];
        let binding = run.binding.as_ref()?;
        if !bongos_workflow_model::branch_files::declares_files(&run.definition) {
            return None;
        }
        let state = run.state();
        if state.files_landed.is_empty() {
            return None;
        }
        let node = run.definition.node(&key.node)?;
        let given_folder = !builtin
            && crate::dispatch_program::program_files_dir(&run.definition, binding).is_some();
        // A prompt that cannot be read names nothing here; its start fails on it anyway.
        let prompt = node
            .prompt
            .as_ref()
            .filter(|_| node.kind.value == bongos_workflow_model::definition::NodeKind::Agent)
            .and_then(|file| {
                let dir = crate::lifecycle::definition_copy_dir(
                    &binding.attempt_dir,
                    state.definition_rev.unwrap_or(0),
                );
                std::fs::read_to_string(dir.join(&file.value)).ok()
            });
        let nodes = crate::branch_files::readers_nodes(
            &run.definition,
            &key.node,
            prompt.as_deref(),
            given_folder,
        )?;
        let files_dir = crate::branch_files::files_dir(&binding.attempt_dir);
        crate::branch_files::check_landed(&state, &files_dir, &nodes)
            .err()
            .map(|detail| Failure::new(FailureReason::OutputFileInvalid, Some(key.clone()), detail))
    }

    /// [`Self::land_files`] for the placed `key`: the `files` its hosted branch reported land
    /// ([`crate::branch_files::land_hosted`]), checked again as the local collection would.
    fn land_placed_files(
        &self,
        index: usize,
        key: &NodeKey,
        try_number: u32,
        files: &[FinishedFile],
    ) -> Option<Result<Event, String>> {
        let run = &self.runs[index];
        let binding = run.binding.as_ref()?;
        if run
            .definition
            .node(&key.node)
            .is_none_or(|node| node.files.is_empty())
        {
            return None;
        }
        crate::branch_files::land_hosted(
            &run.definition,
            &run.state(),
            binding,
            key,
            try_number,
            files,
        )
    }

    /// Appends what the engine-owned fields of `key`'s last finish and the stop list call for
    /// ([`reports::finish_events`]): a held question, decisions, or a stop.
    fn append_reports(&mut self, index: usize, key: &NodeKey) {
        let unattended = self.run_unattended(index);
        let state = self.runs[index].state();
        let Some(finished) = state.last_finish(key).cloned() else {
            return;
        };
        let is_agent = self.runs[index]
            .definition
            .node(&key.node)
            .is_some_and(|node| {
                node.kind.value == bongos_workflow_model::definition::NodeKind::Agent
            });
        let deletions = if unattended && is_agent && finished.succeeded() {
            let id = self.runs[index].id.clone();
            self.runner.deletions(&id, key)
        } else {
            None
        };
        let policy_stop = if is_agent {
            let id = self.runs[index].id.clone();
            self.runner.policy_stop(&id, key, finished.try_number)
        } else {
            None
        };
        let run = &self.runs[index];
        let events = reports::finish_events(
            &reports::FinishFacts {
                definition: &run.definition,
                state: &state,
                unattended,
                rules: &self.rules,
                deletions,
                policy_stop,
            },
            &finished,
            &mut || bongos_work_model::new_id(),
        );
        let id = run.id.clone();
        // The line names the try's refused calls: a denial that failed it, and the calls it
        // was refused and recovered from, so a try blocked for another reason shows them too.
        let recovered = recovered_refusals(&run.events, Some((key, finished.try_number)));
        for event in events {
            if let Event::Blocked { stop, .. } = &event {
                let label = stop.label();
                let refused = refused_suffix(&label, finished.failure.as_ref(), &recovered);
                log::info!("workflows: run {id} stops at {key}: {label}{refused}");
            }
            self.runs[index].append(event);
        }
    }

    /// Forgets the held keys of run `index` (a cancel, an interruption): a receipt that comes
    /// later is ignored, and their submissions not yet taken are dropped.
    fn drop_landings(&mut self, index: usize) {
        let run = &mut self.runs[index];
        if run.landing.is_empty() {
            return;
        }
        log::warn!(
            "workflows: run {} stopped while the graph edits of {} landed",
            run.id,
            run.landing
                .keys()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        );
        run.landing.clear();
        let id = run.id.clone();
        self.graph_submissions
            .retain(|submission| submission.run != id);
    }

    /// Run `id`, held at its succeeded end ([`Runtime::take_settling`]), lands its staged graph
    /// edits before it ends: appends `Ending { change_id: None }` unless it is ending already, and
    /// keeps it held (no run slot, no command) until [`Runtime::settle`]. Refused when the run is
    /// over or the event cannot be written.
    pub fn begin_ending(&mut self, id: &str) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        if self.runs[index].state().ending.is_none() {
            self.runs[index]
                .try_append(Event::Ending { change_id: None })
                .map_err(|error| {
                    RuntimeError::Io(format!("could not record the end of run {id}: {error}"))
                })?;
        }
        self.hold(index);
        Ok(())
    }

    /// Records the change the staged graph edits of ending run `id` were made into (`Ending {
    /// change_id: Some(..) }`), before its landing is asked for. Refused when the run is not
    /// ending or the event cannot be written.
    pub fn record_ending(&mut self, id: &str, change_id: &str) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        if self.runs[index].state().ending.is_none() {
            return Err(RuntimeError::Io(format!("run {id} is not at its end")));
        }
        self.runs[index]
            .try_append(Event::Ending {
                change_id: Some(change_id.to_string()),
            })
            .map_err(|error| {
                RuntimeError::Io(format!(
                    "could not record change {change_id} of run {id}: {error}"
                ))
            })
    }
}

/// Environment waits (feature 53, D3): while on, a node whose try fails with an environment
/// failure is not retried, not counted against `retries` and does not fail its branch. The run is
/// held from that finish (no command, no run slot, no session slot); its other branches finish
/// their running keys and start nothing new. [`Runtime::record_env_waits`] appends the wait,
/// and [`Runtime::clear_wait`] ends it, after which the waiting key reruns from its start.
impl<R: Runner> Runtime<R> {
    /// Turns environment waits on or off (`unattended_runs.enabled`). Off, an environment
    /// failure is handled as any failure: retried, then the run fails.
    pub fn set_env_waits(&mut self, on: bool) {
        self.env_waits = on;
    }

    pub fn env_waits_on(&self) -> bool {
        self.env_waits
    }

    /// Sets the `unattended.*` values the engine acts on (policy, the bounds, the stop list).
    pub fn set_unattended_rules(&mut self, rules: UnattendedRules) {
        self.rules = rules;
    }

    pub fn unattended_rules(&self) -> &UnattendedRules {
        &self.rules
    }

    /// Records whether run `id` is unattended, over what its binding says. Its built-ins are told
    /// ([`BuiltinStart::facts`]).
    pub fn set_unattended(&mut self, id: &str, unattended: bool) {
        if let Some(index) = self.find(id) {
            self.runs[index].unattended = Some(unattended);
        }
    }

    /// Whether run `index` is unattended: what [`Runtime::set_unattended`] said, else its
    /// binding's facts; an unbound run is attended.
    fn run_unattended(&self, index: usize) -> bool {
        let run = &self.runs[index];
        run.unattended.unwrap_or_else(|| {
            run.binding
                .as_ref()
                .is_some_and(|binding| binding.setup.facts.unattended)
        })
    }

    /// Answers the question held at `key` of run `id` with `answer`, as `by`: appends
    /// `QuestionAnswered`, after which the key resumes its session told "Answer: <answer>" (or
    /// reruns with the question and answer under "Answered:" when it cannot), and queues the run.
    /// Refused when no question is held there.
    pub fn answer(
        &mut self,
        id: &str,
        key: &NodeKey,
        answer: &str,
        by: &str,
    ) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        let state = self.runs[index].state();
        if !state.questions.contains_key(key) {
            return Err(RuntimeError::NoQuestion(id.to_string(), key.clone()));
        }
        // A yes to the question an `ask_once` refusal asked allows its rule for the rest of the
        // run; the consent is written first, so the next try carries it.
        if bongos_unattended_model::enforcement::consents(answer) {
            let asked = state.policy_asked.get(key).cloned().unwrap_or_default();
            for rule in asked {
                if state.policy_consents.contains(&rule) {
                    continue;
                }
                self.runs[index]
                    .try_append(Event::PolicyConsented {
                        key: key.clone(),
                        rule,
                        by: by.to_string(),
                    })
                    .map_err(|error| {
                        RuntimeError::Io(format!(
                            "could not record the consent for run {id}: {error}"
                        ))
                    })?;
            }
        }
        self.runs[index]
            .try_append(Event::QuestionAnswered {
                key: key.clone(),
                answer: answer.to_string(),
                by: by.to_string(),
            })
            .map_err(|error| {
                RuntimeError::Io(format!("could not record the answer for run {id}: {error}"))
            })?;
        self.requeue(index);
        Ok(())
    }

    /// Lets the blocked step `key` of run `id` go on, as `by`: with an `answer` it resumes as an
    /// answered question does; without one it goes on from where it stopped (a failed try
    /// reruns). Queues the run. Refused when the step is not blocked.
    pub fn unblock(
        &mut self,
        id: &str,
        key: &NodeKey,
        by: &str,
        answer: Option<&str>,
    ) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        if !self.runs[index].state().blocked.contains_key(key) {
            return Err(RuntimeError::NotBlocked(id.to_string(), key.clone()));
        }
        self.runs[index]
            .try_append(Event::Unblocked {
                key: key.clone(),
                by: by.to_string(),
                answer: answer.map(str::to_string),
                rerun: false,
            })
            .map_err(|error| {
                RuntimeError::Io(format!(
                    "could not record the unblock for run {id}: {error}"
                ))
            })?;
        self.requeue(index);
        Ok(())
    }

    /// Whether a start asks the start gates first (some gate is registered). Only while
    /// environment waits are on.
    pub fn set_start_gates(&mut self, on: bool) {
        self.gated = on;
    }

    /// The start gates' questions and answers, for the engine to ask the gates and answer.
    pub fn start_gates_mut(&mut self) -> &mut StartGateQueue {
        &mut self.start_gates
    }

    /// Whether the start gates were asked about `key` of run `index` and have not answered.
    fn gate_pending(&self, index: usize, key: &NodeKey) -> bool {
        self.env_waits && self.gated && self.start_gates.is_pending(&self.runs[index].id, key)
    }

    /// [`LiveRun::held`], and while environment waits are on, a run whose log calls for a wait
    /// not appended yet (a finish, a held check or a start gate's answer since the last
    /// [`Runtime::record_env_waits`], or a crash between the two).
    fn run_held(&self, index: usize, state: &RunState) -> bool {
        let run = &self.runs[index];
        run.held(state)
            || (self.env_waits
                && (!run.gate_waits.is_empty()
                    || !state.env_waits_due().is_empty()
                    || !state.prereqs_due().is_empty()))
    }

    /// Appends the prerequisite wait each run's log calls for ([`RunState::prereqs_due`]), made
    /// by `wait_for` from the run, the key and its report; each such run stays held (no command,
    /// no run slot, no session slot). The ids of the runs that got a wait. Nothing while
    /// unattended runs are off.
    pub fn record_prereq_waits(
        &mut self,
        wait_for: &dyn Fn(&str, &NodeKey, &PrereqReport) -> PrereqWait,
    ) -> Vec<String> {
        let mut changed = Vec::new();
        if !self.env_waits {
            return changed;
        }
        for index in 0..self.runs.len() {
            let due = self.runs[index].state().prereqs_due();
            if due.is_empty() {
                continue;
            }
            let id = self.runs[index].id.clone();
            for (key, report) in due {
                let wait = wait_for(&id, &key, &report);
                log::info!(
                    "workflows: run {id} parks {key} on its prerequisite {}",
                    wait.target_ref()
                );
                self.runs[index].append(Event::PrereqWaitStarted { key, wait });
            }
            self.hold(index);
            changed.push(id);
        }
        changed
    }

    /// Ends the prerequisite wait of run `id` at `key` because its target arrived: appends
    /// `PrereqWaitCleared` with `text`, after which the key resumes its session told `text` (or
    /// reruns with it under "Prerequisite reached:"), and queues the run. Refused when there is
    /// no such wait, so a second clear never reruns the key twice.
    pub fn clear_prereq_wait(
        &mut self,
        id: &str,
        key: &NodeKey,
        text: &str,
    ) -> Result<(), RuntimeError> {
        self.clear_prereq_wait_by(id, key, PrereqCleared::Reached, text)
    }

    /// Records that the prerequisite run `id` waits on at `key` cannot arrive, for `why`:
    /// appends `PrereqCannotArrive` unless the log's last one for this wait says the same.
    /// Whether it appended. The run stays parked. Refused when there is no such wait.
    pub fn record_prereq_cannot_arrive(
        &mut self,
        id: &str,
        key: &NodeKey,
        why: &CannotArrive,
    ) -> Result<bool, RuntimeError> {
        let index = self.live(id)?;
        let state = self.runs[index].state();
        if !state.prereq_waits.contains_key(key) {
            return Err(RuntimeError::NoPrereqWait(id.to_string(), key.clone()));
        }
        if state.prereq_cannot_arrive.get(key) == Some(why) {
            return Ok(false);
        }
        self.runs[index]
            .try_append(Event::PrereqCannotArrive {
                key: key.clone(),
                why: why.clone(),
            })
            .map_err(|error| {
                RuntimeError::Io(format!(
                    "could not record that the prerequisite of run {id} cannot arrive: {error}"
                ))
            })?;
        Ok(true)
    }

    /// Ends the prerequisite wait of run `id` at `key`, `by` its target arriving or a person:
    /// appends `PrereqWaitCleared` with `text`, after which the key resumes its session told
    /// `text`, and queues the run. Refused when there is no such wait.
    pub fn clear_prereq_wait_by(
        &mut self,
        id: &str,
        key: &NodeKey,
        by: PrereqCleared,
        text: &str,
    ) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        if !self.runs[index].state().prereq_waits.contains_key(key) {
            return Err(RuntimeError::NoPrereqWait(id.to_string(), key.clone()));
        }
        self.runs[index]
            .try_append(Event::PrereqWaitCleared {
                key: key.clone(),
                by,
                text: text.to_string(),
            })
            .map_err(|error| {
                RuntimeError::Io(format!("could not record the clear for run {id}: {error}"))
            })?;
        self.requeue(index);
        Ok(())
    }

    /// The environment waits run `id` calls for and does not have yet ([`RunState::env_waits_due`],
    /// and the keys a start gate made wait); empty while environment waits are off.
    pub fn env_waits_due(&self, id: &str) -> Vec<(NodeKey, Failure)> {
        let Some(index) = self.find(id) else {
            return Vec::new();
        };
        if !self.env_waits {
            return Vec::new();
        }
        let run = &self.runs[index];
        let mut due = run.state().env_waits_due();
        for (key, failure) in &run.gate_waits {
            if !due.iter().any(|(due, _)| due == key) {
                due.push((key.clone(), failure.clone()));
            }
        }
        due
    }

    /// Appends the environment wait each run calls for ([`Runtime::env_waits_due`]): action
    /// `Ask` for a check held with no verdict, else the wait `wait_for` makes of it, since `now`.
    /// Each such run stays held. The ids of the runs that got a wait. Nothing while environment
    /// waits are off.
    pub fn record_env_waits(
        &mut self,
        wait_for: &dyn Fn(&WaitDue<'_>) -> EnvWait,
        now: &str,
    ) -> Vec<String> {
        let mut changed = Vec::new();
        if !self.env_waits {
            return changed;
        }
        for index in 0..self.runs.len() {
            let state = self.runs[index].state();
            // A failed run still records a start gate's wait for a retry step's key: the wait
            // reopens it as that key's start would have ([`bongos_workflow_model::replay`]).
            if state.cancelled
                || state.is_over()
                || (state.ended.is_some() && self.runs[index].gate_waits.is_empty())
            {
                self.runs[index].gate_waits.clear();
                continue;
            }
            let id = self.runs[index].id.clone();
            let due = self.env_waits_due(&id);
            self.runs[index].gate_waits.clear();
            if due.is_empty() {
                continue;
            }
            for (key, failure) in due {
                let wait = if failure.reason == FailureReason::CheckNoVerdict {
                    EnvWait::for_failure(&failure, WaitAction::Ask, now)
                } else {
                    let declared = if failure.reason == FailureReason::ProgramDeclared {
                        self.definition(&id).and_then(|definition| {
                            definition
                                .failure_reasons
                                .iter()
                                .find(|decl| decl.name == failure.detail)
                                .and_then(|decl| decl.wait)
                        })
                    } else {
                        None
                    };
                    wait_for(&WaitDue {
                        run: &id,
                        state: &state,
                        key: &key,
                        failure: &failure,
                        declared,
                        now,
                    })
                };
                log::info!(
                    "workflows: run {id} waits on the environment at {key}: {}",
                    failure
                );
                self.runs[index].append(Event::EnvWaitStarted {
                    key: Some(key),
                    wait,
                });
            }
            self.hold(index);
            changed.push(id);
        }
        changed
    }

    /// The wait of run `id` at `key`, with how many waits that key started (what tells this wait
    /// from a later one of the same key); `None` when it has none.
    pub fn env_wait(&self, id: &str, key: &WaitKey) -> Option<(EnvWait, u32)> {
        let state = self.state(id)?;
        let wait = state.env_waits.get(key)?.clone();
        Some((wait, state.env_wait_count.get(key).copied().unwrap_or(0)))
    }

    /// Ends the environment wait of run `id` at `key`: appends `EnvWaitCleared`, then for a check
    /// held with no verdict 47's `Resumed`, and queues the run. The waiting key then reruns from
    /// its start as a new try that does not count against `retries`; completed keys keep their
    /// results. With `count`, only the wait that was the key's `count`-th (a recheck of an
    /// earlier wait clears nothing). Refused when there is no such wait, so a second clear of one
    /// wait never reruns the key twice.
    pub fn clear_wait(
        &mut self,
        id: &str,
        key: &WaitKey,
        by: ClearedBy,
        count: Option<u32>,
    ) -> Result<(), RuntimeError> {
        self.clear_wait_at(id, key, by, count, None)
    }

    /// [`Self::clear_wait`], recording that it cleared `at` (RFC 3339), from which replay counts
    /// how long a usage wait lasted.
    pub fn clear_wait_at(
        &mut self,
        id: &str,
        key: &WaitKey,
        by: ClearedBy,
        count: Option<u32>,
        at: Option<String>,
    ) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        let not_waiting = || RuntimeError::NotWaiting(id.to_string(), key.clone());
        let state = self.runs[index].state();
        let wait = state.env_waits.get(key).ok_or_else(not_waiting)?;
        if count.is_some_and(|count| state.env_wait_count.get(key).copied() != Some(count)) {
            return Err(not_waiting());
        }
        let check_held = wait.reason == FailureReason::CheckNoVerdict
            && key.as_ref().is_some_and(|key| state.held.contains_key(key));
        self.runs[index]
            .try_append(Event::EnvWaitCleared {
                key: key.clone(),
                by,
                at,
            })
            .map_err(|error| {
                RuntimeError::Io(format!("could not record the clear for run {id}: {error}"))
            })?;
        if check_held {
            // 47's rerun path: the held check reruns from its kept parts, with no fix round.
            self.runs[index].append(Event::Resumed);
        }
        self.requeue(index);
        Ok(())
    }

    /// Records how run `id`, which has not begun, starts when it was asked to start at a node
    /// ([`resolve_start_at`](bongos_workflow_model::start_at::resolve_start_at)): for
    /// [`StartAt::At`] a `NodeFinished` with no result and no failure for each handed-back
    /// ancestor, then `StartedAt`; for [`StartAt::Dropped`] a `StartNote` with the note. Nothing
    /// is written for [`StartAt::FromStart`], so a run with no `start_at` has the log it always
    /// had.
    pub fn record_start_at(&mut self, id: &str, start: &StartAt) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        let io = |error: std::io::Error| {
            RuntimeError::Io(format!("could not record the start of run {id}: {error}"))
        };
        match start {
            StartAt::FromStart => {}
            StartAt::Dropped { note } => {
                self.runs[index]
                    .try_append(Event::StartNote { text: note.clone() })
                    .map_err(io)?;
            }
            StartAt::At { node, handed_back } => {
                for ancestor in handed_back {
                    self.runs[index]
                        .try_append(Event::NodeFinished {
                            key: NodeKey::new(ancestor.clone(), 1),
                            try_number: 1,
                            result: None,
                            failure: None,
                            cost_usd: 0.0,
                            turns: None,
                            elapsed_ms: 0,
                            session_id: None,
                            confinement_refusals: Vec::new(),
                            tokens: None,
                            stop: Default::default(),
                        })
                        .map_err(io)?;
                }
                self.runs[index]
                    .try_append(Event::StartedAt {
                        node: node.clone(),
                        handed_back: handed_back.clone(),
                    })
                    .map_err(io)?;
            }
        }
        Ok(())
    }

    /// Run `id`, which has not begun, waits on the environment as a whole instead of ending after
    /// its start preflight refused it: appends `StartDeferred` with the trees its start left,
    /// then the run's own `EnvWaitStarted`, and holds it (no command, no run slot, no session
    /// slot) until [`Runtime::clear_wait`] of the `None` key. Refused when either cannot be
    /// written; a crash between the two leaves a run with no wait, which a reload closes out.
    pub fn wait_start(
        &mut self,
        id: &str,
        trees: DeferredStart,
        wait: EnvWait,
    ) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        let io = |error: std::io::Error| {
            RuntimeError::Io(format!("could not record the wait of run {id}: {error}"))
        };
        self.runs[index]
            .try_append(Event::StartDeferred { trees })
            .map_err(io)?;
        self.runs[index]
            .try_append(Event::EnvWaitStarted { key: None, wait })
            .map_err(io)?;
        self.hold(index);
        Ok(())
    }

    /// Makes run `id`'s wait at `key` one only a person clears: appends a new `EnvWaitStarted` of
    /// the same wait with action `Ask`, saying why in `waits_for`. A recheck of the wait before
    /// it then clears nothing. Refused when the run has no such wait.
    pub fn ask_wait(
        &mut self,
        id: &str,
        key: &WaitKey,
        waits_for: String,
    ) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        let state = self.runs[index].state();
        let Some(wait) = state.env_waits.get(key) else {
            return Err(RuntimeError::NoWaitHeld(id.to_string(), key.clone()));
        };
        let mut wait = wait.clone();
        wait.action = WaitAction::Ask;
        wait.waits_for = waits_for;
        wait.next_check = None;
        wait.reading = None;
        self.runs[index].append(Event::EnvWaitStarted {
            key: key.clone(),
            wait,
        });
        Ok(())
    }

    /// Records a probe of whether a usage limit reset (`UsageProbe`) in run `id`'s log.
    pub fn record_usage_probe(
        &mut self,
        id: &str,
        ok: bool,
        cost_usd: f64,
    ) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        self.runs[index].append(Event::UsageProbe { ok, cost_usd });
        Ok(())
    }

    /// Records a cleanup run for run `id`'s wait at `key` (`EnvCleanupRan`), its `try_n`-th, with
    /// what came of it. Refused when the run has no such wait.
    pub fn record_cleanup(
        &mut self,
        id: &str,
        key: &WaitKey,
        try_n: u32,
        outcome: String,
    ) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        if !self.runs[index].state().env_waits.contains_key(key) {
            return Err(RuntimeError::NoWaitHeld(id.to_string(), key.clone()));
        }
        self.runs[index].append(Event::EnvCleanupRan {
            key: key.clone(),
            try_n,
            outcome,
        });
        Ok(())
    }

    /// Records a recheck of run `id`'s wait at `key`, the key's `count`-th: `EnvRechecked`, which
    /// keeps the wait with what it read. Refused when that wait is no longer open.
    pub fn record_recheck(
        &mut self,
        id: &str,
        key: &WaitKey,
        count: u32,
        ok: bool,
        reading: String,
    ) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        let state = self.runs[index].state();
        if !state.env_waits.contains_key(key)
            || state.env_wait_count.get(key).copied() != Some(count)
        {
            return Err(RuntimeError::NoWaitHeld(id.to_string(), key.clone()));
        }
        self.runs[index].append(Event::EnvRechecked {
            key: key.clone(),
            ok,
            reading,
        });
        Ok(())
    }
}

/// Verification of a success end (feature 53, D11): the engine's checks of a run held at its
/// succeeded end record their markers here (`Verifying`, `Verified`, `Advancing`), and a check
/// runs its processes through the runner under [`NodeKey::verify_pre`]. While such a process
/// runs, the run is `Executing` and counts against `max_concurrent_runs` (it holds no session
/// slot, unless it is the judge's agent, and gets no command); a drain stops it and starts it
/// again afterwards, a halt, cancel or
/// quit stops it for good, and a crash leaves it to the orphan kill at the next load. A run that
/// waits on its checks with no process holds no slot.
impl<R: Runner> Runtime<R> {
    /// Asks for `request` to run as run `id`'s verification process; it starts at the next tick
    /// once a run slot is free and no drain is in force. The receiver answers how it ended, or
    /// is dropped when the process was stopped for good (see [`Self::process_stops`]). Refused
    /// when the run is over or already has a process asked for or running.
    pub fn request_process(
        &mut self,
        id: &str,
        request: ProcessRequest,
    ) -> Result<oneshot::Receiver<Result<ProcessOutput, Failure>>, RuntimeError> {
        let index = self.live(id)?;
        if self.quitting {
            return Err(RuntimeError::Io("the app is quitting".to_string()));
        }
        let run = &mut self.runs[index];
        if run.process_pending.is_some() || run.process_running.is_some() {
            return Err(RuntimeError::Io(format!(
                "run {id} runs a verification process already"
            )));
        }
        let (reply, receiver) = oneshot::channel();
        run.process_pending = Some(PendingProcess { request, reply });
        Ok(receiver)
    }

    /// How many times a verification process of run `id` was stopped for good: a check that
    /// began before the last stop has no verdict to give. 0 for a run not loaded.
    pub fn process_stops(&self, id: &str) -> u32 {
        self.find(id)
            .map_or(0, |index| self.runs[index].process_stops)
    }

    /// Whether [`Runtime::quit`] ran: nothing of a run is settled after it.
    pub fn is_quitting(&self) -> bool {
        self.quitting
    }

    /// Starts the verification processes asked for, oldest run first, while run slots are free
    /// (a run that does not count toward the limit starts at once). None while draining.
    fn start_processes(&mut self) -> bool {
        if self.quitting || self.draining {
            return false;
        }
        let mut executing = self.hand_started_executing();
        let mut changed = false;
        for index in 0..self.runs.len() {
            let Some(session) = self.runs[index]
                .process_pending
                .as_ref()
                .map(|pending| pending.request.session)
            else {
                continue;
            };
            let counted = self.runs[index].started_by.counts_toward_run_limit();
            if counted && !self.limits.admits_run(executing) {
                continue;
            }
            // An agent's process (the judge) takes a session slot like an agent node's try.
            if session && self.limits.free_sessions(self.sessions_in_flight()) == 0 {
                continue;
            }
            let Some(pending) = self.runs[index].process_pending.take() else {
                continue;
            };
            let key = NodeKey::verify_pre();
            let try_number = self.runs[index].next_try(&key);
            let id = self.runs[index].id.clone();
            changed = true;
            match self
                .runner
                .start_process(&id, &key, try_number, &pending.request)
            {
                Ok(record) => {
                    let run = &mut self.runs[index];
                    run.append(Event::NodeStarted {
                        key: key.clone(),
                        try_number,
                        pid: record.pid,
                        pid_start_time: record.start_time,
                    });
                    run.in_flight.insert(key);
                    run.process_running = Some(pending);
                    run.status = Status::Executing;
                    if counted {
                        executing += 1;
                    }
                }
                Err(failure) => {
                    pending.reply.send(Err(failure)).ok();
                }
            }
        }
        changed
    }

    /// Appends the finish of run `index`'s verification process and answers the check that
    /// asked for it. The run gives its slot back.
    fn finish_process(&mut self, index: usize, finish: Finish) {
        let run = &mut self.runs[index];
        let (result, failure) = match &finish.outcome {
            Ok(value) => (Some(value.clone()), None),
            Err(failure) => (None, Some(failure.clone())),
        };
        run.append(Event::NodeFinished {
            key: finish.key.clone(),
            try_number: finish.try_number,
            result,
            failure,
            cost_usd: finish.cost_usd,
            turns: None,
            elapsed_ms: finish.elapsed_ms,
            session_id: None,
            confinement_refusals: Vec::new(),
            tokens: None,
            stop: Default::default(),
        });
        if run.status == Status::Executing {
            run.status = Status::Held;
        }
        if let Some(pending) = run.process_running.take() {
            let key = finish.key;
            let answer = finish.outcome.and_then(|value| {
                serde_json::from_value::<ProcessOutput>(value).map_err(|error| {
                    Failure::new(
                        FailureReason::ProgramResultInvalid,
                        Some(key),
                        error.to_string(),
                    )
                })
            });
            pending.reply.send(answer).ok();
        }
    }

    /// Appends one marker of the verification of run `id`'s success end: `Verifying`,
    /// `Verified` or `Advancing`. Refused for any other event, when the run is over or held (a
    /// halt, a wait, an end), and when the event cannot be written, so a marker the caller acts
    /// on is on disk first.
    pub fn record_end_marker(&mut self, id: &str, event: Event) -> Result<(), RuntimeError> {
        if !matches!(
            event,
            Event::Verifying { .. } | Event::Verified { .. } | Event::Advancing { .. }
        ) {
            return Err(RuntimeError::Io(format!(
                "not a marker of a success end: {event:?}"
            )));
        }
        let index = self.live(id)?;
        let state = self.runs[index].state();
        if LiveRun::is_held(&state) {
            return Err(RuntimeError::Io(format!(
                "run {id} is not waiting at its success end"
            )));
        }
        self.runs[index].try_append(event).map_err(|error| {
            RuntimeError::Io(format!("could not record the end of run {id}: {error}"))
        })
    }

    /// Appends what the judge of run `id`'s success end said (`Judged`), refused like
    /// [`Self::record_end_marker`]. A `halt` halts the run: it is held for a person, and the
    /// event alone keeps it halted at a reload, so nothing of its end runs again.
    pub fn record_judged(
        &mut self,
        id: &str,
        verdict: JudgeVerdict,
        why: String,
    ) -> Result<(), RuntimeError> {
        let index = self.live(id)?;
        let state = self.runs[index].state();
        if LiveRun::is_held(&state) {
            return Err(RuntimeError::Io(format!(
                "run {id} is not waiting at its success end"
            )));
        }
        self.runs[index]
            .try_append(Event::Judged { verdict, why })
            .map_err(|error| {
                RuntimeError::Io(format!("could not record the judge of run {id}: {error}"))
            })?;
        if verdict == JudgeVerdict::Halt {
            self.stop_in_flight(&[index]);
            self.hold(index);
            self.notify_drained();
        }
        Ok(())
    }

    /// Appends `StartFingerprint { digest }` to run `id`, once per attempt: what its success end
    /// is compared with. Whether it was written now (not when the attempt has one already).
    pub fn record_start_fingerprint(
        &mut self,
        id: &str,
        digest: String,
    ) -> Result<bool, RuntimeError> {
        let index = self.live(id)?;
        if self.runs[index].state().start_fingerprint.is_some() {
            return Ok(false);
        }
        self.runs[index]
            .try_append(Event::StartFingerprint { digest })
            .map_err(|error| {
                RuntimeError::Io(format!("could not record the start of run {id}: {error}"))
            })?;
        Ok(true)
    }
}

/// The events of a gate closed by policy: `opened`, its close by [`BY_POLICY`] with `close`'s
/// comment and, for an unattended close, the decision a person reviews later. They are appended in
/// one write, so a log that ends after the open alone replays as an open gate that asks.
fn policy_close(opened: Event, key: NodeKey, question: String, close: GateClose) -> Vec<Event> {
    let mut events = vec![
        opened,
        Event::GateClosed {
            key: key.clone(),
            by: BY_POLICY.to_string(),
            edit: None,
            comment: Some(close.comment),
        },
    ];
    if close.unattended {
        events.push(Event::DecisionRecorded {
            key,
            decision_id: bongos_work_model::new_id(),
            decision: bongos_workflow_model::record::DecisionEntry {
                question,
                options: vec!["approve".to_string(), "cancel".to_string()],
                default: "approve".to_string(),
                why: UNATTENDED_REASON.to_string(),
            },
            resumes: false,
        });
    }
    events
}

/// Whether a run whose state is `state` is held at its success end by its verification
/// markers: checking, passed the checks before the advance, or advancing. Such a run never
/// executes again; the engine re-enters its settlement from the markers.
fn verifying_end(state: &RunState) -> bool {
    state.verifying.is_some() || state.pre_passed || state.advancing.is_some()
}

/// The key whose finish took the run's cost to `cap` or past it, with the cost then; `None` with
/// no cap, no finished try, or a cost under the cap.
fn cap_crossing(state: &RunState, cap: Option<f64>) -> Option<(NodeKey, f64)> {
    let cap = cap?;
    if state.cost_usd < cap {
        return None;
    }
    let mut cost = 0.0;
    for finished in &state.finished {
        cost += finished.cost_usd;
        if cost >= cap {
            return Some((finished.key.clone(), state.cost_usd));
        }
    }
    None
}

/// The keys recorded running here: every running key but the ones placed elsewhere.
fn local_running(state: &RunState) -> Vec<NodeKey> {
    state
        .running
        .keys()
        .filter(|key| !state.placed.contains_key(*key))
        .cloned()
        .collect()
}

/// For a checks key inside a fan-out branch of a run with a worktree: makes the branch's worktree
/// when it is not there yet, as a program or agent key's start does, since the checks run there
/// and never in the run's own worktree. Any other key needs nothing.
pub(crate) fn checks_branch_tree(
    definition: &Definition,
    binding: Option<&RunBinding>,
    key: &NodeKey,
) -> Result<(), Failure> {
    let Some(binding) = binding else {
        return Ok(());
    };
    if key.branch.is_empty()
        || !definition
            .node(&key.node)
            .is_some_and(|node| node.is_checks())
    {
        return Ok(());
    }
    crate::dispatch_agent::node_worktree(key, binding)
        .map(drop)
        .map_err(|detail| {
            Failure::new(
                FailureReason::WorktreeUnavailable,
                Some(key.clone()),
                detail,
            )
        })
}

fn process_record(running: &RunningNode) -> ProcessRecord {
    ProcessRecord {
        pid: running.pid,
        start_time: running.pid_start_time,
    }
}

/// Opens (or creates) the attempt's `events.jsonl`, repairs a tail cut by a crash, and reads it.
fn open_run(spec: RunSpec) -> Result<LiveRun, RuntimeError> {
    std::fs::create_dir_all(&spec.attempt_dir)
        .map_err(|error| RuntimeError::io(&spec.attempt_dir, error))?;
    let path = spec.attempt_dir.join(EVENTS_FILE);
    let mut log = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .open(&path)
        .map_err(|error| RuntimeError::io(&path, error))?;
    let parsed = record::repair(&mut log).map_err(|error| RuntimeError::io(&path, error))?;
    if parsed.dropped_tail {
        log::warn!(
            "workflows: dropped a cut last line of {} (a crash mid-write)",
            path.display()
        );
    }
    Ok(LiveRun {
        id: spec.id,
        definition: spec.definition,
        log,
        events: parsed.events,
        status: Status::Held,
        in_flight: BTreeSet::new(),
        builtins: BTreeMap::new(),
        binding: None,
        loop_bound: spec.loop_bound,
        started_by: StartedBy::Person,
        landing: BTreeMap::new(),
        pool_waiting: BTreeMap::new(),
        reported: BTreeSet::new(),
        gate_waits: BTreeMap::new(),
        unattended: None,
        process_pending: None,
        process_running: None,
        process_stops: 0,
        test_mode: None,
        scripts: BTreeMap::new(),
    })
}

/// Whether a try of `key` holds a session slot: every node's but a checks node's, which pools
/// govern instead, and never the verification process of a success end (no agent session).
pub fn holds_session(definition: &Definition, key: &NodeKey) -> bool {
    !key.is_verify()
        && !definition
            .node(&key.node)
            .is_some_and(bongos_workflow_model::definition::Node::is_checks)
}

/// The calls an agent was refused and recovered from in the finishes of `events` (of `key`'s try
/// `try_number` when given), as the Claude runner recorded them (redacted and cut), once each.
pub(crate) fn recovered_refusals(events: &[Event], only: Option<(&NodeKey, u32)>) -> Vec<String> {
    let mut refused: Vec<String> = Vec::new();
    for event in events {
        let Event::NodeFinished {
            key,
            try_number,
            confinement_refusals,
            ..
        } = event
        else {
            continue;
        };
        if only.is_some_and(|(only, number)| only != key || number != *try_number) {
            continue;
        }
        for refusal in confinement_refusals {
            if let Some(call) = refusal.strip_prefix(crate::runner_claude::RECOVERED_DENIAL)
                && !refused.iter().any(|seen| seen == call)
            {
                refused.push(call.to_string());
            }
        }
    }
    refused
}

/// What a stop line adds after the stop's `label`: the refused calls of the try (a denial that
/// failed it, then the recovered ones) the label does not already hold, or nothing.
pub(crate) fn refused_suffix(
    label: &str,
    failure: Option<&Failure>,
    recovered: &[String],
) -> String {
    let denied = failure
        .filter(|failure| failure.reason == FailureReason::PermissionDenied)
        .map(|failure| failure.detail.as_str());
    let calls: Vec<&str> = denied
        .into_iter()
        .chain(recovered.iter().map(String::as_str))
        .filter(|call| !label.contains(call))
        .collect();
    if calls.is_empty() {
        String::new()
    } else {
        format!(" (refused: {})", calls.join("; "))
    }
}

/// The log line of run `id` halting, with the calls its agents were refused and recovered from.
pub(crate) fn halt_line(id: &str, events: &[Event]) -> String {
    let refused = recovered_refusals(events, None);
    if refused.is_empty() {
        format!("workflows: run {id} halted")
    } else {
        format!(
            "workflows: run {id} halted (refused: {})",
            refused.join("; ")
        )
    }
}

#[path = "runtime_test_mode.rs"]
pub mod test_mode;

/// The scripted runner of the tests, for other crates' tests too with the `test-support` feature.
#[cfg(any(test, feature = "test-support"))]
#[path = "runtime_fake.rs"]
pub mod fake;
