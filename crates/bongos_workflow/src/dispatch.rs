//! The app's node runner: [`AppRunner`] picks the node kind that runs each node (the agent kind,
//! the program kind, or a built-in) and fans polling and stopping out to every kind. A kind not
//! plugged in fails its nodes. The engine builds one and refreshes its [`RunnerInputs`] before every tick.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};

use bongos_workflow_model::definition::{AgentKind, NodeKind as DefinitionKind};
use bongos_workflow_model::unsandboxed::{self, Mode};
use bongos_workflow_model::{Failure, FailureReason, NodeKey};

use crate::agent_confinement::AgentConfinementSettings;
use crate::dispatch_agent::AgentNodes;
use crate::dispatch_program::ProgramNodes;
use crate::lifecycle::agent_of;
use crate::process::{NodeProcess, ProcessRecord, stop_all};
use crate::reports::Deletions;
use crate::runner_claude::{AgentDefaults, ClaudeCli};
use crate::runner_program::{Interpreter, ProgramSettings};
use crate::runtime::{Finish, NodeStart, ProcessOutput, ProcessRequest, RunBinding, Runner};
use crate::worktrees::{self, Git, GitError, RunWorktree, branch_worktree_path};
use bongos_workflow_model::scheduler::Branch;

/// What the app knows that node kinds need, read when a node starts: the agent defaults, the
/// Claude CLI check, the MCP servers, `mcp_exclude` and the base environment. The program settings,
/// the interpreter and the remote hosts join it with their kinds.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunnerSnapshot {
    /// `workflows.agents`.
    pub agents: AgentDefaults,
    /// The Claude CLI check ([`ClaudeCli::check`]); `None` until the app has run it.
    pub claude: Option<Result<ClaudeCli, Failure>>,
    /// The MCP servers discovered for each agent CLI.
    pub mcp_installed: BTreeMap<AgentKind, BTreeSet<String>>,
    /// `workflows.mcp_exclude`.
    pub mcp_exclude: Vec<String>,
    /// The environment agent processes take `PATH`, `HOME`, `LANG` and `TMPDIR` from.
    pub base_env: BTreeMap<String, String>,
    /// The program settings (`workflows.programs.*` and the poll settings).
    pub programs: ProgramSettings,
    /// The Python check ([`Interpreter::find`]); `None` until the app has run it.
    pub interpreter: Option<Result<Interpreter, Failure>>,
    /// The hosts `@remote` stands for, by run id; a run with no entry takes them from the task
    /// repository's push remote when its node starts.
    pub remote_hosts: BTreeMap<String, Vec<String>>,
    /// The runs whose project's `runs.unsandboxed` refuses unsandboxed starts, by run id.
    pub refusing_runs: BTreeSet<String>,
    /// `confinement.agent_steps` and `confinement.agent_state_paths`.
    pub agent_confinement: AgentConfinementSettings,
    /// `unattended_runs.usage_limit_patterns`.
    pub usage_limit_patterns: Vec<String>,
    /// The texts appended to an agent's system file by whether the run is unattended; empty until
    /// the app fills them.
    pub unattended_texts: UnattendedTexts,
    /// The texts of runs whose project replaces the shipped ones, by run id; a run with no entry
    /// takes [`Self::unattended_texts`].
    pub run_texts: BTreeMap<String, UnattendedTexts>,
    /// Whether node schemas offer `bongos_prerequisite` (`unattended_runs.enabled`).
    pub prerequisite: bool,
    /// The routing table landed for each run's project, by run id, while a routing source is set
    /// ([`crate::model_routing::RoutingSeam`]); a run with no entry is not routed.
    pub routing: BTreeMap<String, crate::model_routing::LandedRouting>,
    /// The tool-call policy of agent steps ([`crate::tool_policy`]); off until the app turns on
    /// `unattended_runs.enabled`.
    pub policy: crate::tool_policy::PolicyInputs,
    /// The rules and forced modes other features add to runs' steps
    /// ([`crate::tool_policy::ExtraPolicyRules`]), read whatever `unattended_runs.enabled` says.
    pub extra_policy: crate::tool_policy::ExtraPolicies,
    /// The work-ahead hook of each run a lane works ahead of its parent, by run id; a run with no
    /// entry runs no work-ahead hook.
    pub work_ahead: BTreeMap<String, crate::runner_claude::WorkAheadHook>,
}

/// The two texts that explain the engine-owned result fields to an agent, one for an unattended
/// run and one for an attended run. Empty texts append nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnattendedTexts {
    pub unattended: String,
    pub attended: String,
    /// The text about `bongos_prerequisite`, appended after the other only while
    /// [`RunnerSnapshot::prerequisite`] is on.
    pub prerequisite: String,
}

impl UnattendedTexts {
    /// The text for a run that is `unattended` or not.
    pub fn for_run(&self, unattended: bool) -> &str {
        if unattended {
            &self.unattended
        } else {
            &self.attended
        }
    }
}

impl RunnerSnapshot {
    /// The texts explaining the engine-owned fields to the agents of `run`: its project's, else
    /// the shipped ones.
    pub fn texts_for(&self, run: &str) -> &UnattendedTexts {
        self.run_texts.get(run).unwrap_or(&self.unattended_texts)
    }

    /// The effective `workflows.programs.unsandboxed` mode of `run`: the user setting, or
    /// `Refuse` when the run's project refuses, whatever the setting.
    pub fn unsandboxed_mode(&self, run: &str) -> Mode {
        unsandboxed::effective_mode(self.programs.unsandboxed, self.refusing_runs.contains(run))
    }
}

/// A shared, replaceable [`RunnerSnapshot`]: the app sets it, the runner reads a copy.
#[derive(Debug, Clone, Default)]
pub struct RunnerInputs(Arc<Mutex<RunnerSnapshot>>);

impl RunnerInputs {
    pub fn new(snapshot: RunnerSnapshot) -> Self {
        Self(Arc::new(Mutex::new(snapshot)))
    }

    pub fn set(&self, snapshot: RunnerSnapshot) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = snapshot;
    }

    pub fn snapshot(&self) -> RunnerSnapshot {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// One kind of node: how its tries start, end and stop. `Send`, since the engine's runner is.
pub(crate) trait NodeKind: Send {
    fn start(
        &mut self,
        node: &NodeStart<'_>,
        binding: &RunBinding,
        inputs: &RunnerSnapshot,
    ) -> Result<ProcessRecord, Failure>;

    /// The tries that ended since the last call.
    fn poll(&mut self) -> Vec<Finish>;

    fn stop(&mut self, tries: &[(String, NodeKey)]);
}

/// The node kinds an [`AppRunner`] dispatches to; a kind not plugged in fails its nodes.
#[derive(Default)]
pub(crate) struct Kinds {
    agent: Option<Box<dyn NodeKind>>,
    program: Option<Box<dyn NodeKind>>,
}

impl Kinds {
    pub(crate) fn set_agent(&mut self, kind: Box<dyn NodeKind>) {
        self.agent = Some(kind);
    }

    pub(crate) fn set_program(&mut self, kind: Box<dyn NodeKind>) {
        self.program = Some(kind);
    }

    fn wired(&mut self) -> impl Iterator<Item = &mut Box<dyn NodeKind>> {
        [&mut self.agent, &mut self.program]
            .into_iter()
            .filter_map(Option::as_mut)
    }
}

/// The runner of the app: dispatches each node to its kind.
pub struct AppRunner {
    kinds: Kinds,
    bindings: BTreeMap<String, RunBinding>,
    inputs: RunnerInputs,
    /// The git that merges fan-out branches at their joins.
    git: Git,
    /// The verification processes running ([`Runner::start_process`]).
    processes: Vec<ProcessTry>,
}

/// A verification process running, its output going to `output` in the attempt directory.
struct ProcessTry {
    run: String,
    key: NodeKey,
    try_number: u32,
    process: NodeProcess,
    output: PathBuf,
}

/// The most of a verification process's output its result keeps: the end of it.
pub(crate) const PROCESS_OUTPUT_CAP: usize = 64 * 1024;

impl Default for AppRunner {
    fn default() -> Self {
        Self {
            kinds: Kinds::default(),
            bindings: BTreeMap::new(),
            inputs: RunnerInputs::default(),
            git: Git::new("git"),
            processes: Vec::new(),
        }
    }
}

/// The end of the file at `path`, at most [`PROCESS_OUTPUT_CAP`] bytes, as text.
/// Only the tail is read, however long the output grew.
pub(crate) fn output_tail(path: &Path) -> String {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let Ok(mut file) = File::open(path) else {
        return String::new();
    };
    let len = file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
    let start = len.saturating_sub(PROCESS_OUTPUT_CAP as u64);
    let mut bytes = Vec::new();
    if file.seek(SeekFrom::Start(start)).is_err()
        || file
            .take(PROCESS_OUTPUT_CAP as u64)
            .read_to_end(&mut bytes)
            .is_err()
    {
        return String::new();
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

impl AppRunner {
    /// A runner with the agent and program kinds plugged in (the built-ins run through the
    /// runtime's [`crate::BuiltinNodes`]).
    pub fn new(inputs: RunnerInputs) -> Self {
        let mut runner = Self {
            inputs,
            ..Self::default()
        };
        runner.kinds.set_agent(Box::new(AgentNodes::default()));
        runner.kinds.set_program(Box::new(ProgramNodes::default()));
        runner
    }

    #[cfg(test)]
    pub(crate) fn kinds_mut(&mut self) -> &mut Kinds {
        &mut self.kinds
    }

    /// Replaces the git that merges fan-out branches, so tests can isolate it.
    #[cfg(test)]
    pub(crate) fn set_git(&mut self, git: Git) {
        self.git = git;
    }

    /// Blocks until every verification process running has exited, so a test sees its finish
    /// at the next poll without waiting on time.
    #[cfg(test)]
    pub(crate) fn wait_processes(&mut self) {
        for process in &mut self.processes {
            futures::executor::block_on(process.process.child().status()).ok();
        }
    }

    pub fn inputs(&self) -> &RunnerInputs {
        &self.inputs
    }

    fn run_in(
        slot: &mut Option<Box<dyn NodeKind>>,
        node: &NodeStart<'_>,
        bindings: &BTreeMap<String, RunBinding>,
        inputs: &RunnerInputs,
    ) -> Result<ProcessRecord, Failure> {
        let Some(kind) = slot else {
            return Err(Failure::new(
                FailureReason::AgentNotInstalledOrLoggedOut,
                Some(node.key.clone()),
                "no runner is plugged in for this kind of node",
            ));
        };
        let binding = node
            .binding
            .or_else(|| bindings.get(node.run))
            .ok_or_else(|| {
                Failure::new(
                    FailureReason::WorktreeUnavailable,
                    Some(node.key.clone()),
                    format!("run {} has no worktree bound", node.run),
                )
            })?;
        kind.start(node, binding, &inputs.snapshot())
    }
}

impl Runner for AppRunner {
    fn start(
        &mut self,
        run: &str,
        _definition: &bongos_workflow_model::Definition,
        key: &NodeKey,
        _try_number: u32,
    ) -> Result<ProcessRecord, Failure> {
        // The runtime starts every node through `start_node`, which has the run's binding.
        Err(Failure::new(
            FailureReason::WorktreeUnavailable,
            Some(key.clone()),
            format!("run {run} has no worktree bound"),
        ))
    }

    fn bind(&mut self, run: &str, binding: RunBinding) {
        self.bindings.insert(run.to_string(), binding);
    }

    fn unbind(&mut self, run: &str) {
        self.bindings.remove(run);
    }

    fn unsandboxed_mode(&self, run: &str) -> Mode {
        self.inputs.snapshot().unsandboxed_mode(run)
    }

    /// Routes an agent node's try by the table landed for the run's project; `None` while no
    /// routing source is set.
    fn route(
        &mut self,
        run: &str,
        definition: &bongos_workflow_model::Definition,
        key: &NodeKey,
        state: &bongos_workflow_model::RunState,
    ) -> Option<bongos_workflow_model::RoutedTry> {
        let node = definition.node(&key.node)?;
        if node.kind.value != DefinitionKind::Agent {
            return None;
        }
        let snapshot = self.inputs.snapshot();
        let landed = snapshot.routing.get(run)?;
        let effort_supported = |runner: &str| {
            runner == crate::model_routing::CLAUDE_RUNNER
                && matches!(&snapshot.claude, Some(Ok(cli)) if cli.has_flag("--effort"))
        };
        Some(crate::model_routing::route_try(
            landed,
            definition,
            node,
            key,
            state,
            &effort_supported,
        ))
    }

    fn start_node(&mut self, node: NodeStart<'_>) -> Result<ProcessRecord, Failure> {
        let fail = |reason, detail: String| Failure::new(reason, Some(node.key.clone()), detail);
        let Some(definition_node) = node.definition.node(&node.key.node) else {
            return Err(fail(
                FailureReason::NodeOutputInvalid,
                format!("the definition has no node '{}'", node.key.node),
            ));
        };
        match definition_node.kind.value {
            DefinitionKind::Agent => match routed_agent(&node, definition_node) {
                AgentKind::Claude => {
                    Self::run_in(&mut self.kinds.agent, &node, &self.bindings, &self.inputs)
                }
                AgentKind::Codex => {
                    // The Codex runner has no hook: a rule it cannot enforce refuses the start
                    // first, whether the node names Codex or a route sent it there.
                    let binding = node.binding.or_else(|| self.bindings.get(node.run));
                    if let Some(binding) = binding {
                        let snapshot = self.inputs.snapshot();
                        let policy = crate::tool_policy::step_policy_with(
                            &node,
                            binding,
                            &snapshot.policy,
                            &snapshot.extra_policy,
                            Some(crate::model_routing::CODEX_RUNNER),
                        )?;
                        if let Some(failure) = policy
                            .as_ref()
                            .and_then(|policy| crate::tool_policy::codex_refusal(&node, policy))
                        {
                            return Err(failure);
                        }
                    }
                    Err(fail(
                        FailureReason::AgentNotInstalledOrLoggedOut,
                        "Codex nodes are not supported yet".to_string(),
                    ))
                }
            },
            DefinitionKind::Program => match &definition_node.use_node {
                Some(name) => Err(fail(
                    FailureReason::ProgramInterpreterMissing,
                    format!("built-in `{}` is not registered", name.value),
                )),
                None => Self::run_in(&mut self.kinds.program, &node, &self.bindings, &self.inputs),
            },
        }
    }

    /// A Claude node can resume its session when the checked CLI offers `--resume`.
    fn can_resume(&self, definition: &bongos_workflow_model::Definition, key: &NodeKey) -> bool {
        let Some(node) = definition.node(&key.node) else {
            return false;
        };
        node.kind.value == DefinitionKind::Agent
            && agent_of(definition, node) == AgentKind::Claude
            && self.kinds.agent.is_some()
            && matches!(
                &self.inputs.snapshot().claude,
                Some(Ok(cli)) if cli.has_flag("--resume")
            )
    }

    fn deletions(&mut self, run: &str, key: &NodeKey) -> Option<Deletions> {
        let binding = self.bindings.get(run)?;
        deletions_in(&self.git, binding, key)
    }

    fn policy_stop(&mut self, run: &str, key: &NodeKey, try_number: u32) -> Option<String> {
        let binding = self.bindings.get(run)?;
        let log = crate::run_view::try_dir(&binding.attempt_dir, key, try_number)
            .join(bongos_unattended_model::hook::LOG_FILE);
        bongos_unattended_model::hook::stop_in_log(&log).map(|stop| stop.detail())
    }

    fn policy_proof(
        &mut self,
        run: &str,
        key: &NodeKey,
        try_number: u32,
        start: Option<&bongos_unattended_model::enforcement::PolicyStart>,
    ) -> Option<bongos_unattended_model::enforcement::Proof> {
        // Only a try the runner started with the hook has a proof to give.
        let start = start?;
        let binding = self.bindings.get(run)?;
        let try_dir = crate::run_view::try_dir(&binding.attempt_dir, key, try_number);
        Some(bongos_unattended_model::enforcement::prove(
            start,
            &try_dir,
            &try_dir.join(crate::runner_claude::STREAM_FILE),
        ))
    }

    /// Runs the process in its own session, in `request.dir` or the run's worktree, its
    /// standard output and error going to `verify-pre-<try>.log` in the attempt directory.
    fn start_process(
        &mut self,
        run: &str,
        key: &NodeKey,
        try_number: u32,
        request: &ProcessRequest,
    ) -> Result<ProcessRecord, Failure> {
        let fail = |reason, detail: String| Failure::new(reason, Some(key.clone()), detail);
        let Some(binding) = self.bindings.get(run) else {
            return Err(fail(
                FailureReason::WorktreeUnavailable,
                format!("run {run} has no worktree bound"),
            ));
        };
        let output = binding
            .attempt_dir
            .join(format!("verify-pre-{try_number}.log"));
        let io = |error: std::io::Error| {
            fail(
                FailureReason::WorktreeUnavailable,
                format!("{}: {error}", output.display()),
            )
        };
        let file = File::create(&output).map_err(io)?;
        let errors = file.try_clone().map_err(io)?;
        let mut command = Command::new(&request.program);
        command
            .args(&request.args)
            .current_dir(
                request
                    .dir
                    .clone()
                    .unwrap_or_else(|| binding.worktree.path.clone()),
            )
            .envs(request.env.iter().map(|(name, value)| (name, value)));
        let stdin = match &request.stdin {
            Some(path) => Stdio::from(File::open(path).map_err(|error| {
                fail(
                    FailureReason::WorktreeUnavailable,
                    format!("{}: {error}", path.display()),
                )
            })?),
            None => Stdio::null(),
        };
        let process = NodeProcess::spawn(command, stdin, Stdio::from(file), Stdio::from(errors))
            .map_err(|error| {
                fail(
                    FailureReason::ProgramInterpreterMissing,
                    format!("{}: {error}", request.program),
                )
            })?;
        let record = process.record();
        self.processes.push(ProcessTry {
            run: run.to_string(),
            key: key.clone(),
            try_number,
            process,
            output,
        });
        Ok(record)
    }

    fn poll(&mut self) -> Vec<Finish> {
        let mut finishes: Vec<Finish> = self.kinds.wired().flat_map(|kind| kind.poll()).collect();
        let mut running = Vec::new();
        for mut done in std::mem::take(&mut self.processes) {
            let status = match done.process.child().try_status() {
                Ok(None) => {
                    running.push(done);
                    continue;
                }
                Ok(Some(status)) => Ok(status.code()),
                Err(error) => Err(error),
            };
            let outcome = status
                .map_err(|error| {
                    Failure::new(
                        FailureReason::ProgramExitedNonzero,
                        Some(done.key.clone()),
                        error.to_string(),
                    )
                })
                .and_then(|exit_code| {
                    serde_json::to_value(ProcessOutput {
                        exit_code,
                        output: output_tail(&done.output),
                    })
                    .map_err(|error| {
                        Failure::new(
                            FailureReason::ProgramResultInvalid,
                            Some(done.key.clone()),
                            error.to_string(),
                        )
                    })
                });
            finishes.push(Finish {
                outcome,
                ..Finish::ok(done.run, done.key, done.try_number, serde_json::Value::Null)
            });
        }
        self.processes = running;
        finishes
    }

    fn stop(&mut self, tries: &[(String, NodeKey)]) {
        for kind in self.kinds.wired() {
            kind.stop(tries);
        }
        let (mut stopped, running): (Vec<ProcessTry>, Vec<ProcessTry>) =
            std::mem::take(&mut self.processes)
                .into_iter()
                .partition(|process| {
                    tries
                        .iter()
                        .any(|(run, key)| *run == process.run && *key == process.key)
                });
        self.processes = running;
        if !stopped.is_empty() {
            let mut processes: Vec<NodeProcess> =
                stopped.drain(..).map(|process| process.process).collect();
            stop_all(&mut processes);
        }
    }

    fn merge_branch(&mut self, run: &str, join: &str, branch: &Branch) -> Result<String, Failure> {
        let Some(binding) = self.bindings.get(run) else {
            return Err(Failure::new(
                FailureReason::WorktreeUnavailable,
                None,
                format!("run {run} has no worktree bound"),
            ));
        };
        // A branch's worktree is made for its innermost fan (`dispatch_agent::node_worktree`).
        let Some((fan, index)) = branch.last() else {
            return Err(Failure::new(
                FailureReason::MergeConflict,
                None,
                format!("join '{join}' was handed an empty branch"),
            ));
        };
        // A run on a snapshot or in a work directory has no branches: every key ran in its one
        // tree, so the join has nothing to merge and no commit to name.
        if binding.setup.branchless() {
            return Ok(String::new());
        }
        merge_into_run(&self.git, &binding.worktree, fan, *index)
    }
}

/// The files the try of `key` left deleted in the run worktree against the run's start (where the
/// run branch left the task's branch): deletions committed since, staged or not
/// (`git diff --name-only --diff-filter=D <start>`, which compares with the tree). The allowance is
/// the task's `max_deletions` key. `None` for a key in a fan-out branch, a run with no branches,
/// or when git cannot tell.
fn deletions_in(git: &Git, binding: &RunBinding, key: &NodeKey) -> Option<Deletions> {
    if binding.setup.branchless() || !key.branch.is_empty() {
        return None;
    }
    let task_branch = binding.checkout.branch.as_deref()?;
    let at = binding.worktree.at();
    let start =
        futures::executor::block_on(git.run_at(at, &["merge-base", "HEAD", task_branch])).ok()?;
    let deleted = futures::executor::block_on(git.run_at(
        at,
        &[
            "diff",
            "--name-only",
            "--no-renames",
            "--diff-filter=D",
            &start,
        ],
    ))
    .ok()?;
    let count = deleted.lines().filter(|line| !line.is_empty()).count() as u32;
    Some(Deletions {
        count,
        allowed: task_max_deletions(binding),
    })
}

/// The `max_deletions` key of the run's task definition (a key the task format keeps among its
/// unknown ones), when it has one.
fn task_max_deletions(binding: &RunBinding) -> Option<u32> {
    let path = match &binding.setup.task_source {
        Some(source) => source.task_toml.clone(),
        None => bongos_work_model::layout::task_file(&binding.task_dir),
    };
    let text = std::fs::read_to_string(path).ok()?;
    let table: toml::Table = text.parse().ok()?;
    table
        .get("max_deletions")
        .and_then(toml::Value::as_integer)
        .and_then(|max| u32::try_from(max).ok())
}

/// Merges fan-out branch `index` of `fan` into the run branch with [`worktrees::join`], in the
/// run worktree, and returns the run branch's head. A branch that never got a worktree here (none
/// of its nodes ran in one) has nothing to merge, unless its fan-out branch is there all the same:
/// a branch placed elsewhere comes back as that branch alone. A conflict is aborted, leaving every
/// branch as it was, and fails naming the files.
fn merge_into_run(git: &Git, run: &RunWorktree, fan: &str, index: u32) -> Result<String, Failure> {
    let git_failure =
        |error: GitError| Failure::new(FailureReason::WorktreeUnavailable, None, error.to_string());
    let fetched = || {
        let branch = worktrees::fan_out_branch_name(&run.branch, fan, index);
        futures::executor::block_on(git.run_at(
            run.at(),
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{branch}"),
            ],
        ))
        .is_ok()
    };
    if branch_worktree_path(&run.run_dir, fan, index).exists() || fetched() {
        let outcome = futures::executor::block_on(worktrees::join(git, run, fan, &[index]))
            .map_err(git_failure)?;
        if let Some((_, files)) = outcome.conflict {
            return Err(Failure::new(
                FailureReason::MergeConflict,
                None,
                format!("merge conflict in {}", files.join(", ")),
            ));
        }
    }
    futures::executor::block_on(git.run_at(run.at(), &["rev-parse", "HEAD"])).map_err(git_failure)
}

/// The agent a try runs on: the runner its route names, else the node's own agent.
fn routed_agent(
    node: &NodeStart<'_>,
    definition_node: &bongos_workflow_model::definition::Node,
) -> AgentKind {
    node.routed
        .as_ref()
        .and_then(|routed| crate::model_routing::agent_named(&routed.route.runner))
        .unwrap_or_else(|| agent_of(node.definition, definition_node))
}
