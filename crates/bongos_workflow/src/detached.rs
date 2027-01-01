//! One node of a workflow run, run detached: the definition at a commit, a worktree cut at that
//! commit, an item, frozen inputs and the upstream results the caller supplies, through the same
//! node runners a run uses ([`AppRunner`]). It ends in what a `NodeFinished` event holds plus the
//! tip of the node's branch, or in [`DetachedOutcome::Unavailable`] when the node needs something
//! the caller did not give: that is no failure, the caller runs the node some other way.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bongos_workflow_model::definition::{Node, NodeKind as DefinitionKind};
use bongos_workflow_model::inputs::Input;
use bongos_workflow_model::state_doc::FrozenBranch;
use bongos_workflow_model::template::{self, Scope};
use bongos_workflow_model::{Definition, EnvEdit, Failure, FailureReason, NodeKey, RunState};
use serde_json::Value;

use crate::builtin_nodes::{DetachedBuiltinJob, DetachedBuiltinOutcome};
use crate::dispatch::AppRunner;
use crate::dispatch_program::expand_with;
use crate::gate_policy::GateFacts;
use crate::lifecycle::definition_copy_dir;
use crate::runtime::{NodeStart, RunBinding, RunFacts, RunSetup, Runner as _};
use crate::task_link::prompt_scope;
use crate::token_policy::{NodeEdits, TokenGrants, TokenRefusal};
use crate::worktrees::{Added, Git, RunWorktree, TaskCheckout, add_worktree, read_git_dir};

/// The run id a detached node runs under.
const RUN: &str = "detached";

/// How long to wait between looks at the running try.
const POLL_PAUSE: Duration = Duration::from_millis(10);

/// How long a detached node may run when the caller gives no deadline.
pub const DEFAULT_DEADLINE: Duration = Duration::from_secs(3600);

/// How long past the node's own `max_minutes` a detached node is waited for, so its own time cap
/// ends it first and the deadline is only a backstop.
pub const DEADLINE_GRACE: Duration = Duration::from_secs(120);

/// The time a detached node is waited on with; `None` in a [`DetachedNode`] is the system clock.
pub trait DetachedClock: Send + Sync {
    fn now(&self) -> Instant;
    /// Waits `pause` before the next look.
    fn pause(&self, pause: Duration);
}

/// The system clock: `Instant::now` and a thread sleep.
pub struct SystemClock;

impl DetachedClock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn pause(&self, pause: Duration) {
        std::thread::sleep(pause);
    }
}

/// Looks at `poll` every [`POLL_PAUSE`] on `clock` until it gives a value, or `None` once
/// `deadline` has passed since the call. The detached node and a host's wait both poll with it.
pub fn poll_until<T>(
    clock: &dyn DetachedClock,
    deadline: Duration,
    mut poll: impl FnMut() -> Option<T>,
) -> Option<T> {
    let started_at = clock.now();
    loop {
        if clock.now().saturating_duration_since(started_at) >= deadline {
            return None;
        }
        if let Some(value) = poll() {
            return Some(value);
        }
        clock.pause(POLL_PAUSE);
    }
}

/// Runs a detached built-in for a branch thread. Blocking: it returns once the built-in's try
/// ended. Never call it on the main thread: the host side blocks the calling thread on a oneshot
/// while the main thread runs the built-in's task, so a call there deadlocks.
///
/// The host enforces the job's `deadline`: the detached node does not poll a host's run, so a
/// host that ignores it blocks the branch thread for as long as the built-in runs.
pub trait DetachedHost: Send + Sync {
    /// Whether a detached built-in is registered for program nodes with `use = program`.
    fn serves(&self, program: &str) -> bool;
    /// Runs `job` through the detached built-in registered for `program`, blocking until it ends.
    fn run(&self, program: &str, job: DetachedBuiltinJob) -> DetachedBuiltinOutcome;
}

/// How long a detached run of `node` is waited for: its own `max_minutes` and
/// [`DEADLINE_GRACE`], else `given`, else [`DEFAULT_DEADLINE`].
pub fn deadline_for(node: &Node, given: Option<Duration>) -> Duration {
    node.settings
        .max_minutes
        .map(|minutes| Duration::from_secs(u64::from(minutes) * 60) + DEADLINE_GRACE)
        .or(given)
        .unwrap_or(DEFAULT_DEADLINE)
}

/// What a detached node is run with.
pub struct DetachedNode {
    /// The git that makes the worktree; ignores the user's configuration when the caller says so.
    pub git: Git,
    /// A repository (its directory or any worktree of it) that holds `commit`.
    pub repository: PathBuf,
    /// The commit the worktree is cut at: the tree holds exactly its files.
    pub commit: String,
    /// The new branch the worktree is on, and where the node's commit lands.
    pub branch: String,
    /// An empty directory outside the repository for the worktree, the records and the scratch.
    pub work_dir: PathBuf,
    pub definition: Definition,
    /// The directory of the definition's files (scripts, prompts) in the tree at `commit`, relative
    /// to the tree's root.
    pub definition_dir: PathBuf,
    pub node: String,
    pub pass: u32,
    /// The text `{{item}}` stands for.
    pub item: Option<String>,
    /// The run's inputs as the caller froze them.
    pub inputs: Vec<Input>,
    /// The results of the nodes this one reads, by the key they finished under.
    pub upstream: BTreeMap<NodeKey, Value>,
    /// The run's edits to the node's environment, before [`crate::token_policy::node_edits`]
    /// leaves them one token of each repository; the caller's copy is never changed.
    pub env: Vec<EnvEdit>,
    pub facts: RunFacts,
    /// What the run's gates and grants are matched on; `None` when the caller has no run record,
    /// and then the node holds only its repositories' default tokens.
    pub gate: Option<GateFacts>,
    /// The token grants as the caller read them for this node; off while
    /// `workflows.scoped_tokens` is off, and then `env` is used as given.
    pub token_grants: TokenGrants,
    /// An agent session of an earlier try to resume; a detached node has none to give.
    pub resume_session: Option<String>,
    /// How long to wait for the node in all when it sets no `max_minutes` ([`deadline_for`]);
    /// `None` is [`DEFAULT_DEADLINE`].
    pub deadline: Option<Duration>,
    /// What runs a `use` node's detached built-in; with none a `use` node is unavailable.
    pub host: Option<Arc<dyn DetachedHost>>,
    /// The id of the run's task, when it has one.
    pub task: Option<String>,
    /// The hosted repository the branch works on (`owner/name`), when known.
    pub repo: Option<String>,
    /// The branch the work lands on, when known.
    pub base_branch: Option<String>,
    /// The run's identity and enclosing results, for a branch of a spread fan-out: a program
    /// node's state document is built from it, and its time cap names the branch.
    pub frozen: Option<FrozenBranch>,
    /// What the detached built-in froze for the branch before it was placed.
    pub builtin_frozen: Option<String>,
    /// The clock the node is waited on with; `None` is the system clock.
    pub clock: Option<Arc<dyn DetachedClock>>,
}

/// What a detached node did.
#[derive(Debug, Clone, PartialEq)]
pub enum DetachedOutcome {
    Finished(DetachedFinish),
    /// The node needs what it was not given; nothing ran, and its worktree is gone.
    Unavailable {
        reason: String,
    },
}

/// The fields of a `NodeFinished` event, and the tip of the branch after the node.
#[derive(Debug, Clone, PartialEq)]
pub struct DetachedFinish {
    pub key: NodeKey,
    /// Exactly one of `result` and `failure` is set.
    pub result: Option<Value>,
    pub failure: Option<Failure>,
    pub cost_usd: f64,
    pub turns: Option<u32>,
    pub elapsed_ms: u64,
    pub session_id: Option<String>,
    pub confinement_refusals: Vec<String>,
    /// The commit the branch is at after the node; `None` when git could not say.
    pub branch_tip: Option<String>,
    /// The worktree the node ran in.
    pub worktree: PathBuf,
    /// The work a detached built-in left for the run's side to adopt.
    pub bundle: Option<String>,
}

/// Reads the definition in `dir` (its `workflow.toml` and the output schemas beside it), as a run
/// reads the definition it starts: for a caller that finds the definition of a detached node.
pub fn read_definition_dir(dir: &Path) -> Result<Definition, String> {
    crate::lifecycle::read_definition(dir)
}

/// [`crate::token_policy::node_edits`] of the request's node over its own copy of the edits: the
/// grants and facts the caller gave, the workflow's and the node's `token` as the statements, the
/// declared repositories read from `wiring` (the runner's) when the grants were not.
fn node_tokens(
    request: &DetachedNode,
    wiring: &crate::extensions::EngineWiring,
) -> Result<NodeEdits, TokenRefusal> {
    let (declared, declared_names, named_tokens) = match request.token_grants {
        TokenGrants::Unread(_) => (
            wiring.declared(),
            wiring.declared_names(),
            wiring.declared_with_named_tokens(),
        ),
        _ => (Vec::new(), Vec::new(), Vec::new()),
    };
    crate::token_policy::node_edits(
        request.env.clone(),
        &declared,
        &declared_names,
        &named_tokens,
        &request.token_grants,
        request.gate.as_ref(),
        request
            .definition
            .token
            .as_ref()
            .map(|token| token.value.as_str()),
        request
            .definition
            .node(&request.node)
            .and_then(|node| node.token.as_ref())
            .map(|token| token.value.as_str()),
    )
}

/// The reason the node cannot run detached, from the node itself, what was given and `env` (the
/// node's edits as [`node_tokens`] left them).
fn unavailable_for(request: &DetachedNode, env: &[EnvEdit]) -> Option<String> {
    let node = request.definition.node(&request.node)?;
    if request.resume_session.is_some() {
        return Some("the node resumes a session of an earlier try".to_string());
    }
    if let Some(program) = &node.use_node {
        match &request.host {
            None => return Some("a built-in node runs through the run's own engine".to_string()),
            Some(host) if !host.serves(&program.value) => {
                return Some(format!(
                    "no built-in '{}' is registered to run detached",
                    program.value
                ));
            }
            Some(_) => {}
        }
    }
    if node.needs.is_some() {
        return Some("the node waits for a pool".to_string());
    }
    if node.gate.is_some() {
        return Some("the node asks a person".to_string());
    }
    let setup = RunSetup {
        env: env.to_vec(),
        ..RunSetup::default()
    };
    setup.refused_env()
}

/// The names a template of the node may use, from what the caller gave.
fn scope_of(request: &DetachedNode) -> Scope {
    let mut scope = prompt_scope(&request.inputs);
    for (key, result) in &request.upstream {
        let Some(fields) = result.as_object() else {
            continue;
        };
        for (field, value) in fields {
            let text = match value {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            scope.set(format!("nodes.{}.{field}", key.node), text);
        }
    }
    if let Some(item) = &request.item {
        scope.set("item", item.clone());
    }
    scope
}

/// Whether a rendered value holds `{{`: the node runners render a value again, so a value that
/// brings its own `{{name}}` would be read as a template there.
pub(crate) fn holds_reference(value: &toml::Value) -> bool {
    match value {
        toml::Value::String(text) => text.contains("{{"),
        toml::Value::Array(items) => items.iter().any(holds_reference),
        toml::Value::Table(table) => table.values().any(holds_reference),
        _ => false,
    }
}

pub(crate) const BRACES_REASON: &str =
    "a value given to the node holds '{{', which the node would read as a template";

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let target = to.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else if file_type.is_file() {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

fn failed(key: &NodeKey, reason: FailureReason, detail: String) -> DetachedOutcome {
    DetachedOutcome::Finished(DetachedFinish {
        failure: Some(Failure::new(reason, Some(key.clone()), detail)),
        ..unstarted(key)
    })
}

/// The finish of `key`'s node that never started, before its failure is set.
fn unstarted(key: &NodeKey) -> DetachedFinish {
    DetachedFinish {
        key: key.clone(),
        result: None,
        failure: None,
        cost_usd: 0.0,
        turns: None,
        elapsed_ms: 0,
        session_id: None,
        confinement_refusals: Vec::new(),
        branch_tip: None,
        worktree: PathBuf::new(),
        bundle: None,
    }
}

/// Takes the worktree and its branch away again, for a node that did not run.
fn discard(request: &DetachedNode, path: &Path) {
    let remove = futures::executor::block_on(request.git.run(
        &request.repository,
        &[
            "worktree",
            "remove",
            "--force",
            "--end-of-options",
            &path.to_string_lossy(),
        ],
    ));
    // The branch goes even when the worktree would not; a stale registration is pruned.
    if remove.is_err() {
        futures::executor::block_on(request.git.run(&request.repository, &["worktree", "prune"]))
            .ok();
    }
    futures::executor::block_on(request.git.run(
        &request.repository,
        &["branch", "-D", "--end-of-options", &request.branch],
    ))
    .ok();
}

/// Runs the node through `runner`, blocking until it ends. The worktree and branch stay for a node
/// that ran, so the caller can push the branch; they are removed for one that is unavailable.
pub fn run_detached(runner: &mut AppRunner, request: DetachedNode) -> DetachedOutcome {
    let key = NodeKey::new(request.node.clone(), request.pass);
    if request.definition.node(&request.node).is_none() {
        return failed(
            &key,
            FailureReason::NodeOutputInvalid,
            format!("the definition has no node '{}'", request.node),
        );
    }
    // The node's edits hold one token of each repository, from here on the only copy it uses; a
    // node asking for a token not held fails before anything starts.
    let env = match node_tokens(&request, runner.wiring()) {
        Ok(tokens) => tokens.edits,
        Err(refusal) => {
            return DetachedOutcome::Finished(DetachedFinish {
                failure: Some(refusal.failure(&key)),
                ..unstarted(&key)
            });
        }
    };
    if let Some(reason) = unavailable_for(&request, &env) {
        return DetachedOutcome::Unavailable { reason };
    }
    let scope = scope_of(&request);
    let mut definition = request.definition.clone();
    let node = definition
        .nodes
        .iter_mut()
        .find(|node| node.name == request.node)
        .expect("the node was found above");
    match expand_with(&node.with, &scope, true) {
        Ok(with) => {
            if with.values().any(holds_reference) {
                return DetachedOutcome::Unavailable {
                    reason: BRACES_REASON.to_string(),
                };
            }
            node.with = with;
        }
        Err(reason) => return DetachedOutcome::Unavailable { reason },
    }
    let is_agent = node.kind.value == DefinitionKind::Agent;
    let prompt = node.prompt.as_ref().map(|prompt| prompt.value.clone());
    let program = node.program().map(str::to_string);
    let with = node.with.clone();
    let deadline = deadline_for(node, request.deadline);
    let clock: Arc<dyn DetachedClock> = request.clock.clone().unwrap_or(Arc::new(SystemClock));

    let run_dir = request.work_dir.clone();
    let path = run_dir.join("tree");
    let setup_failure = |detail: String| {
        failed(
            &key,
            FailureReason::WorktreeUnavailable,
            format!("{}: {detail}", request.repository.display()),
        )
    };
    if let Err(error) = futures::executor::block_on(add_worktree(
        &request.git,
        Added::From(&request.repository),
        &run_dir,
        &path,
        &request.branch,
        &request.commit,
    )) {
        return setup_failure(error.to_string());
    }
    let git_dir = match futures::executor::block_on(read_git_dir(&request.git, &path)) {
        Ok(git_dir) => git_dir,
        Err(error) => {
            discard(&request, &path);
            return setup_failure(error.to_string());
        }
    };
    let tree = RunWorktree {
        run_dir: run_dir.clone(),
        path: path.clone(),
        branch: request.branch.clone(),
        git_dir,
    };

    let attempt_dir = run_dir.join("attempt");
    let copy = definition_copy_dir(&attempt_dir, 0);
    if let Err(error) = copy_dir(&path.join(&request.definition_dir), &copy) {
        discard(&request, &path);
        return setup_failure(format!("the definition's files at the commit: {error}"));
    }
    if let (true, Some(prompt)) = (is_agent, prompt) {
        let file = copy.join(&prompt);
        let rendered = fs::read_to_string(&file)
            .map_err(|error| error.to_string())
            .map(|text| template::render(&text, &scope));
        match rendered {
            Ok(Ok(text)) => {
                if text.contains("{{") {
                    discard(&request, &path);
                    return DetachedOutcome::Unavailable {
                        reason: BRACES_REASON.to_string(),
                    };
                }
                // The copy keeps the mode of its source, and a materialized project layer's files
                // are read-only: the rendered prompt replaces the copy rather than writing into it.
                if let Err(error) = fs::remove_file(&file).and_then(|()| fs::write(&file, text)) {
                    discard(&request, &path);
                    return setup_failure(error.to_string());
                }
            }
            Ok(Err(error)) => {
                discard(&request, &path);
                return DetachedOutcome::Unavailable {
                    reason: error.to_string(),
                };
            }
            Err(error) => {
                discard(&request, &path);
                return setup_failure(error);
            }
        }
    }

    if let (Some(program), Some(host)) = (&program, &request.host) {
        return run_through_host(
            &request,
            host.as_ref(),
            program,
            &key,
            with,
            path,
            deadline,
            clock.as_ref(),
            env,
        );
    }

    // A branch of a spread fan-out runs under its run's identity, so its document and its records
    // name the run, task and branches it was frozen with.
    let frozen = request.frozen.as_ref();
    let run_id = frozen.map_or(RUN, |frozen| frozen.run.as_str());
    let task_id = frozen
        .map(|frozen| frozen.task_id.clone())
        .filter(|task| !task.is_empty())
        .unwrap_or_else(|| RUN.to_string());
    let binding = RunBinding {
        workflow: frozen.map_or_else(|| definition.name.clone(), |frozen| frozen.workflow.clone()),
        task_id: task_id.clone(),
        task_dir: run_dir.join("task"),
        run_dir: run_dir.join("run"),
        attempt_dir,
        worktree: tree,
        checkout: TaskCheckout {
            slug: task_id,
            worktree: None,
            branch: frozen
                .map(|frozen| frozen.branch.clone())
                .filter(|branch| !branch.is_empty()),
        },
        inputs: request.inputs.clone(),
        setup: RunSetup {
            env,
            facts: request.facts,
            gate: request.gate.clone(),
            token_grants: request.token_grants.clone(),
            // A detached node has no task on this machine: its agent's context names none (an
            // empty goal), rather than failing to read a `task.toml` that is not there.
            task_source: Some(crate::runtime::TaskSource {
                task_toml: run_dir.join("task").join("task.toml"),
                file: bongos_work_model::TaskFile::new("", bongos_work_model::Kind::Other),
                parent_goal: None,
            }),
            detached: true,
            ..RunSetup::default()
        },
    };
    let state = RunState::default();
    let started_at = clock.now();
    let started = runner.start_node(NodeStart {
        run: run_id,
        definition: &definition,
        key: &key,
        try_number: 1,
        state: &state,
        budget_left_usd: None,
        binding: Some(&binding),
        grant: None,
        resume: None,
        reply: None,
        routed: None,
        frozen,
    });
    if let Err(failure) = &started {
        // Nothing started (no interpreter or sandbox): the caller runs the node some other way.
        let reason = failure.detail.clone();
        discard(&request, &binding.worktree.path);
        return DetachedOutcome::Unavailable { reason };
    }
    let finish = match started {
        Err(failure) => Err(failure),
        Ok(_) => {
            let finished = poll_until(clock.as_ref(), deadline, || {
                runner.poll().into_iter().find(|finish| finish.key == key)
            });
            finished.ok_or_else(|| {
                runner.stop(&[(run_id.to_string(), key.clone())]);
                Failure::new(
                    FailureReason::TimeCapHit,
                    Some(key.clone()),
                    format!("the node did not end within {} seconds", deadline.as_secs()),
                )
            })
        }
    };
    let elapsed = clock.now().saturating_duration_since(started_at);
    let mut done = DetachedFinish {
        key: key.clone(),
        result: None,
        failure: None,
        cost_usd: 0.0,
        turns: None,
        elapsed_ms: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
        session_id: None,
        confinement_refusals: Vec::new(),
        branch_tip: branch_tip(&request),
        worktree: path,
        bundle: None,
    };
    match finish {
        Ok(finish) => {
            match finish.outcome {
                Ok(result) => done.result = Some(result),
                Err(failure) => done.failure = Some(failure),
            }
            done.cost_usd = finish.cost_usd;
            done.turns = finish.turns;
            done.elapsed_ms = finish.elapsed_ms;
            done.session_id = finish.session_id;
            done.confinement_refusals = finish.confinement_refusals;
        }
        Err(failure) => done.failure = Some(failure),
    }
    DetachedOutcome::Finished(done)
}

/// The commit the node's branch is at; `None` when git could not say.
fn branch_tip(request: &DetachedNode) -> Option<String> {
    futures::executor::block_on(request.git.run(
        &request.repository,
        &[
            "rev-parse",
            "--verify",
            &format!("refs/heads/{}^{{commit}}", request.branch),
        ],
    ))
    .ok()
}

/// Runs the `use` node of `request` through its detached built-in on `host`, in the worktree at
/// `tree`, blocking until it ends, with `env` (the node's edits holding its one token).
fn run_through_host(
    request: &DetachedNode,
    host: &dyn DetachedHost,
    program: &str,
    key: &NodeKey,
    with: toml::Table,
    tree: PathBuf,
    deadline: Duration,
    clock: &dyn DetachedClock,
    env: Vec<EnvEdit>,
) -> DetachedOutcome {
    let scratch = request.work_dir.join("scratch");
    if let Err(error) = fs::create_dir_all(&scratch) {
        discard(request, &tree);
        return failed(
            key,
            FailureReason::WorktreeUnavailable,
            format!("{}: {error}", scratch.display()),
        );
    }
    let started_at = clock.now();
    let job = DetachedBuiltinJob {
        node: request.node.clone(),
        label: request
            .frozen
            .as_ref()
            .map_or_else(|| request.node.clone(), |frozen| frozen.label.clone()),
        item: request.item.clone(),
        with,
        tree: tree.clone(),
        scratch,
        run: request.frozen.as_ref().map(|frozen| frozen.run.clone()),
        task: request.task.clone(),
        repo: request.repo.clone(),
        base_branch: request.base_branch.clone(),
        project: None,
        code_repository: request.repository.clone(),
        frozen: request.builtin_frozen.clone(),
        deadline,
        max_minutes: request
            .definition
            .nodes
            .iter()
            .find(|node| node.name == request.node)
            .and_then(|node| node.settings.max_minutes),
        env,
    };
    let outcome = host.run(program, job);
    let elapsed = clock.now().saturating_duration_since(started_at);
    let failure = match (&outcome.result, outcome.failure) {
        (_, Some(failure)) => Some(failure),
        (Some(_), None) => None,
        (None, None) => Some(Failure::new(
            FailureReason::ProgramResultInvalid,
            Some(key.clone()),
            format!("the built-in '{program}' ended with neither a result nor a failure"),
        )),
    };
    DetachedOutcome::Finished(DetachedFinish {
        key: key.clone(),
        result: if failure.is_some() {
            None
        } else {
            outcome.result
        },
        failure,
        cost_usd: 0.0,
        turns: None,
        elapsed_ms: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
        session_id: None,
        confinement_refusals: Vec::new(),
        branch_tip: branch_tip(request),
        worktree: tree,
        bundle: outcome.bundle,
    })
}

#[cfg(test)]
#[path = "detached_tests.rs"]
mod tests;
