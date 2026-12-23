//! One node of a workflow run, run detached: the definition at a commit, a worktree cut at that
//! commit, an item, frozen inputs and the upstream results the caller supplies, through the same
//! node runners a run uses ([`AppRunner`]). It ends in what a `NodeFinished` event holds plus the
//! tip of the node's branch, or in [`DetachedOutcome::Unavailable`] when the node needs something
//! the caller did not give: that is no failure, the caller runs the node some other way.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use bongos_workflow_model::definition::NodeKind as DefinitionKind;
use bongos_workflow_model::inputs::Input;
use bongos_workflow_model::template::{self, Scope};
use bongos_workflow_model::{Definition, EnvEdit, Failure, FailureReason, NodeKey, RunState};
use serde_json::Value;

use crate::dispatch::AppRunner;
use crate::dispatch_program::expand_with;
use crate::lifecycle::definition_copy_dir;
use crate::runtime::{NodeStart, RunBinding, RunFacts, RunSetup, Runner as _};
use crate::task_link::prompt_scope;
use crate::worktrees::{Added, Git, RunWorktree, TaskCheckout, add_worktree, read_git_dir};

/// The run id a detached node runs under.
const RUN: &str = "detached";

/// How long to wait between looks at the running try.
const POLL_PAUSE: Duration = Duration::from_millis(10);

/// How long a detached node may run when the caller gives no deadline.
pub const DEFAULT_DEADLINE: Duration = Duration::from_secs(3600);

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
    /// The run's edits to the node's environment.
    pub env: Vec<EnvEdit>,
    pub facts: RunFacts,
    /// An agent session of an earlier try to resume; a detached node has none to give.
    pub resume_session: Option<String>,
    /// How long to wait for the node in all; `None` is [`DEFAULT_DEADLINE`].
    pub deadline: Option<Duration>,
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
}

/// Reads the definition in `dir` (its `workflow.toml` and the output schemas beside it), as a run
/// reads the definition it starts: for a caller that finds the definition of a detached node.
pub fn read_definition_dir(dir: &Path) -> Result<Definition, String> {
    crate::lifecycle::read_definition(dir)
}

/// The reason the node cannot run detached, from the node itself and what was given.
fn unavailable_for(request: &DetachedNode) -> Option<String> {
    let node = request.definition.node(&request.node)?;
    if request.resume_session.is_some() {
        return Some("the node resumes a session of an earlier try".to_string());
    }
    if node.use_node.is_some() {
        return Some("a built-in node runs through the run's own engine".to_string());
    }
    if node.needs.is_some() {
        return Some("the node waits for a pool".to_string());
    }
    if node.gate.is_some() {
        return Some("the node asks a person".to_string());
    }
    let setup = RunSetup {
        env: request.env.clone(),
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
fn holds_reference(value: &toml::Value) -> bool {
    match value {
        toml::Value::String(text) => text.contains("{{"),
        toml::Value::Array(items) => items.iter().any(holds_reference),
        toml::Value::Table(table) => table.values().any(holds_reference),
        _ => false,
    }
}

const BRACES_REASON: &str =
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
        key: key.clone(),
        result: None,
        failure: Some(Failure::new(reason, Some(key.clone()), detail)),
        cost_usd: 0.0,
        turns: None,
        elapsed_ms: 0,
        session_id: None,
        confinement_refusals: Vec::new(),
        branch_tip: None,
        worktree: PathBuf::new(),
    })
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
    if let Some(reason) = unavailable_for(&request) {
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

    let binding = RunBinding {
        workflow: definition.name.clone(),
        task_id: RUN.to_string(),
        task_dir: run_dir.join("task"),
        run_dir: run_dir.join("run"),
        attempt_dir,
        worktree: tree,
        checkout: TaskCheckout {
            slug: RUN.to_string(),
            worktree: None,
            branch: None,
        },
        inputs: request.inputs.clone(),
        setup: RunSetup {
            env: request.env.clone(),
            facts: request.facts,
            // A detached node has no task on this machine: its agent's context names none (an
            // empty goal), rather than failing to read a `task.toml` that is not there.
            task_source: Some(crate::runtime::TaskSource {
                task_toml: run_dir.join("task").join("task.toml"),
                file: bongos_work_model::TaskFile::new("", bongos_work_model::Kind::Other),
                parent_goal: None,
            }),
            ..RunSetup::default()
        },
    };
    let state = RunState::default();
    let started_at = Instant::now();
    let deadline = request.deadline.unwrap_or(DEFAULT_DEADLINE);
    let started = runner.start_node(NodeStart {
        run: RUN,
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
        frozen: None,
    });
    if let Err(failure) = &started {
        // Nothing started (no interpreter or sandbox): the caller runs the node some other way.
        let reason = failure.detail.clone();
        discard(&request, &binding.worktree.path);
        return DetachedOutcome::Unavailable { reason };
    }
    let finish = match started {
        Err(failure) => Err(failure),
        Ok(_) => loop {
            if started_at.elapsed() >= deadline {
                runner.stop(&[(RUN.to_string(), key.clone())]);
                break Err(Failure::new(
                    FailureReason::TimeCapHit,
                    Some(key.clone()),
                    format!("the node did not end within {} seconds", deadline.as_secs()),
                ));
            }
            let finishes = runner.poll();
            if let Some(finish) = finishes.into_iter().find(|finish| finish.key == key) {
                break Ok(finish);
            }
            std::thread::sleep(POLL_PAUSE);
        },
    };
    let tip = futures::executor::block_on(request.git.run(
        &request.repository,
        &[
            "rev-parse",
            "--verify",
            &format!("refs/heads/{}^{{commit}}", request.branch),
        ],
    ))
    .ok();
    let mut done = DetachedFinish {
        key: key.clone(),
        result: None,
        failure: None,
        cost_usd: 0.0,
        turns: None,
        elapsed_ms: 0,
        session_id: None,
        confinement_refusals: Vec::new(),
        branch_tip: tip,
        worktree: path,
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

#[cfg(test)]
#[path = "detached_tests.rs"]
mod tests;
