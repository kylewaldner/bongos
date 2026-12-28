//! The shipped `group-finish-guard` program node: the last check of a branch-owning group's finish
//! before its pull request opens. It reads the group fresh (its run record and its steps at master's
//! head, never the work view's snapshot) and fetches the group branch, and
//! passes only when every step is cancelled or has its `landed.commit` reachable from the fetched
//! group head. Leaves land into the group branch by a merge (`land-group`) or by their own pull
//! request into it, which the pull request watch records as landed at its merge commit; the guard
//! reads the same `landed` fact in both modes.
//!
//! It fails the try, so nothing after it runs and nothing is published:
//! - "<step> is not in <group branch>" for a step that is neither cancelled nor landed in the
//!   fetched head (a step still open, one landed in another branch, one merged with no merge
//!   commit);
//! - "no landed steps" when the group has no step or every step is cancelled: such a group ships
//!   nothing;
//! - a fresh read of the steps that fails, or a fetch of the group branch that fails, as an
//!   unreachable service or remote;
//! - a group whose run record does not have its finish running as this run.
//!
//! Under a remote authority "fresh" means the group's run record and its steps' task records read
//! from the remote itself ([`bongos_project_repo::ProjectRepo::read_fresh`]) and the definitions at
//! the remote main as a fresh fetch finds it, never this machine's copy; see [`read_group`]. A step
//! whose pull request merged in another job has its `landed` commit only on its task record.
//!
//! Its output is `result = "passed"` with the fetched group head as `head`.
//!
//! `with` keys, all optional and all expanded first, as `group-update` takes them:
//! `group_branch` and `remote` ([`crate::builtin_group_update`]).

use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError, RwLock};

use anyhow::{Context as _, Result, anyhow, bail};
use bongos_forge::PrState;
use bongos_project_repo::{CommitId, Fresh, Git, LandingRoute, ProjectRepo, SharedWrites, TreeRef};
use bongos_project_repo_model::authority::{LOCAL, RecordKey};
use bongos_work::group_branch::{GroupBranchError, GroupRepo};
use bongos_work::group_store::{GroupStore, group_record_key, parse_record};
use bongos_work::pr_watch::{Provider, parse_pr_url};
use bongos_work_model::derive::{self, State};
use bongos_work_model::groups::{GroupRecord, GroupRunId, Phase};
use bongos_work_model::store::WorkTree;
use bongos_work_model::{Landed, ResultState, TaskResult, now};
use bongos_workflow_model::{Failure, FailureReason, NodeKey};
use serde_json::{Value, json};

use crate::builtin_group_update::{DEFAULT_RETRIES, GroupTarget};
use crate::builtin_nodes::{BuiltinNode, BuiltinNodes, BuiltinStart};
use crate::builtin_run::{Tries, binding, failure};
use crate::runtime::{Finish, RunBinding};

/// The `use` name of the node.
pub const GROUP_FINISH_GUARD_USE: &str = bongos_workflow_model::validate::GROUP_FINISH_GUARD;

/// The text of the guard of a group with no step left to ship.
pub const NO_LANDED_STEPS: &str = "no landed steps";

/// The text of the guard of a step the fetched group branch does not hold.
pub fn not_in_branch(step: &str, group_branch: &str) -> String {
    format!("{step} is not in {group_branch}")
}

/// The text of the guard of a step whose remote record says it merged with no landed commit, and
/// whose merge commit cannot be found: `reason` says why.
pub fn unresolved_landing(step: &str, reason: &str) -> String {
    format!("{step} merged but its landed commit is unknown: {reason}")
}

/// One step of a group as the guard reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardStep {
    /// The step's name in texts: its slug.
    pub name: String,
    pub cancelled: bool,
    /// The commit its landing recorded, if it landed.
    pub landed: Option<String>,
    /// Why the step's landed commit cannot be known (a merge on its remote record with no landed
    /// commit and no merge commit to be found); refused naming the step.
    pub unresolved: Option<String>,
}

/// The task results the task records of a fresh read carry, by task id: how the guard reads the
/// steps' remote records, installed by the lanes, which own their format
/// ([`install_step_results`]).
pub type StepResults = Arc<dyn Fn(&Fresh) -> BTreeMap<String, TaskResult> + Send + Sync>;

/// The merge commit of the pull request at a url, or why it cannot be found. Called from the try's
/// own thread, so it may block.
pub type MergeCommitOf = Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

/// The step results reader the app installed, read when a try reads its group.
static INSTALLED_STEP_RESULTS: RwLock<Option<StepResults>> = RwLock::new(None);

/// Makes the registered guard read its steps' remote records through `results`.
pub fn install_step_results(results: StepResults) {
    *INSTALLED_STEP_RESULTS
        .write()
        .unwrap_or_else(PoisonError::into_inner) = Some(results);
}

fn installed_step_results() -> Option<StepResults> {
    INSTALLED_STEP_RESULTS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// The production merge commit lookup: the pull request read through `gh`.
pub fn gh_merge_commit() -> MergeCommitOf {
    Arc::new(|url: &str| {
        let (repo, number) =
            parse_pr_url(url).ok_or_else(|| format!("{url} is not a pull request address"))?;
        let provider = Provider::gh();
        let info = provider
            .forge
            .pr_view(&provider.call, &repo, number)
            .map_err(|error| format!("reading {url}: {error}"))?;
        match info.state {
            PrState::Merged => info
                .merge_commit
                .ok_or_else(|| format!("{url} names no merge commit")),
            _ => Err(format!("{url} is not merged")),
        }
    })
}

/// What the guard reads of a group, fresh: its finish as the group's run record has it, and its
/// steps in master's definitions at master's head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupRead {
    pub finish: Phase,
    pub steps: Vec<GuardStep>,
}

/// The group a run's binding names, read fresh, or why it cannot be read. Called from the try's
/// own thread, so it may block.
pub type GroupSteps = Arc<dyn Fn(&RunBinding) -> Result<GroupRead, String> + Send + Sync>;

/// Finds the open project repository of a run's task.
pub type FindRepo = Arc<dyn Fn(&RunBinding) -> Result<ProjectRepo, String> + Send + Sync>;

/// Registers the `group-finish-guard` built-in in the global registry. The group is read from the
/// open project repository whose files folder holds the run's task ([`read_group`]).
pub fn register(cx: &mut gpui::App) {
    let open = bongos_work::OpenProjectRepos::global(cx);
    let find: FindRepo = Arc::new(move |binding: &RunBinding| {
        open.list()
            .into_iter()
            .map(|loaded| loaded.repo().clone())
            .find(|repo| binding.task_dir.starts_with(&repo.location().files))
            .ok_or_else(|| "the run's task is in no open project repository".to_string())
    });
    let git = match Git::locate() {
        Ok(git) => git,
        Err(error) => {
            log::warn!("workflows: no git for the group-finish-guard built-in: {error}");
            return;
        }
    };
    BuiltinNodes::register(
        GROUP_FINISH_GUARD_USE,
        Arc::new(GroupGuardNode::new(git, project_steps(find))),
        cx,
    );
}

/// The production read: the project `find` gives, read by [`read_group`].
pub fn project_steps(find: FindRepo) -> GroupSteps {
    Arc::new(move |binding: &RunBinding| {
        let repo = find(binding)?;
        futures::executor::block_on(read_group(&repo, &binding.task_id))
            .map_err(|error| format!("{error:#}"))
    })
}

/// [`project_steps`] with the steps' remote records read through `results` and the merge commits
/// of pre-landed merges looked up through `merge_commit`, never through what is installed.
pub fn project_steps_with(
    find: FindRepo,
    results: StepResults,
    merge_commit: MergeCommitOf,
) -> GroupSteps {
    Arc::new(move |binding: &RunBinding| {
        let repo = find(binding)?;
        futures::executor::block_on(read_group_with(
            &repo,
            &binding.task_id,
            Some(&results),
            &merge_commit,
        ))
        .map_err(|error| format!("{error:#}"))
    })
}

/// Reads the group `group` of `repo` by its authority. Under a remote authority (shared state on
/// a remote) the group's run record and its steps' task records are read through
/// [`ProjectRepo::read_fresh`], which never falls back to a cache, and master's head is the remote
/// main as a fresh fetch finds it (the verified commit when changes land through this engine's
/// queue); either failing fails the read. Each step's result on its task record (with where it
/// landed, which a step merged through another machine has only there) is laid over this
/// machine's ([`overlay_results`]). Under the local authority all are the project's own: the
/// record in its state store, master's head its verified commit. A project whose remote authority
/// is not open is refused.
pub async fn read_group(repo: &ProjectRepo, group: &str) -> Result<GroupRead> {
    let results = installed_step_results();
    read_group_with(repo, group, results.as_ref(), &gh_merge_commit()).await
}

/// [`read_group`] with the steps' remote records read through `results` (`None`: no reader, which
/// fails a read under a remote authority) and the merge commits of merges recorded with no landed
/// commit looked up through `merge_commit`.
pub async fn read_group_with(
    repo: &ProjectRepo,
    group: &str,
    results: Option<&StepResults>,
    merge_commit: &MergeCommitOf,
) -> Result<GroupRead> {
    let system = repo.opened_authority();
    let remote = match system.as_ref().map(|system| system.shared()) {
        Some(SharedWrites::Remote(_)) => true,
        Some(SharedWrites::InTransaction) => false,
        None => {
            let record = repo.authority_record()?;
            if record.system != LOCAL {
                bail!(
                    "this project's authority system `{}` is not open, so the group cannot be \
                     read fresh",
                    record.system
                );
            }
            false
        }
    };
    if !remote {
        let writer = repo
            .state()
            .and_then(|state| state.writer())
            .cloned()
            .context("this project is open in another bongos process")?;
        let record = GroupStore::local(writer).read(group).await?;
        let tree = repo
            .load_work_tree_at(&TreeRef::Commit(repo.shown_commit().await?))
            .await?;
        return Ok(GroupRead {
            finish: record.finish,
            steps: group_steps(&tree, group).map_err(|error| anyhow!(error))?,
        });
    }
    let results = results.context(
        "no reader of the steps' task records is installed, so the steps cannot be read fresh",
    )?;
    let route = system.as_ref().map(|system| system.landing());
    let head = match route.as_ref().map(|route| (route, route.remote_main())) {
        Some((LandingRoute::Remote(landing), Some(token))) => {
            let fetched = landing
                .fetch(&token)
                .await
                .context("fetching the remote main")?;
            CommitId(fetched.main.context("the remote has no main")?)
        }
        _ => repo.shown_commit().await?,
    };
    let mut tree = repo.load_work_tree_at(&TreeRef::Commit(head)).await?;
    let key = group_record_key(group)?;
    let mut keys = vec![key.clone()];
    keys.extend(child_ids(&tree, group).into_iter().map(RecordKey::Task));
    let fresh = repo.read_fresh(&keys).await?;
    let record = match fresh.get(&key) {
        Some(found) => parse_record(&found.body)?,
        None => GroupRecord::default(),
    };
    let unresolved = overlay_results(&mut tree, group, &results(&fresh), merge_commit);
    Ok(GroupRead {
        finish: record.finish,
        steps: steps_of(&tree, group, &unresolved).map_err(|error| anyhow!(error))?,
    })
}

/// The task ids of the steps of group `group` in `tree`; none when the group is not there.
fn child_ids(tree: &WorkTree, group: &str) -> Vec<String> {
    tree.task_by_id(group)
        .map(|task| {
            derive::child_order(task)
                .into_iter()
                .filter_map(|child| child.file.as_ref().map(|file| file.id.clone()))
                .collect()
        })
        .unwrap_or_default()
}

/// Lays `results` (the steps' results on their remote records, by task id) over the steps of group
/// `group` in `tree`, and returns why the landed commit of each step that cannot be known is
/// unknown, by task id. A remote result with no landed commit keeps the one this machine recorded
/// for the same result; one that merged with no landed commit anywhere (written before records
/// carried it) lands at its pull request's merge commit as `merge_commit` finds it.
pub fn overlay_results(
    tree: &mut WorkTree,
    group: &str,
    results: &BTreeMap<String, TaskResult>,
    merge_commit: &MergeCommitOf,
) -> BTreeMap<String, String> {
    let ids = child_ids(tree, group);
    let branch = tree
        .task_by_id(group)
        .and_then(|task| task.file.as_ref())
        .and_then(|file| file.group_branch.as_ref())
        .map(|branch| branch.name.clone())
        .unwrap_or_default();
    let mut unresolved = BTreeMap::new();
    let mut visit = |task: &mut bongos_work_model::store::Task| {
        let Some(file) = task.file.as_mut() else {
            return;
        };
        if !ids.contains(&file.id) {
            return;
        }
        let Some(fresh) = results.get(&file.id) else {
            return;
        };
        let mut fresh = fresh.clone();
        if fresh.landed().is_none() {
            let here = file
                .result
                .as_ref()
                .filter(|here| here.kind == fresh.kind && here.url == fresh.url)
                .and_then(|here| here.landed());
            if here.is_some() {
                fresh.set_landed(here);
            } else if fresh.state == Some(ResultState::Merged) {
                match fresh.url.as_deref().map(|url| merge_commit(url)) {
                    Some(Ok(commit)) => fresh.set_landed(Some(Landed {
                        into: branch.clone(),
                        commit,
                        at: now(),
                    })),
                    Some(Err(reason)) => {
                        unresolved.insert(file.id.clone(), reason);
                    }
                    None => {
                        unresolved.insert(
                            file.id.clone(),
                            "its record names no pull request".to_string(),
                        );
                    }
                }
            }
        }
        file.result = Some(fresh);
    };
    for project in &mut tree.projects {
        project.task.walk_mut(&mut visit);
    }
    unresolved
}

/// The steps of group `group` (its id) in `tree`, in order.
pub fn group_steps(tree: &WorkTree, group: &str) -> Result<Vec<GuardStep>, String> {
    steps_of(tree, group, &BTreeMap::new())
}

/// [`group_steps`], with each step of `unresolved` (by task id) carrying why its landed commit is
/// unknown.
fn steps_of(
    tree: &WorkTree,
    group: &str,
    unresolved: &BTreeMap<String, String>,
) -> Result<Vec<GuardStep>, String> {
    let task = tree
        .task_by_id(group)
        .ok_or_else(|| format!("the group {group} is not in the project"))?;
    Ok(derive::child_order(task)
        .into_iter()
        .map(|child| GuardStep {
            name: child.slug.clone(),
            cancelled: derive::state(child, tree) == State::Cancelled,
            landed: child
                .file
                .as_ref()
                .and_then(|file| file.result.as_ref())
                .and_then(|result| result.landed())
                .map(|landed| landed.commit),
            unresolved: child
                .file
                .as_ref()
                .and_then(|file| unresolved.get(&file.id))
                .cloned(),
        })
        .collect())
}

/// Why `steps` may not ship from `group_branch`, `contains` telling whether a commit is in its
/// fetched head; `None` when every step is cancelled or landed there and one at least landed.
pub fn refusal(
    steps: &[GuardStep],
    group_branch: &str,
    contains: impl Fn(&str) -> bool,
) -> Option<String> {
    let live: Vec<&GuardStep> = steps.iter().filter(|step| !step.cancelled).collect();
    if live.is_empty() {
        return Some(NO_LANDED_STEPS.to_string());
    }
    live.into_iter()
        .find(|step| !step.landed.as_deref().is_some_and(&contains))
        .map(|step| match &step.unresolved {
            Some(reason) => unresolved_landing(&step.name, reason),
            None => not_in_branch(&step.name, group_branch),
        })
}

/// Why run `run` may not ship the group whose finish is `finish`: `None` only while the group's
/// run record has its finish running as this run, so a run the lanes did not start as the
/// group's finish (or one whose finish was cleared or taken over) publishes nothing.
pub fn finish_refusal(finish: &Phase, run: &str) -> Option<String> {
    match finish {
        Phase::Running { run: running } if running == &GroupRunId(run.to_string()) => None,
        Phase::Running { run: running } => Some(format!(
            "the group's finish is running as run {}, not this run",
            running.0
        )),
        Phase::NotRun => Some("the group's finish is not running".to_string()),
        Phase::Done { .. } => Some("the group's finish is already done".to_string()),
        Phase::Failed { .. } => Some("the group's finish failed".to_string()),
    }
}

/// What a try needs, read at its start.
struct Plan {
    binding: RunBinding,
    /// The run's id: the group's finish must be running as it.
    run: String,
    repo: GroupRepo,
    group_branch: String,
}

/// The `group-finish-guard` built-in.
pub struct GroupGuardNode {
    git: Git,
    steps: GroupSteps,
    tries: Tries,
}

impl GroupGuardNode {
    pub fn new(git: Git, steps: GroupSteps) -> Self {
        Self {
            git,
            steps,
            tries: Tries::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn wait_finished(&self, count: usize) -> Vec<Finish> {
        self.tries.wait_for(count)
    }

    fn plan(&self, start: &BuiltinStart<'_>) -> Result<Plan, Failure> {
        let binding = binding(start)?;
        let target = GroupTarget::read(start, DEFAULT_RETRIES)?;
        // Git runs from the trusted checkout `start_group` set, never the run's tree.
        let directory = binding.checkout.worktree.clone().ok_or_else(|| {
            failure(
                FailureReason::WorktreeUnavailable,
                start.key,
                "the group run has no trusted checkout to fetch its branch in",
            )
        })?;
        Ok(Plan {
            binding: binding.clone(),
            run: start.run.to_string(),
            repo: GroupRepo::new(self.git.clone(), directory, target.remote),
            group_branch: target.group_branch,
        })
    }
}

fn run(plan: &Plan, steps: &GroupSteps, key: &NodeKey) -> Result<Value, Failure> {
    let read = steps(&plan.binding).map_err(|error| {
        failure(
            FailureReason::ServiceUnavailable,
            key,
            format!("the group's steps cannot be read fresh: {error}"),
        )
    })?;
    if let Some(text) = finish_refusal(&read.finish, &plan.run) {
        return Err(failure(FailureReason::ClaimNotVerified, key, text));
    }
    let steps = read.steps;
    let head =
        futures::executor::block_on(plan.repo.fetch_head(&plan.group_branch)).map_err(|error| {
            let reason = match error {
                GroupBranchError::RemoteUnreachable(_) => FailureReason::RemoteUnreachable,
                GroupBranchError::Denied(_) => FailureReason::PermissionDenied,
                GroupBranchError::InvalidName { .. }
                | GroupBranchError::DefaultBranchMissing(_)
                | GroupBranchError::Failed(_) => FailureReason::GroupBranchMissing,
            };
            failure(
                reason,
                key,
                format!("fetching the group branch {}: {error}", plan.group_branch),
            )
        })?;
    let contains = |commit: &str| futures::executor::block_on(plan.repo.contains(commit, &head));
    match refusal(&steps, &plan.group_branch, contains) {
        Some(text) => Err(failure(FailureReason::UnfinishedWork, key, text)),
        None => Ok(json!({ "result": "passed", "head": head })),
    }
}

impl BuiltinNode for GroupGuardNode {
    fn start(&self, start: BuiltinStart<'_>) -> Result<(), Failure> {
        let plan = self.plan(&start)?;
        let steps = self.steps.clone();
        let key = start.key.clone();
        let id = (start.run.to_string(), key.clone(), start.try_number);
        self.tries.spawn(id, move |_, _| run(&plan, &steps, &key))
    }

    fn poll(&self) -> Vec<Finish> {
        self.tries.poll()
    }

    fn stop(&self, tries: &[(String, NodeKey)]) {
        self.tries.stop(tries);
    }
}
