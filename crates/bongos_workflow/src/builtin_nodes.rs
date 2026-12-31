//! Built-in program nodes another crate supplies: a program node whose `use` names a registered
//! [`BuiltinNode`] is started, polled and stopped through it instead of through the [`Runner`]
//! (crate::runtime::Runner), so it launches no command, agent or interpreter of its own.
//!
//! A built-in has no process of its own: its key is recorded with pid 0, which the orphan kill at
//! load leaves alone ([`crate::process::kill_orphans`] treats it as unknown). Whatever processes it
//! runs, it stops itself, and it cleans up after a crash in [`BuiltinNode::recover`], which the
//! runtime calls at load for each of its keys a crash or a quit interrupted.
//!
//! The registry is shared: the global one is handed to the engine's runtime when the engine is
//! created, and a node registered later is seen by that runtime too. With nothing registered for a
//! `use`, its nodes go to the runner as before.

use std::collections::BTreeMap;
use std::sync::Arc;

use bongos_registry::Registry;
use bongos_workflow_model::definition::NodeKind;
use bongos_workflow_model::unsandboxed::{Mode, Permit};
use bongos_workflow_model::{Definition, Event, Failure, NodeKey, RunState};
use gpui::App;

use crate::extensions::EngineExtensions;
use crate::runtime::{Finish, RunBinding, RunFacts};

/// What a built-in is told when one of its keys starts.
#[derive(Debug, Clone)]
pub struct BuiltinStart<'a> {
    pub run: &'a str,
    pub definition: &'a Definition,
    /// The run's state before the start: the earlier results its parameters may name.
    pub state: &'a RunState,
    pub key: &'a NodeKey,
    pub try_number: u32,
    /// The run's binding, when the lifecycle bound it: its task worktree and branches.
    pub binding: Option<&'a RunBinding>,
    pub facts: RunFacts,
    /// The run's word on running a program without the OS sandbox, as a program node gets it
    /// ([`crate::runner_program::ProgramNode::permit`]); `Refuse` for a run with no binding.
    pub permit: Permit,
    /// The effective `workflows.programs.unsandboxed` mode. The `wait` built-in decides with both.
    pub mode: Mode,
    /// Whether the run's project has unattended approvals switched on: nobody answers a question
    /// for its runs, so a built-in that would ask a person fails instead. `false` when nothing
    /// is set.
    pub unattended_approvals: bool,
}

impl BuiltinStart<'_> {
    /// The scratch directory of this try, as a program node gets it; `None` for a run with no
    /// binding.
    pub fn scratch(&self) -> Option<std::path::PathBuf> {
        self.binding
            .map(|binding| crate::dispatch_program::scratch_dir(binding, self.key, self.try_number))
    }
}

/// `node_with` rendered strictly as a detached node's is: `{{inputs.<name>}}` from the run's
/// inputs (none without a binding), `{{nodes.<node>.<field>}}` from the earlier results, and
/// `{{item}}` when `item` is given. A rendered value that still holds `{{` is refused.
pub fn render_builtin_with(
    start: &BuiltinStart<'_>,
    node_with: &toml::Table,
    item: Option<&str>,
) -> Result<toml::Table, String> {
    let inputs = start.binding.map_or(&[][..], |binding| &binding.inputs[..]);
    let mut scope = crate::task_link::prompt_scope(inputs);
    crate::dispatch_agent::add_results(
        &mut scope,
        start.state,
        start.binding.map(|binding| binding.attempt_dir.as_path()),
    );
    if let Some(item) = item {
        scope.set("item", item.to_string());
    }
    let with = crate::dispatch_program::expand_with(node_with, &scope, true)?;
    if with.values().any(crate::detached::holds_reference) {
        return Err(crate::detached::BRACES_REASON.to_string());
    }
    Ok(with)
}

/// A program node the app supplies in code. Its methods are called with the runtime locked, so
/// none may wait or lock the workflow engine: each hands the work on and returns.
pub trait BuiltinNode: Send + Sync + 'static {
    /// The question a person must approve before this try of `start.key` starts, `None` to start
    /// it at once. The runtime opens a start gate with exactly this text and starts the key only
    /// once a person approved that text and the key has not started since; a changed text asks
    /// again, and every new try asks again.
    fn start_gate(&self, _start: &BuiltinStart<'_>) -> Option<String> {
        None
    }

    /// Whether the start gate this built-in opened on `start.key` no longer needs a person: what
    /// made it ask has changed (a channel was allowed since), so the key may start without an
    /// answer. Only a positive answer lifts the gate; the default never does.
    fn start_gate_lifted(&self, _start: &BuiltinStart<'_>) -> bool {
        false
    }

    /// Starts a try of `start.key`, or says why it cannot start (the try then fails with it).
    fn start(&self, start: BuiltinStart<'_>) -> Result<(), Failure>;

    /// The tries that ended since the last call. A stopped try is never reported.
    fn poll(&self) -> Vec<Finish>;

    /// Stops the tries of these keys, as `(run, key)`. From this call on, none of them is
    /// reported by [`BuiltinNode::poll`].
    fn stop(&self, tries: &[(String, NodeKey)]);

    /// The events the built-in recorded for its runs since the last call, as `(run, event)` in
    /// order, each appended to its run's log. A try records its events before its finish, and they
    /// are kept even when the try was stopped meanwhile: what they record already happened.
    fn take_events(&self) -> Vec<(String, Event)> {
        Vec::new()
    }

    /// After a relaunch: these keys of `run` were started by an earlier process and never
    /// finished. Stops whatever that process left running for them; their next try resumes.
    fn recover(&self, _run: &str, _keys: &[NodeKey]) {}
}

/// The registered built-ins, by the `use` name of their program nodes: a shared handle on
/// [`EngineExtensions::builtin_nodes`], so a clone is read off the main thread, where no `App` is
/// at hand, and sees a later registration. `default()` is a handle on a registry of its own.
#[derive(Clone, Default)]
pub struct BuiltinNodes(Arc<Registry<dyn BuiltinNode>>);

impl std::fmt::Debug for BuiltinNodes {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_list().entries(self.names()).finish()
    }
}

impl BuiltinNodes {
    /// Registers `node` for program nodes with `use = name` in the global registry; one
    /// registered again under the same name is replaced.
    pub fn register(name: impl Into<String>, node: Arc<dyn BuiltinNode>, cx: &mut App) {
        Self::global(cx).insert(name, node);
    }

    /// The global registry (shared: a later registration is seen through it).
    pub fn global(cx: &mut App) -> Self {
        EngineExtensions::update(cx, |extensions| Self(extensions.builtin_nodes.clone()))
    }

    pub fn insert(&self, name: impl Into<String>, node: Arc<dyn BuiltinNode>) {
        self.0.insert(Arc::<str>::from(name.into()), node);
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn BuiltinNode>> {
        self.0.get(name)
    }

    /// The built-in that runs `key` of `definition`: a program node whose `use` is registered.
    pub fn for_key(&self, definition: &Definition, key: &NodeKey) -> Option<Arc<dyn BuiltinNode>> {
        let node = definition.node(&key.node)?;
        if node.kind.value != NodeKind::Program {
            return None;
        }
        self.get(&node.use_node.as_ref()?.value)
    }

    /// Every registered built-in, in name order.
    pub fn all(&self) -> Vec<Arc<dyn BuiltinNode>> {
        let mut names = self.names();
        names.sort();
        names
            .into_iter()
            .filter_map(|name| self.0.get(&name))
            .collect()
    }

    fn names(&self) -> Vec<Arc<str>> {
        self.0.names()
    }
}

/// One try of a built-in program node run detached, as a branch of a spread fan-out that runs
/// elsewhere: everything the built-in reads instead of the run's state.
#[derive(Clone)]
pub struct DetachedBuiltinJob {
    pub node: String,
    /// The branch in words (`branch 3 of 'shard'`), else the node's name.
    pub label: String,
    /// The text `{{item}}` stands for.
    pub item: Option<String>,
    /// The node's `with`, rendered for the branch.
    pub with: toml::Table,
    /// The linked worktree cut for the branch (the work directory's `tree`), never the work
    /// directory itself.
    pub tree: std::path::PathBuf,
    /// A directory of the work directory the built-in may write freely.
    pub scratch: std::path::PathBuf,
    /// The id of the run the branch belongs to, when the request names it.
    pub run: Option<String>,
    /// The id of the run's task, when it has one.
    pub task: Option<String>,
    /// The hosted repository the branch works on (`owner/name`), when known.
    pub repo: Option<String>,
    /// The branch the work lands on, when known.
    pub base_branch: Option<String>,
    /// The project repository, when the host has it open.
    pub project: Option<bongos_project_repo::ProjectRepo>,
    /// The repository the tree is a worktree of.
    pub code_repository: std::path::PathBuf,
    /// What [`DetachedBuiltin::freeze`] froze for the branch before it was placed.
    pub frozen: Option<String>,
    /// How long the try may take in all.
    pub deadline: std::time::Duration,
    /// The node's own `max_minutes`, when it sets one; else `deadline` is the caller's default.
    pub max_minutes: Option<u32>,
    /// The run's edits to the node's environment: what a process the built-in starts gets over
    /// the passed variables alone ([`DetachedBuiltinJob::process_env`]), as a program node does.
    pub env: Vec<bongos_workflow_model::EnvEdit>,
}

impl DetachedBuiltinJob {
    /// The complete environment of a process the built-in starts, from `base` (the app's own):
    /// only its [`crate::runner_claude::PASSED_ENV`] variables, with [`Self::env`] applied, so no
    /// other variable of the job's own environment (its tokens, its credentials) reaches it.
    pub fn process_env(
        &self,
        base: impl IntoIterator<Item = (String, String)>,
    ) -> Vec<(String, String)> {
        let mut env: BTreeMap<String, String> = base
            .into_iter()
            .filter(|(name, _)| crate::runner_claude::PASSED_ENV.contains(&name.as_str()))
            .collect();
        crate::runner_claude::apply_env_edits(&mut env, &self.env);
        env.into_iter().collect()
    }
}

/// What a detached try of a built-in ended in: exactly one of `result` and `failure`, and the
/// work it left for the run's side to take in ([`DetachedBuiltin::adopt`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DetachedBuiltinOutcome {
    pub result: Option<serde_json::Value>,
    pub failure: Option<Failure>,
    pub bundle: Option<String>,
}

/// What a detached built-in is run for: the run, and its task when it has one (a project run has
/// none).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeSubject {
    pub run: crate::lifecycle::RunId,
    pub task: Option<String>,
}

/// A built-in program node that also runs as a detached branch.
pub trait DetachedBuiltin: Send + Sync + 'static {
    /// Runs one detached try of `job`.
    fn run(&self, job: DetachedBuiltinJob, cx: &mut App) -> gpui::Task<DetachedBuiltinOutcome>;

    /// What the branch of `node` of `subject` needs frozen before it is placed (handed back as
    /// [`DetachedBuiltinJob::frozen`]); `None` when nothing, an error when it cannot be placed.
    fn freeze(
        &self,
        subject: &NodeSubject,
        node: &str,
        with: &toml::Table,
        cx: &mut App,
    ) -> Result<Option<String>, String>;

    /// Takes in the work a finished branch of `key` left in `bundle`, before its finish is
    /// recorded; the result is recorded as the key's result, an error fails the key.
    ///
    /// Must be idempotent for a given `bundle`: the adoption is held only in memory, so after a
    /// crash before the key's finish is appended, the placement's news is replayed and the same
    /// bundle is adopted again. A second adoption must give the same result and leave the same
    /// state as the first (it finds the work it already took in, and does not take it twice).
    ///
    /// `subject` is the run the key belongs to and its task (`None` for a project run, or when
    /// the engine does not know it); a bundle that names another task is refused.
    fn adopt(
        &self,
        key: &NodeKey,
        subject: &NodeSubject,
        bundle: &str,
        cx: &mut App,
    ) -> gpui::Task<Result<serde_json::Value, String>>;
}

/// The registered detached built-ins, by the `use` name of their program nodes: a shared handle
/// on [`EngineExtensions::detached_builtins`], read off the main thread like [`BuiltinNodes`].
#[derive(Clone, Default)]
pub struct DetachedBuiltins(Arc<Registry<dyn DetachedBuiltin>>);

impl DetachedBuiltins {
    /// The global registry (shared: a later registration is seen through it).
    pub fn global(cx: &mut App) -> Self {
        EngineExtensions::update(cx, |extensions| Self(extensions.detached_builtins.clone()))
    }

    pub fn insert(&self, name: impl Into<String>, node: Arc<dyn DetachedBuiltin>) {
        self.0.insert(Arc::<str>::from(name.into()), node);
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn DetachedBuiltin>> {
        self.0.get(name)
    }

    /// The `use` names of the registered detached built-ins.
    pub fn names(&self) -> std::collections::BTreeSet<String> {
        self.0.names().iter().map(|name| name.to_string()).collect()
    }
}

impl BuiltinNodes {
    /// Registers `node` to run the program nodes with `use = program` as detached branches, in
    /// the global [`DetachedBuiltins`]; one registered again for the same program is replaced.
    pub fn register_detached(
        program: impl Into<String>,
        node: Arc<dyn DetachedBuiltin>,
        cx: &mut App,
    ) {
        DetachedBuiltins::global(cx).insert(program, node);
    }
}
