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
//! drops ([`fan_branch::branch_env`]).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::str::FromStr as _;

use anyhow::{Context as _, Result, anyhow, bail};
use bongos_hosted::checkouts::{self, RefPushed, Repository};
use bongos_hosted::dispatch::{PassWrite, Records};
use bongos_hosted::fan::FanStore;
use bongos_hosted::fan_branch::{
    self, BranchContext, BranchEnd, BranchHost, BranchJob, BranchRun, NodeOutcome, Pushed,
};
use bongos_hosted::github_words::AUTHORITY_REFUSAL;
use bongos_hosted_model::fan::{Failure, FanRequest, request_record};
use bongos_hosted_model::plan::HostedPlan;
use bongos_lanes_model::LaneId;
use bongos_project_repo::{CommitId, ProjectRepo};
use bongos_project_repo_model::DeclaredRepository;
use bongos_project_repo_model::authority::RecordKey;
use bongos_workflow::detached::{DetachedNode, DetachedOutcome, read_definition_dir};
use bongos_workflow::worktrees::Git;
use bongos_workflow::{RunFacts, WorkflowEngine, WorkflowsSettings};
use bongos_workflow_model::inputs::{Input, InputValue};
use bongos_workflow_model::{Definition, EnvEdit, LayerDirs, NodeKey};
use gpui::{App, Task};
use serde_json::{Value, json};
use settings::Settings as _;

use crate::github_host::{PassState, in_transaction, load};
use crate::profile::LaneProfiles;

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
    let remote = crate::host::remote_authority(&repo, cx);
    let engine = WorkflowEngine::ensure(cx);
    let profiles = LaneProfiles::source(cx);
    let definitions_dir = WorkflowsSettings::get_global(cx).definitions_dir.clone();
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
        let loaded = load(&repo, true).await?;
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
        let waited = std::time::Instant::now();
        while cx
            .update(|cx| bongos_workflow::engine::claude_check_now(cx))
            .is_none()
            && waited.elapsed() < AGENT_WAIT
        {
            cx.background_executor().timer(AGENT_POLL).await;
        }
        cx.update(|cx| engine.refresh_inputs(cx));
        let host = HostBranch {
            store,
            engine,
            definition,
            label_env,
            repositories: loaded
                .plan
                .repositories
                .iter()
                .map(|repository| Repository {
                    name: repository.name.clone(),
                    url: repository.url.clone(),
                    token_variable: repository.token.clone(),
                })
                .collect(),
            state_dir: paths::state_dir().clone(),
        };
        let settings = loaded.hosted.clone();
        let (tx, rx) = futures::channel::oneshot::channel();
        std::thread::spawn(move || {
            let end = fan_branch::run_branch(
                &host,
                &job,
                &BranchContext {
                    settings: &settings,
                    repositories: &repositories,
                },
            );
            tx.send(end).ok();
        });
        let end = rx
            .await
            .map_err(|_| anyhow!("the branch ended without an answer"))?;
        // The project layer stays materialized until the node ran.
        drop(held);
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
        .map(|repository| DeclaredRepository {
            name: repository.name.clone(),
            url: repository.url.clone(),
            default_branch: repository.default_branch.clone(),
            setup_command: None,
            merge_method: repository.merge_method.clone(),
            merge_is_ship: repository.merge_is_ship,
            deployments: repository.deployments,
            branch_template: None,
            token: Some(repository.token.clone()).filter(|token| !token.is_empty()),
            read_token: repository.read_token.clone(),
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
    /// The profile's environment edits of a lane job of each runner label.
    label_env: BTreeMap<String, Vec<EnvEdit>>,
    repositories: Vec<Repository>,
    state_dir: PathBuf,
}

impl HostBranch {
    fn repository(&self, request: &FanRequest) -> Result<&Repository, String> {
        self.repositories
            .iter()
            .find(|repository| repository.name == request.repository)
            .ok_or_else(|| format!("the code repository {} is not declared", request.repository))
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

    fn run_node(&self, run: &BranchRun) -> NodeOutcome {
        let definition = match &self.definition {
            Ok(definition) => definition,
            Err(reason) => return NodeOutcome::Unavailable(reason.clone()),
        };
        let repository = match self.repository(&run.request) {
            Ok(repository) => checkouts::clone_path(&self.state_dir, repository),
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
        let node = DetachedNode {
            git,
            repository,
            commit: run.head.clone(),
            branch: run.branch.clone(),
            work_dir,
            definition: definition.definition.clone(),
            definition_dir: definition.dir.clone(),
            node: run.request.node.clone(),
            pass: 1,
            item: Some(item_text(&run.item)),
            inputs: inputs_of(&run.request),
            upstream,
            env: run.env.clone(),
            facts: RunFacts {
                unattended: true,
                started_by: serde_json::from_value(Value::String(run.request.started_by.clone()))
                    .ok(),
                test_mode: false,
            },
            resume_session: None,
            deadline: None,
            host: None,
            task: None,
            repo: None,
            base_branch: None,
            frozen: None,
            builtin_frozen: None,
            clock: None,
        };
        match self.engine.run_detached_node(node) {
            DetachedOutcome::Unavailable { reason } => NodeOutcome::Unavailable(reason),
            DetachedOutcome::Finished(done) => NodeOutcome::Finished {
                result: done.result,
                failure: done.failure.map(|failure| Failure {
                    reason: failure.reason.label().to_string(),
                    detail: failure.detail,
                }),
                cost_usd: done.cost_usd,
                elapsed_ms: done.elapsed_ms,
                branch_tip: done.branch_tip.map(|tip| tip.trim().to_string()),
            },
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
#[path = "github_branch_tests.rs"]
mod tests;
