//! The host command `github branch`: one branch of a fan-out spread over hosted jobs, run by the
//! engine host of a branch job's checkout ([`bongos_hosted::fan_branch::run_branch`]).
//!
//! What the app gives is read first, on its thread: the hosted settings and plan, the profile's
//! environment edits of each hosted runner label, and the request's workflow definition (the
//! project layer at the request's `definition_commit`, held materialized while the branch runs).
//! The sequence then runs on a thread of its own, where each call blocks: the records through the
//! remote authority's shared state (the project token), the head fetch and the branch push in the
//! clone `github prepare` made of the request's code repository (that repository's token, set for
//! each git command alone), and the node through [`WorkflowEngine::run_detached_node`].
//!
//! The engine holds what the fan workflow maps into the job's environment, which is a lane job's
//! less its Actions credential, read tokens and profile secrets. The node's
//! environment is built from nothing but `PATH`, `HOME`, `LANG` and `TMPDIR` and the edits it is
//! given, which are the profile's less every variable [`bongos_hosted_model::fan::branch_dropped`]
//! drops ([`fan_branch::branch_env`]) for the node's kind.
//!
//! The node runs under the request's frozen identity (its run, task, branches and the enclosing
//! results), so a program branch's state document is the one a PC builds. A `use` node (a
//! `checks` branch) runs through its detached built-in on the app's main thread
//! ([`serve_builtins`]), in the worktree the detached run adds, with the refreshed project
//! repository; the branch thread waits for it to the node's deadline and drops its run there.
//! Only an agent node waits for the agent's health to be read.
use crate::pass_seams::PassState;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::str::FromStr as _;
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, bail};
use bongos_hosted::checkouts::{self, RefPushed, Repository};
use bongos_hosted::dispatch::{PassWrite, Records};
use bongos_hosted::fan::FanStore;
use bongos_hosted::fan_branch::{
    self, BranchContext, BranchEnd, BranchHost, BranchJob, BranchRun, NodeOutcome, Pushed,
};
use bongos_hosted::github_words::AUTHORITY_REFUSAL;
use bongos_hosted_model::fan::{BranchKind, Failure, FanRequest, request_record};
use bongos_hosted_model::plan::HostedPlan;
use bongos_lanes_model::LaneId;
use bongos_project_repo::{CommitId, ProjectRepo};
use bongos_project_repo_model::DeclaredRepository;
use bongos_project_repo_model::authority::RecordKey;
use bongos_workflow::branch_files::collect;
use bongos_workflow::builtin_nodes::{
    DetachedBuiltinJob, DetachedBuiltinOutcome, DetachedBuiltins,
};
use bongos_workflow::detached::{
    DetachedClock, DetachedHost, DetachedNode, DetachedOutcome, SystemClock, deadline_for,
    poll_until, read_definition_dir,
};
use bongos_workflow::token_policy::TokenGrants;
use bongos_workflow::worktrees::Git;
use bongos_workflow::{RunFacts, WorkflowEngine, WorkflowsSettings};
use bongos_workflow_model::branch_files::FileDecl;
use bongos_workflow_model::definition::{CHECKS_PROGRAM, NodeKind};
use bongos_workflow_model::inputs::{Input, InputValue};
use bongos_workflow_model::state_doc::FrozenBranch;
use bongos_workflow_model::{Definition, EnvEdit, FailureReason, LayerDirs, NodeKey};
use futures::StreamExt as _;
use futures::channel::{mpsc, oneshot};
use gpui::{App, Task};
use serde_json::{Value, json};
use settings::Settings as _;

use crate::plan::load;
use bongos_lanes::github_host::in_transaction;
use bongos_lanes::hosted_support::LaneProfiles;

/// The folder of the state directory that holds the branch jobs' work directories.
const WORK_DIR: &str = "fan-branches";

/// How long a branch job waits for the agent's health to be read before it runs its node anyway
/// (an agent node then finds it not checked and the branch is unavailable here).
const AGENT_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

/// How often that wait looks again.
const AGENT_POLL: std::time::Duration = std::time::Duration::from_millis(200);

/// Where an input of a branch comes from, as its run records it.
const INPUT_SOURCE: &str = "fan request";

/// The definition a branch runs, read before the sequence.
struct BranchDefinition {
    /// The project layer's commit, whichever layer the definition resolved in (what the run's
    /// attempt records as its definition commit); empty when no project layer was read.
    commit: String,
    definition: Definition,
    /// Its directory, absolute: [`DetachedNode::definition_dir`] joined to an absolute path is
    /// that path.
    dir: PathBuf,
}

/// The job of a `github branch` payload.
fn job_of(payload: &Value) -> Result<BranchJob> {
    let number = |name: &str| {
        payload[name]
            .as_u64()
            .and_then(|value| u32::try_from(value).ok())
            .with_context(|| format!("github branch names no {name}"))
    };
    Ok(BranchJob {
        request: payload["request"]
            .as_str()
            .filter(|id| bongos_hosted_model::fan::is_request_id(id))
            .context("github branch names no request id")?
            .to_string(),
        round: number("round")?,
        index: number("index")?,
    })
}

/// `github branch`: the branch of the payload's `request`, `round` and `index`. The answer's
/// message is the job's log line; a refused request or a branch that wrote no result is an error.
pub(crate) fn branch(repo: ProjectRepo, payload: Value, cx: &mut App) -> Task<Result<Value>> {
    let job = match job_of(&payload) {
        Ok(job) => job,
        Err(error) => return Task::ready(Err(error)),
    };
    let remote = bongos_lanes::hosted_support::remote_authority(&repo, cx);
    let engine = WorkflowEngine::ensure(cx);
    let profiles = LaneProfiles::source(cx);
    let definitions_dir = WorkflowsSettings::get_global(cx).definitions_dir.clone();
    let builtins = DetachedBuiltins::global(cx);
    cx.spawn(async move |cx| {
        if in_transaction(&repo).await {
            bail!(AUTHORITY_REFUSAL);
        }
        let remote = remote?.ok_or_else(|| anyhow!(AUTHORITY_REFUSAL))?;
        // A host that just started writes nothing until its first refresh reached the remote and
        // the adoption of the remote main that refresh started decided, so both are waited for:
        // the result is written right after a short node, often within the first second.
        if let Some(system) = repo.opened_authority() {
            system
                .refresh()
                .await
                .context("refreshing the project's shared state")?;
            system.settled().await;
        }
        let engine = engine.context("workflows are off (workflows.enabled)")?;
        let loaded = load(
            &repo,
            true,
            bongos_lanes::github_host::plan_settings_async(&cx),
        )
        .await?;
        let project = repo.location().id.clone();
        let label_env = label_env_of(loaded.plan.kinds.iter().filter_map(|kind| {
            let lane = LaneId::parse(&format!("{}-1", kind.name))?;
            let edits = profiles
                .as_ref()
                .map(|profiles| profiles.env(&project, &lane))
                .unwrap_or_default();
            Some((kind.label.clone(), edits))
        }));
        let store = PassState {
            state: remote.state.clone(),
            code: None,
        };
        // The request is read once here for its definition; the sequence reads it again, fresh.
        let key = request_record(&job.request);
        let first = smol::unblock({
            let store = PassState {
                state: remote.state.clone(),
                code: None,
            };
            let key = key.clone();
            move || store.read_fresh(std::slice::from_ref(&key))
        })
        .await;
        let request = first
            .ok()
            .and_then(|records| records.get(&key).map(|stored| stored.body.clone()))
            .and_then(|body| FanRequest::parse(&body).ok());
        let mut held = None;
        let definition = match &request {
            Some(request) => {
                definition_of(&repo, &engine, definitions_dir, request).map(|(read, layer)| {
                    held = layer;
                    read
                })
            }
            None => Err("the request is not read".to_string()),
        };
        let repositories = declared(&loaded.plan);
        // An agent node starts only once the agent's health was read, and an engine with no run
        // reads it into its runner only when asked: wait for the first check, then read it in.
        // A program or checks node starts no agent, so it does not wait.
        let waits_for_agent = match (&request, &definition) {
            (Some(request), Ok(read)) => runs_agent(request, job.index, &read.definition),
            _ => true,
        };
        let waited = std::time::Instant::now();
        while waits_for_agent
            && cx
                .update(|cx| bongos_workflow::engine::claude_check_now(cx))
                .is_none()
            && waited.elapsed() < AGENT_WAIT
        {
            cx.background_executor().timer(AGENT_POLL).await;
        }
        let evidence_bytes =
            usize::try_from(loaded.hosted.fan.evidence_bytes).unwrap_or(usize::MAX);
        cx.update(|cx| {
            engine.refresh_inputs(cx);
            // A branch job runs on a hosted runner: a checks branch's base reruns are bounded as
            // there, and its bundle fits the fan's evidence limit.
            bongos_checks::flaky_seams::HostedRunner::set(true, cx);
            if let Some(checks) = bongos_checks::workflow_node::ChecksNode::registered(cx) {
                checks.set_evidence_bytes(evidence_bytes);
            }
        });
        let (calls, receiver) = mpsc::unbounded();
        let server = cx.update(|cx| serve_builtins(builtins.clone(), repo.clone(), receiver, cx));
        let host = HostBranch {
            store,
            engine,
            definition,
            builtin_host: Arc::new(MainThreadHost {
                builtins,
                calls,
                clock: Arc::new(SystemClock),
            }),
            label_env,
            repositories: loaded
                .plan
                .repositories
                .iter()
                .map(|repository| Repository::for_plan(repository, Vec::new()))
                .collect(),
            state_dir: paths::state_dir().clone(),
        };
        let settings = loaded.hosted.clone();
        // What a program or checks branch reports is scrubbed of the job's secrets and private
        // names, as `github prepare` set it up; without it such a branch reports nothing.
        let scrub = bongos_lanes::github_host::process_scrub().ok();
        let (tx, rx) = oneshot::channel();
        std::thread::spawn(move || {
            let end = fan_branch::run_branch(
                &host,
                &job,
                &BranchContext {
                    settings: &settings,
                    repositories: &repositories,
                    scrub: scrub.as_ref(),
                },
            );
            tx.send(end).ok();
        });
        let end = rx
            .await
            .map_err(|_| anyhow!("the branch ended without an answer"))?;
        // The project layer stays materialized until the node ran.
        drop(held);
        drop(server);
        match end {
            BranchEnd::Skipped(_) | BranchEnd::Wrote(_) => {
                Ok(json!({ "message": format!("github branch: {}", end.text()) }))
            }
            BranchEnd::Refused(_) | BranchEnd::Failed(_) => {
                Err(anyhow!("github branch: {}", end.text()))
            }
        }
    })
}

/// The profile's environment edits of a branch job of each runner label, from each hosted kind's
/// label and edits. A request names its label, not its kind, so of kinds that share a label the
/// branch keeps only the edits every one of them gives, in the first kind's order: a variable
/// scoped to one kind never reaches the node of another, and a variable the kinds set differently
/// is not set at all (the node sees it unset rather than with another kind's value).
fn label_env_of(
    kinds: impl IntoIterator<Item = (String, Vec<EnvEdit>)>,
) -> BTreeMap<String, Vec<EnvEdit>> {
    let mut out: BTreeMap<String, Vec<EnvEdit>> = BTreeMap::new();
    for (label, edits) in kinds {
        match out.get_mut(&label) {
            Some(kept) => kept.retain(|edit| edits.contains(edit)),
            None => {
                out.insert(label, edits);
            }
        }
    }
    out
}

/// The declared code repositories of the plan, as [`bongos_hosted_model::fan::branch_dropped`]
/// reads them (their token names).
fn declared(plan: &HostedPlan) -> Vec<DeclaredRepository> {
    plan.repositories
        .iter()
        .map(|repository| {
            let declared = repository.to_declared();
            DeclaredRepository {
                token: declared.token.filter(|token| !token.is_empty()),
                ..declared
            }
        })
        .collect()
}

/// The workflow definition `request` names, from the engine's layers with the project layer at
/// the request's definition commit, and the materialized layer to hold while it runs.
fn definition_of(
    repo: &ProjectRepo,
    engine: &WorkflowEngine,
    definitions_dir: Option<PathBuf>,
    request: &FanRequest,
) -> Result<
    (
        BranchDefinition,
        Option<bongos_workflow::definitions::ProjectLayer>,
    ),
    String,
> {
    let mut dirs = engine.dirs().clone();
    let layer = if request.definition_commit.is_empty() {
        None
    } else {
        Some(
            bongos_workflow::definitions::project_layer_in(
                repo,
                Some(CommitId(request.definition_commit.clone())),
            )
            .map_err(|error| format!("the project's workflows: {error:#}"))?,
        )
    };
    if let Some(definitions_dir) = definitions_dir {
        dirs.profile = Some(definitions_dir);
    }
    let read = resolve_in(
        dirs,
        layer
            .as_ref()
            .map(|layer| (layer.dir.clone(), layer.commit.0.clone())),
        request,
    )?;
    Ok((read, layer))
}

/// The definition `request` names in `dirs`, with the project layer `project` (its directory and
/// commit) when one was materialized. The commit is the project layer's whichever layer the
/// workflow resolves in, as a run's attempt records it ([`WorkflowEngine::dirs_at`]): empty only
/// when no project layer was read.
fn resolve_in(
    mut dirs: LayerDirs,
    project: Option<(PathBuf, String)>,
    request: &FanRequest,
) -> Result<BranchDefinition, String> {
    let commit = match project {
        Some((dir, commit)) => {
            dirs.project = Some(dir);
            commit
        }
        None => String::new(),
    };
    let resolved = bongos_workflow::definitions::find_definition(&dirs, Some(&request.workflow))
        .map_err(|error| error.to_string())?;
    if resolved.layer.label() != request.layer {
        return Err(format!(
            "the workflow is in the {} layer here, not the {} layer",
            resolved.layer.label(),
            request.layer
        ));
    }
    let definition = read_definition_dir(&resolved.dir)?;
    Ok(BranchDefinition {
        commit,
        definition,
        dir: resolved.dir,
    })
}

/// The branch job's seams over this engine host. Each call blocks the branch's own thread.
struct HostBranch {
    store: PassState,
    engine: WorkflowEngine,
    definition: Result<BranchDefinition, String>,
    /// Runs a `use` node's detached built-in on the app's main thread.
    builtin_host: Arc<MainThreadHost>,
    /// The profile's environment edits of a lane job of each runner label.
    label_env: BTreeMap<String, Vec<EnvEdit>>,
    repositories: Vec<Repository>,
    state_dir: PathBuf,
}

/// The declared code repository of `repositories` that `request` names, by name; an undeclared
/// name is refused. A request with no task names its repository as a task's does, so it gets the
/// same one.
fn declared_in<'a>(
    repositories: &'a [Repository],
    request: &FanRequest,
) -> Result<&'a Repository, String> {
    repositories
        .iter()
        .find(|repository| repository.name == request.repository)
        .ok_or_else(|| format!("the code repository {} is not declared", request.repository))
}

/// Where the branch node of `request` clones its code repository under `state_dir`: the clone of
/// the declared repository it names ([`declared_in`]), whether or not the request has a task.
fn clone_of(
    state_dir: &Path,
    repositories: &[Repository],
    request: &FanRequest,
) -> Result<PathBuf, String> {
    declared_in(repositories, request)
        .map(|repository| checkouts::clone_path(state_dir, repository))
}

impl HostBranch {
    fn repository(&self, request: &FanRequest) -> Result<&Repository, String> {
        declared_in(&self.repositories, request)
    }

    /// An empty work directory for the node, outside every repository.
    fn work_dir(&self, run: &BranchRun) -> PathBuf {
        self.state_dir
            .join(WORK_DIR)
            .join(format!("{}-{}-r{}", run.id, run.index, run.round))
    }
}

/// Makes `dir` an empty directory and takes away what an earlier job of the same request, index
/// and round left in `repository` on this machine: the worktree registration under `dir` is pruned
/// and the local `branch` deleted, so `git worktree add -b` can create both again.
fn fresh_work_dir(git: &Git, repository: &Path, dir: &Path, branch: &str) -> Result<(), String> {
    if std::fs::symlink_metadata(dir).is_ok() {
        std::fs::remove_dir_all(dir)
            .map_err(|error| format!("clearing {}: {error}", dir.display()))?;
    }
    let run = |args: &[&str]| smol::block_on(git.run(repository, args));
    run(&["worktree", "prune"]).map_err(|error| format!("pruning the worktrees: {error}"))?;
    let local = format!("refs/heads/{branch}");
    if run(&[
        "rev-parse",
        "--verify",
        "--quiet",
        "--end-of-options",
        &local,
    ])
    .is_ok()
    {
        run(&["branch", "-D", "--end-of-options", branch])
            .map_err(|error| format!("deleting the branch {branch}: {error}"))?;
    }
    std::fs::create_dir_all(dir).map_err(|error| format!("creating {}: {error}", dir.display()))
}

impl FanStore for HostBranch {
    fn read_fresh(&self, keys: &[RecordKey]) -> Result<Records, String> {
        self.store.read_fresh(keys)
    }

    fn swap(&self, writes: Vec<PassWrite>) -> Result<(), String> {
        self.store.swap(writes)
    }

    fn delete(&self, keys: Vec<(RecordKey, String)>) -> Result<(), String> {
        self.store.delete(keys)
    }
}

/// The text `{{item}}` stands for: a string as it is, any other value as JSON.
fn item_text(item: &Value) -> String {
    match item {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn inputs_of(request: &FanRequest) -> Vec<Input> {
    request
        .inputs
        .iter()
        .map(|(name, value)| Input {
            name: name.clone(),
            value: serde_json::from_value::<InputValue>(value.clone()).ok(),
            source: INPUT_SOURCE.to_string(),
            missing: false,
        })
        .collect()
}

/// The token `node` of `definition` asks for, by its own statement or its workflow's.
fn named_token_ask(definition: &Definition, node: &str) -> Option<String> {
    definition
        .node(node)
        .and_then(|node| node.token.as_ref())
        .or(definition.token.as_ref())
        .map(|token| token.value.clone())
}

/// What the node `node` of `definition` is: an agent node, a `use = "checks"` node, or any other
/// program node; `None` when the definition has no such node.
fn kind_of(definition: &Definition, node: &str) -> Option<BranchKind> {
    let node = definition.node(node)?;
    Some(if node.kind.value == NodeKind::Agent {
        BranchKind::Agent
    } else if node.program() == Some(CHECKS_PROGRAM) {
        BranchKind::Checks
    } else {
        BranchKind::Program
    })
}

/// The files the node `node` of `definition` declares; none when it has no such node.
fn declared_files<'a>(definition: &'a Definition, node: &str) -> &'a [FileDecl] {
    definition
        .node(node)
        .map_or(&[][..], |node| node.files.as_slice())
}

/// Whether index `index` of `request` may run an agent node, so the job waits for the agent's
/// health: yes unless its node is known to be a program or checks node.
fn runs_agent(request: &FanRequest, index: u32, definition: &Definition) -> bool {
    fan_branch::node_of(request, index)
        .and_then(|node| kind_of(definition, node))
        .is_none_or(|kind| kind == BranchKind::Agent)
}

/// What the branch `run` reads in place of its run's state, as the starting run froze it: the
/// run's identity, its task and branches, the enclosing results and the branch in words.
fn frozen_of(run: &BranchRun) -> FrozenBranch {
    let request = &run.request;
    let fan = NodeKey::from_str(&request.fan).map_or_else(|_| request.fan.clone(), |key| key.node);
    FrozenBranch {
        run: request.run.clone(),
        workflow: request.workflow.clone(),
        task_id: request.task.clone().unwrap_or_default(),
        branch: request.branch.clone(),
        run_branch: request.run_branch.clone(),
        label: format!("branch {} of '{fan}'", run.index),
        results: request.results.clone(),
    }
}

/// The detached node of `run`: the definition's node of the index cut at the head in
/// `work_dir`, with the request's frozen identity and the built-in host, waited for to the
/// node's own `max_minutes` and the grace.
fn detached_node(
    definition: &BranchDefinition,
    run: &BranchRun,
    git: Git,
    repository: PathBuf,
    work_dir: PathBuf,
    upstream: BTreeMap<NodeKey, Value>,
    host: Arc<MainThreadHost>,
) -> DetachedNode {
    let request = &run.request;
    let deadline = definition
        .definition
        .node(&run.node)
        .map(|node| deadline_for(node, None));
    DetachedNode {
        git,
        repository,
        commit: run.head.clone(),
        branch: run.branch.clone(),
        work_dir,
        definition: definition.definition.clone(),
        definition_dir: definition.dir.clone(),
        node: run.node.clone(),
        pass: 1,
        item: run.item.as_ref().map(item_text),
        inputs: inputs_of(request),
        upstream,
        env: run.env.clone(),
        facts: RunFacts {
            unattended: true,
            started_by: serde_json::from_value(Value::String(request.started_by.clone())).ok(),
            test_mode: false,
        },
        // A branch job reads no token grants: its edits already hold no declared repository token
        // at all (`fan_branch::branch_env` drops every one), so there is none left to choose.
        gate: None,
        token_grants: TokenGrants::Off,
        resume_session: None,
        deadline,
        clock: Some(host.clock.clone()),
        host: Some(host),
        task: request.task.clone().filter(|task| !task.is_empty()),
        repo: Some(request.repository.clone()).filter(|repo| !repo.is_empty()),
        base_branch: Some(request.base_branch.clone()).filter(|branch| !branch.is_empty()),
        frozen: Some(frozen_of(run)),
        builtin_frozen: request.frozen.get(&run.node).cloned(),
    }
}

/// One detached built-in run the branch thread asks the main thread for.
struct HostCall {
    program: String,
    job: DetachedBuiltinJob,
    reply: oneshot::Sender<DetachedBuiltinOutcome>,
}

/// The branch thread's side of the main thread's built-ins ([`serve_builtins`]): a `use` node's
/// built-in runs there, and the branch thread waits for its outcome on `clock`.
struct MainThreadHost {
    builtins: DetachedBuiltins,
    calls: mpsc::UnboundedSender<HostCall>,
    clock: Arc<dyn DetachedClock>,
}

/// Runs the calls of `calls` on the main thread, each through the detached built-in `builtins`
/// registers for its program, with `project` as the job's project repository. A call whose
/// branch thread stopped waiting (its reply was dropped at the deadline) drops its run there.
fn serve_builtins(
    builtins: DetachedBuiltins,
    project: ProjectRepo,
    mut calls: mpsc::UnboundedReceiver<HostCall>,
    cx: &mut App,
) -> Task<()> {
    cx.spawn(async move |cx| {
        while let Some(call) = calls.next().await {
            let HostCall {
                program,
                mut job,
                mut reply,
            } = call;
            job.project.get_or_insert_with(|| project.clone());
            let label = job.label.clone();
            let run = cx.update(|cx| builtins.get(&program).map(|builtin| builtin.run(job, cx)));
            let Some(run) = run else {
                reply
                    .send(host_failure(
                        FailureReason::ProgramResultInvalid,
                        format!("{label}: no built-in '{program}' is registered to run detached"),
                    ))
                    .ok();
                continue;
            };
            cx.spawn(async move |_| {
                let outcome = {
                    let canceled = std::pin::pin!(reply.cancellation());
                    match futures::future::select(run, canceled).await {
                        futures::future::Either::Left((outcome, _)) => Some(outcome),
                        // The branch thread gave up at its deadline: the run is dropped here.
                        futures::future::Either::Right(_) => None,
                    }
                };
                if let Some(outcome) = outcome {
                    reply.send(outcome).ok();
                }
            })
            .detach();
        }
    })
}

fn host_failure(reason: FailureReason, detail: String) -> DetachedBuiltinOutcome {
    DetachedBuiltinOutcome {
        failure: Some(bongos_workflow_model::Failure::new(reason, None, detail)),
        ..DetachedBuiltinOutcome::default()
    }
}

impl DetachedHost for MainThreadHost {
    fn serves(&self, program: &str) -> bool {
        self.builtins.get(program).is_some()
    }

    fn run(&self, program: &str, job: DetachedBuiltinJob) -> DetachedBuiltinOutcome {
        let deadline = job.deadline;
        let label = job.label.clone();
        let (reply, mut answer) = oneshot::channel();
        let call = HostCall {
            program: program.to_string(),
            job,
            reply,
        };
        if self.calls.unbounded_send(call).is_err() {
            return host_failure(
                FailureReason::ProgramResultInvalid,
                format!("{label}: the app that runs built-ins has stopped"),
            );
        }
        let answered = poll_until(self.clock.as_ref(), deadline, || match answer.try_recv() {
            Ok(Some(outcome)) => Some(Some(outcome)),
            Ok(None) => None,
            Err(_) => Some(None),
        });
        match answered {
            Some(Some(outcome)) => outcome,
            Some(None) => host_failure(
                FailureReason::ProgramResultInvalid,
                format!("{label}: the built-in ended without an answer"),
            ),
            None => {
                // Dropping the receiver drops the built-in's run on the main thread.
                drop(answer);
                host_failure(
                    FailureReason::TimeCapHit,
                    format!("{label} did not end within {} seconds", deadline.as_secs()),
                )
            }
        }
    }
}

impl BranchHost for HostBranch {
    fn definition_commit(&self, _request: &FanRequest) -> Result<String, String> {
        self.definition
            .as_ref()
            .map(|definition| definition.commit.clone())
            .map_err(Clone::clone)
    }

    fn fetch_head(&self, request: &FanRequest, ref_name: &str) -> Result<Option<String>, String> {
        let repository = self.repository(request)?;
        smol::block_on(checkouts::fetch_ref(&self.state_dir, repository, ref_name))
            .map_err(|error| error.to_string())
    }

    fn profile_env(&self, request: &FanRequest) -> Vec<EnvEdit> {
        self.label_env
            .get(&request.label)
            .cloned()
            .unwrap_or_default()
    }

    fn node_kind(&self, node: &str) -> Option<BranchKind> {
        kind_of(&self.definition.as_ref().ok()?.definition, node)
    }

    fn run_node(&self, run: &BranchRun) -> NodeOutcome {
        let definition = match &self.definition {
            Ok(definition) => definition,
            Err(reason) => return NodeOutcome::Unavailable(reason.clone()),
        };
        // A branch job holds no named token of any repository (`branch_env` drops them all) and
        // reads no grants, so a `token` statement of the workflow or of this node cannot be met
        // here: the starting job runs the node, where the grants are read and the statement is
        // held to them, rather than a branch running it with another token than it asked for.
        if let Some(token) = named_token_ask(&definition.definition, &run.node) {
            return NodeOutcome::Unavailable(format!(
                "token {token} is asked for by node {} and a branch job holds no named token",
                run.node
            ));
        }
        let repository = match clone_of(&self.state_dir, &self.repositories, &run.request) {
            Ok(path) => path,
            Err(reason) => return NodeOutcome::Unavailable(reason),
        };
        let mut upstream = BTreeMap::new();
        for (key, value) in &run.request.upstream {
            match NodeKey::from_str(key) {
                Ok(key) => {
                    upstream.insert(key, value.clone());
                }
                Err(_) => {
                    return NodeOutcome::Unavailable(format!(
                        "the upstream key {key} is not a node key"
                    ));
                }
            }
        }
        let git = Git::new("git");
        let work_dir = self.work_dir(run);
        if let Err(reason) = fresh_work_dir(&git, &repository, &work_dir, &run.branch) {
            return NodeOutcome::Unavailable(reason);
        }
        let tree = work_dir.join("tree");
        let node = detached_node(
            definition,
            run,
            git,
            repository,
            work_dir,
            upstream,
            self.builtin_host.clone(),
        );
        match self.engine.run_detached_node(node) {
            DetachedOutcome::Unavailable { reason } => NodeOutcome::Unavailable(reason),
            DetachedOutcome::Finished(done) => {
                let mut failure = done.failure.map(|failure| Failure {
                    reason: failure.reason.label().to_string(),
                    detail: failure.detail,
                });
                let mut files = Vec::new();
                if failure.is_none() {
                    let decls = declared_files(&definition.definition, &run.node);
                    if !decls.is_empty() {
                        match collect(&tree, decls) {
                            Ok(collected) => files = collected,
                            Err(detail) => {
                                failure = Some(Failure {
                                    reason: FailureReason::OutputFileInvalid.label().to_string(),
                                    detail: bongos_workflow_model::branch_files::failure_text(
                                        &run.node, &detail,
                                    ),
                                });
                            }
                        }
                    }
                }
                NodeOutcome::Finished {
                    result: done.result,
                    failure,
                    cost_usd: done.cost_usd,
                    elapsed_ms: done.elapsed_ms,
                    branch_tip: done.branch_tip.map(|tip| tip.trim().to_string()),
                    bundle: done.bundle,
                    files,
                }
            }
        }
    }

    fn file_decls(&self, node: &str) -> Vec<FileDecl> {
        match &self.definition {
            Ok(definition) => declared_files(&definition.definition, node).to_vec(),
            Err(_) => Vec::new(),
        }
    }

    fn push_create(
        &self,
        request: &FanRequest,
        ref_name: &str,
        commit: &str,
    ) -> Result<Pushed, String> {
        let repository = self.repository(request)?;
        match smol::block_on(checkouts::push_ref_create(
            &self.state_dir,
            repository,
            ref_name,
            commit,
        )) {
            Ok(RefPushed::At) => Ok(Pushed::At),
            Ok(RefPushed::Taken) => Ok(Pushed::Taken),
            Err(error) => Err(error.to_string()),
        }
    }
}

#[cfg(test)]
#[path = "branch_tests.rs"]
mod tests;
