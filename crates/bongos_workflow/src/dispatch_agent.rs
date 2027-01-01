//! The agent node kind of the app runner: turns a node start into a [`ClaudeNode`] (caps, rendered
//! prompt, system text, try directory, branch worktree and, while `confinement.agent_steps` is
//! on, what it may write) and hands it to one [`ClaudeRunner`].

use std::fs;
use std::path::Path;

use bongos_work_model::artifacts::{project_session_context, session_context, session_context_of};
use bongos_work_model::new_id;
use bongos_workflow_model::record::TodoRef;
use bongos_workflow_model::template::{Scope, render};
use bongos_workflow_model::{Failure, FailureReason, NodeKey, RunState};

use crate::agent_confinement::AgentJob;
use crate::dispatch::{NodeKind, RunnerSnapshot};
use crate::dispatch_program::{
    host_git, scratch_dir, task_origin_url_configured, task_remote_url, tree_access,
};
use crate::documents_view::ViewPaths;
use crate::lifecycle::{definition_copy_dir, prompt_with_revision, schema_text};
use crate::process::ProcessRecord;
use crate::run_view::try_dir;
use crate::runner_claude::{ClaudeCli, ClaudeNode, ClaudeRunner, NodeCaps, Session};
use crate::runtime::{Finish, NodeStart, RunBinding};
use crate::task_link::{project_system_text, prompt_scope, system_text};
use crate::worktrees::{Git, branch_worktree_path, create_branch};
use bongos_unattended_model::usage::RESUME_PROMPT;
use bongos_workflow_model::OutputSchema;
use bongos_workflow_model::definition::{AgentKind, OutputField, ResultMode};

/// Runs Claude agent nodes through one [`ClaudeRunner`], built from the snapshot's CLI check.
#[derive(Default)]
pub(crate) struct AgentNodes {
    runner: Option<ClaudeRunner>,
    /// Where the launch seam is read from.
    wiring: std::sync::Arc<crate::extensions::EngineWiring>,
}

impl AgentNodes {
    pub(crate) fn with_wiring(wiring: std::sync::Arc<crate::extensions::EngineWiring>) -> Self {
        Self {
            runner: None,
            wiring,
        }
    }

    /// The runner for `cli`; a runner with tries in flight is kept, since dropping it would lose
    /// them, and replaced once it is idle and the CLI changed.
    fn runner_for(&mut self, cli: ClaudeCli, snapshot: &RunnerSnapshot) -> &mut ClaudeRunner {
        let stale = self
            .runner
            .as_ref()
            .is_none_or(|runner| runner.cli() != &cli && runner.in_flight().is_empty());
        if stale {
            self.runner = Some(
                ClaudeRunner::new(cli, snapshot.base_env.clone()).with_wiring(self.wiring.clone()),
            );
        }
        self.runner.get_or_insert_with(|| unreachable!())
    }
}

impl NodeKind for AgentNodes {
    fn start(
        &mut self,
        node: &NodeStart<'_>,
        binding: &RunBinding,
        inputs: &RunnerSnapshot,
    ) -> Result<ProcessRecord, Failure> {
        let key = node.key;
        let fail = |reason, detail: String| Failure::new(reason, Some(key.clone()), detail);
        if let Some(detail) = binding.setup.refused_env() {
            return Err(fail(FailureReason::PolicyUnenforced, detail));
        }
        // Exactly one token of each repository, the one the node's statements choose; a token
        // the run does not hold fails the node before anything starts.
        let tokens =
            crate::token_policy::node_edits_for(binding, node.definition, &key.node, &self.wiring)
                .map_err(|refusal| refusal.failure(key))?;
        let cli = match &inputs.claude {
            Some(Ok(cli)) => cli.clone(),
            Some(Err(failure)) => {
                return Err(Failure::new(
                    failure.reason,
                    Some(key.clone()),
                    failure.detail.clone(),
                ));
            }
            None => {
                return Err(fail(
                    FailureReason::AgentNotInstalledOrLoggedOut,
                    "Claude Code was not checked yet".to_string(),
                ));
            }
        };
        let definition_node = node.definition.node(&key.node).ok_or_else(|| {
            fail(
                FailureReason::NodeOutputInvalid,
                format!("the definition has no node '{}'", key.node),
            )
        })?;
        let mut caps = NodeCaps::resolve(node.definition, definition_node, &inputs.agents);
        if let Some(left) = node.budget_left_usd {
            caps.max_cost_usd = caps.max_cost_usd.min(left.max(0.0));
        }
        // A routed try runs on its tier's model and effort; an empty model is the node's own.
        if let Some(routed) = &node.routed {
            if let Some(model) = routed
                .route
                .model
                .as_deref()
                .filter(|model| !model.is_empty())
            {
                caps.model = model.to_string();
            }
            if !routed.effort_dropped {
                caps.effort = routed
                    .route
                    .effort
                    .clone()
                    .filter(|effort| !effort.is_empty());
            }
        }
        // A try that resumes its session after a usage limit is told only to go on; one whose
        // CLI cannot resume starts a new session with the whole prompt.
        let session = session_for(node.resume.as_deref(), &cli);
        let fenced = node.definition.result == ResultMode::Fenced;
        // One answered (a question, a decision, a stop) is told the answer when it resumes, or
        // gets it under "Answered:" when it starts a new session.
        let mut prompt = match &session {
            Session::Resume(_) => node
                .reply
                .as_ref()
                .map_or_else(|| RESUME_PROMPT.to_string(), |reply| reply.text.clone()),
            Session::New(_) => {
                let prompt = render_node_prompt(node, binding)
                    .map_err(|detail| fail(FailureReason::NodeOutputInvalid, detail))?;
                match &node.reply {
                    Some(reply) => with_answered_under(&prompt, reply.header(), &reply.answered),
                    None => prompt,
                }
            }
        };
        let mut system = system_for(binding)
            .map_err(|detail| fail(FailureReason::WorktreeUnavailable, detail))?;
        // The engine-owned texts and schema fields belong to `unattended_runs.enabled`: with it
        // off nothing of them reaches the agent.
        let texts = inputs.texts_for(node.run);
        let engine_texts = if inputs.prerequisite {
            [
                texts.for_run(binding.setup.facts.unattended),
                texts.prerequisite.as_str(),
            ]
        } else {
            ["", ""]
        };
        for engine_text in engine_texts {
            if !engine_text.trim().is_empty() {
                system = format!("{}\n\n{}\n", system.trim_end(), engine_text.trim_end());
            }
        }
        let worktree = node_worktree(key, binding)
            .map_err(|detail| fail(FailureReason::WorktreeUnavailable, detail))?;
        let schema_text = schema_text(
            &binding.attempt_dir,
            node.state.definition_rev.unwrap_or(0),
            definition_node,
        )
        .map_err(|detail| fail(FailureReason::WorktreeUnavailable, detail))?;
        // Every agent node's schema also offers the engine-owned optional fields.
        let schema = with_engine_fields(
            &schema_text,
            definition_node.schema.fields(),
            inputs.prerequisite,
        )
        .map_err(|detail| fail(FailureReason::NodeOutputInvalid, detail))?;
        let schema_text = schema.document().to_string();
        if fenced && matches!(session, Session::New(_)) {
            prompt = fenced_prompt(&prompt, &schema);
        }
        let try_dir = try_dir(&binding.attempt_dir, key, node.try_number);
        let confinement = if inputs.agent_confinement.agent_steps {
            let (mut host_git, tree_git) = host_git(binding, &worktree)
                .map_err(|detail| fail(FailureReason::WorktreeUnavailable, detail))?;
            host_git.protected = self.wiring.protected();
            Some(AgentJob {
                scratch: scratch_dir(binding, key, node.try_number),
                declared_dirs: binding.setup.writable_dirs(),
                tree_access: tree_access(binding),
                tree_git,
                host_git,
                state_paths: inputs.agent_confinement.claude_state_paths.clone(),
                read_roots: crate::documents_view::run_read_roots(&binding.run_dir),
            })
        } else {
            None
        };
        let policy = crate::tool_policy::step_policy_with(
            node,
            binding,
            &inputs.policy,
            &inputs.extra_policy,
            Some(&cli.command),
        )?;
        let claude_node = ClaudeNode {
            git_credential: crate::repo_access::credential_for(
                &self.wiring.declared(),
                &binding.setup.repositories,
                &tokens.edits,
                &tokens.chosen,
                &|| task_remote_url(&Git::new("git"), binding),
                &|| task_origin_url_configured(&Git::new("git"), binding),
            ),
            caps,
            output: definition_node.output.clone(),
            schema: std::sync::Arc::new(schema),
            schema_text,
            mcp_exclude: inputs.mcp_exclude.clone(),
            mcp_installed: inputs
                .mcp_installed
                .get(&AgentKind::Claude)
                .cloned()
                .unwrap_or_default(),
            prompt,
            system,
            worktree,
            node_result: try_dir.join("node-result.json"),
            try_dir,
            workflow: binding.workflow.clone(),
            project: binding
                .setup
                .project
                .as_ref()
                .map(|source| source.files_dir.clone()),
            outcome_channel: definition_node.outcome_channel.is_some(),
            task_id: binding.task_id.clone(),
            task_dir: binding.task_dir.clone(),
            mcp_scope: node.definition.mcp_scope,
            own_subtree_edits: node.definition.graph_edits.as_ref().is_some_and(|decl| {
                decl.scope.value == bongos_workflow_model::definition::Scope::OwnSubtree
            }),
            session,
            usage_limit_patterns: inputs.usage_limit_patterns.clone(),
            confinement,
            env: tokens.edits,
            fenced,
            policy,
            work_ahead: inputs.work_ahead.get(node.run).cloned(),
        };
        self.runner_for(cli, inputs)
            .start(node.run, key, node.try_number, claude_node)
    }

    fn poll(&mut self) -> Vec<Finish> {
        self.runner
            .as_mut()
            .map(ClaudeRunner::poll)
            .unwrap_or_default()
    }

    fn stop(&mut self, tries: &[(String, NodeKey)]) {
        if let Some(runner) = &mut self.runner {
            runner.stop(tries);
        }
    }
}

/// The schema in `text`, compiled with the declared `fields`; while `prerequisite` (the setting
/// `unattended_runs.enabled` is on) also the engine-owned agent fields, `bongos_prerequisite`
/// among them.
fn with_engine_fields(
    text: &str,
    fields: &[OutputField],
    prerequisite: bool,
) -> Result<OutputSchema, String> {
    let document: serde_json::Value =
        serde_json::from_str(text).map_err(|error| format!("the node's schema file: {error}"))?;
    let schema = OutputSchema::compile(document, fields.to_vec())?;
    if prerequisite {
        schema.with_engine_fields_for(false, true)
    } else {
        Ok(schema)
    }
}

/// The prompt of a `result = "fenced"` node: the prompt, then the schema and the instruction to
/// end with one fenced json block.
pub(crate) fn fenced_prompt(prompt: &str, schema: &OutputSchema) -> String {
    let document =
        serde_json::to_string_pretty(schema.document()).unwrap_or_else(|_| "{}".to_string());
    format!(
        "{}\n\nYour result must be one JSON object that matches this JSON schema:\n\n```json\n{document}\n```\n\nWhen you are done, end with one fenced json block holding the result, and write nothing after it.\n",
        prompt.trim_end()
    )
}

/// `prompt` with a question and its answer appended under "Answered:", for a try that could not
/// resume the session its question was asked in.
#[cfg(test)]
pub(crate) fn with_answered(prompt: &str, answered: &str) -> String {
    with_answered_under(prompt, "Answered:", answered)
}

/// `prompt` with `answered` appended under `header` ("Answered:", or "Prerequisite reached:"
/// for a step whose prerequisite arrived).
pub(crate) fn with_answered_under(prompt: &str, header: &str, answered: &str) -> String {
    format!(
        "{}\n\n{header}\n{}\n",
        prompt.trim_end(),
        answered.trim_end()
    )
}

/// The session a try runs in: the one it resumes when its CLI offers `--resume`, else a new one.
pub(crate) fn session_for(resume: Option<&str>, cli: &ClaudeCli) -> Session {
    match resume {
        Some(id) if cli.has_flag("--resume") => Session::Resume(id.to_string()),
        _ => Session::New(new_id()),
    }
}

/// The node's prompt file rendered over the run's inputs and the results of finished nodes, with
/// the revision comment of its last gate appended.
fn render_node_prompt(node: &NodeStart<'_>, binding: &RunBinding) -> Result<String, String> {
    let definition_node = node
        .definition
        .node(&node.key.node)
        .ok_or_else(|| format!("the definition has no node '{}'", node.key.node))?;
    let file = definition_node
        .prompt
        .as_ref()
        .ok_or_else(|| format!("node '{}' has no prompt file", node.key.node))?;
    let dir = definition_copy_dir(&binding.attempt_dir, node.state.definition_rev.unwrap_or(0));
    let path = dir.join(&file.value);
    let text = fs::read_to_string(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut scope = prompt_scope(&binding.inputs);
    add_results(&mut scope, node.state, Some(&binding.attempt_dir));
    add_item(&mut scope, node);
    crate::documents_view::add_run_view_to_scope(&mut scope, &binding.run_dir);
    let base = render(&text, &scope).map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(prompt_with_revision(node.state, node.key, &base))
}

/// The fields of a succeeded finish whose result is an object; any other finish adds nothing to
/// a rendering.
pub(crate) fn object_result(
    finished: &bongos_workflow_model::record::FinishedNode,
) -> Option<&serde_json::Map<String, serde_json::Value>> {
    finished
        .result
        .as_ref()
        .filter(|_| finished.succeeded())?
        .as_object()
}

/// `nodes.<node>.<field>` from the last successful result of each node, and with the run's
/// `attempt_dir` (a run that landed files), `files.<node>.<name>`: the absolute path of each
/// present file a node that runs once for its fan landed in the latest round.
pub(crate) fn add_results(scope: &mut Scope, state: &RunState, attempt_dir: Option<&Path>) {
    if let Some(attempt_dir) = attempt_dir.filter(|_| !state.files_landed.is_empty()) {
        let files_dir = crate::branch_files::files_dir(attempt_dir);
        for (node, landed) in bongos_workflow_model::branch_files::latest(state) {
            for file in &landed.files {
                if file.branch.is_some() || file.missing {
                    continue;
                }
                let path =
                    bongos_workflow_model::branch_files::landed_path(&files_dir, &node, file);
                scope.set(
                    format!("files.{node}.{}", file.name),
                    path.to_string_lossy().into_owned(),
                );
            }
        }
    }
    add_node_results(scope, state);
}

fn add_node_results(scope: &mut Scope, state: &RunState) {
    for finished in &state.finished {
        let Some(fields) = object_result(finished) else {
            continue;
        };
        for (field, value) in fields {
            let text = match value {
                serde_json::Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            scope.set(format!("nodes.{}.{field}", finished.key.node), text);
        }
    }
    crate::graph_edits::add_to_scope(scope, state);
}

/// `item`: for a key inside a fan-out branch, the item of its innermost fan, read from the list
/// the fan node's last successful result fans out over.
fn add_item(scope: &mut Scope, node: &NodeStart<'_>) {
    let Some(((fan, index), outer)) = node.key.branch.split_last() else {
        return;
    };
    let Some(result) = node
        .state
        .finished
        .iter()
        .rev()
        .filter(|finished| finished.key.node == *fan && finished.key.branch == outer)
        .find_map(|finished| finished.result.as_ref().filter(|_| finished.succeeded()))
    else {
        return;
    };
    let Some(fan_node) = node.definition.node(fan) else {
        return;
    };
    let item = fan_node
        .routes
        .iter()
        .filter_map(|route| route.fan_out.as_ref())
        .find_map(|fan_out| match result.get(&fan_out.over) {
            Some(serde_json::Value::Array(items)) => items.get(*index as usize),
            _ => None,
        });
    if let Some(item) = item {
        let text = match item {
            serde_json::Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        scope.set("item", text);
    }
}

/// The system text: the project context of `project_session_context` for a run with no task,
/// else the task context of `session_context`, built from the task the work tree joined when the
/// task is in a new-format project.
pub(crate) fn system_for(binding: &RunBinding) -> Result<String, String> {
    if let Some(source) = &binding.setup.project {
        let context =
            project_session_context(&source.project, &source.files_dir, &source.definitions)
                .map_err(|error| format!("{}: {error:#}", source.files_dir.display()))?;
        let documents = ViewPaths::load(&binding.run_dir);
        return Ok(project_system_text(
            &context,
            &binding.workflow,
            documents.as_ref(),
        ));
    }
    let context = match &binding.setup.task_source {
        Some(source) => session_context_of(
            &binding.task_dir,
            source.task_toml.clone(),
            &source.file,
            source.parent_goal.clone(),
        ),
        None => session_context(&binding.task_dir)
            .map_err(|error| format!("{}: {error:#}", binding.task_dir.display()))?,
    };
    let todo = TodoRef {
        index: 0,
        name: binding
            .inputs
            .iter()
            .find(|input| input.source == "todo.name")
            .and_then(|input| input.value.as_ref())
            .map(|value| value.to_text())
            .unwrap_or_default(),
    };
    let documents = ViewPaths::load(&binding.run_dir);
    Ok(system_text(
        &context,
        &binding.workflow,
        &todo,
        documents.as_ref(),
    ))
}

/// Where `key` runs: the run worktree, or for a key inside a fan-out its branch worktree, which
/// is created from the run branch when it does not exist yet. A run on a snapshot or in a
/// project's work directory has no branch to make one from: every key runs in its one tree.
pub(crate) fn node_worktree(
    key: &NodeKey,
    binding: &RunBinding,
) -> Result<std::path::PathBuf, String> {
    let Some((fan, index)) = key.branch.last().filter(|_| !binding.setup.branchless()) else {
        return Ok(binding.worktree.path.clone());
    };
    let path = branch_worktree_path(&binding.worktree.run_dir, fan, *index);
    if !path.exists() {
        futures::executor::block_on(create_branch(
            &Git::new("git"),
            &binding.worktree,
            fan,
            *index,
        ))
        .map_err(|error| format!("{}: {error}", path.display()))?;
    }
    Ok(path)
}

#[cfg(test)]
#[path = "dispatch_agent_tests.rs"]
mod tests;
