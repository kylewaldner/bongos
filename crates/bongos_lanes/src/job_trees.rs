//! The trees of a lane job: one per repository of the job, the primary one and the extra ones
//! other features name through [`JobRepositories`]. A repository the binding lists as a
//! persistent tree runs in the lane's tree, reset onto the job's run branch; any other gets a
//! fresh tree, as a hand start does. The trees of a lane's current job are kept in
//! [`CurrentJobTrees`] for the features that read them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use bongos_lanes_model::table::Binding;
use bongos_lanes_model::{EnvEdit, JobRecord, LaneId, TokenValues, WaitReason};
use bongos_work_engine::branch_sync;
use bongos_work_model::store::WorkTree;
use bongos_workflow::RepoTree;
use bongos_workflow::worktrees::{Git, run_branch_name};
use bongos_workflow_model::FailureReason;
use gpui::{App, AppContext as _, Global, Task};

use crate::dispatcher::JobSetup;
use crate::env::tip_env;
use crate::lane_tree::{Forbidden, LastRun, ResetRequest, Saved, lane_tree, reset_tree};
use crate::locations::{LaneLocations, LocationInputs, Place};
use crate::prepare::{PrepareRequest, prepare_lane};
use crate::profile::LaneProfileSource;
use crate::task_trees::{LaneTreeSetup, SecondTreeLeases};

/// Names the repositories a job works in besides its primary one.
pub type ExtraRepositories = fn(&JobRecord, &WorkTree) -> Vec<String>;

/// The registered sources of extra repositories. With none registered a job has only its
/// primary repository.
#[derive(Default)]
pub struct JobRepositories {
    sources: Vec<ExtraRepositories>,
}

impl Global for JobRepositories {}

impl JobRepositories {
    pub fn register(source: ExtraRepositories, cx: &mut App) {
        cx.default_global::<Self>().sources.push(source);
    }

    /// The extra repositories of `job`, each once, in the order the sources name them, without
    /// `primary`.
    pub fn extra(job: &JobRecord, tree: &WorkTree, primary: &str, cx: &App) -> Vec<String> {
        let mut repositories: Vec<String> = Vec::new();
        let Some(registered) = cx.try_global::<Self>() else {
            return repositories;
        };
        for source in &registered.sources {
            for repo in source(job, tree) {
                if repo != primary && !repositories.contains(&repo) {
                    repositories.push(repo);
                }
            }
        }
        repositories
    }
}

/// The tree of each repository of one job. The primary repository is always in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobTrees {
    primary: String,
    trees: BTreeMap<String, PathBuf>,
    /// The run branch each tree was reset onto, by repository, when the job start knows it.
    branches: BTreeMap<String, String>,
}

impl JobTrees {
    pub fn new(primary: impl Into<String>, path: PathBuf) -> Self {
        let primary = primary.into();
        Self {
            trees: BTreeMap::from([(primary.clone(), path)]),
            primary,
            branches: BTreeMap::new(),
        }
    }

    /// The run branch the tree of `repo` was reset onto by the job start.
    pub fn branch(&self, repo: &str) -> Option<&str> {
        self.branches.get(repo).map(String::as_str)
    }

    /// The tree of each repository for the run, the primary first, each with its run branch;
    /// empty for a job in one repository, which runs in its primary tree alone.
    pub fn run_trees(&self) -> Vec<RepoTree> {
        if self.trees.len() < 2 {
            return Vec::new();
        }
        let tree = |repo: &str, path: &Path| RepoTree {
            repo: repo.to_string(),
            path: path.to_path_buf(),
            branch: self.branch(repo).unwrap_or_default().to_string(),
        };
        std::iter::once(tree(&self.primary, self.primary()))
            .chain(
                self.iter()
                    .filter(|(repo, _)| *repo != self.primary)
                    .map(|(repo, path)| tree(repo, path)),
            )
            .collect()
    }

    /// The primary repository's name.
    pub fn primary_repo(&self) -> &str {
        &self.primary
    }

    /// The primary repository's tree: the run's worktree.
    pub fn primary(&self) -> &Path {
        &self.trees[&self.primary]
    }

    /// The tree of `repo` in this job.
    pub fn tip(&self, repo: &str) -> Option<&Path> {
        self.trees.get(repo).map(PathBuf::as_path)
    }

    /// Every `(repository, tree)`, by repository name.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Path)> {
        self.trees
            .iter()
            .map(|(repo, path)| (repo.as_str(), path.as_path()))
    }

    fn insert(&mut self, repo: String, path: PathBuf) {
        self.trees.insert(repo, path);
    }

    pub(crate) fn set_branch(&mut self, repo: String, branch: String) {
        self.branches.insert(repo, branch);
    }
}

/// The trees of each lane's current job, in memory only. Clones share one map, so a reader that
/// has no `App` (the task trees the checks ask) sees what the job start sets.
#[derive(Clone, Default)]
pub struct CurrentJobTrees(Arc<RwLock<BTreeMap<LaneId, JobTrees>>>);

impl Global for CurrentJobTrees {}

impl CurrentJobTrees {
    /// The app's map, made empty on first use.
    pub fn global(cx: &mut App) -> Self {
        cx.default_global::<Self>().clone()
    }

    pub fn set(lane: LaneId, trees: JobTrees, cx: &mut App) {
        Self::global(cx).insert(lane, trees);
    }

    pub fn of(lane: &LaneId, cx: &App) -> Option<JobTrees> {
        cx.try_global::<Self>()?.get(lane)
    }

    /// Forgets the trees of `lane`'s job when it ends.
    pub fn clear(lane: &LaneId, cx: &mut App) {
        if let Some(map) = cx.try_global::<Self>() {
            map.remove(lane);
        }
    }

    pub fn insert(&self, lane: LaneId, trees: JobTrees) {
        self.0
            .write()
            .unwrap_or_else(|error| error.into_inner())
            .insert(lane, trees);
    }

    pub fn get(&self, lane: &LaneId) -> Option<JobTrees> {
        self.0
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .get(lane)
            .cloned()
    }

    pub fn remove(&self, lane: &LaneId) {
        self.0
            .write()
            .unwrap_or_else(|error| error.into_inner())
            .remove(lane);
    }
}

/// The fresh run worktree of each lane's current job that runs in no lane tree (the engine made
/// it), in memory only: what its snapshots and its give-back push.
#[derive(Clone, Default)]
pub struct CurrentRunWork(Arc<RwLock<BTreeMap<LaneId, bongos_work_engine::branch_sync::RunWork>>>);

impl Global for CurrentRunWork {}

impl CurrentRunWork {
    pub fn set(lane: LaneId, work: bongos_work_engine::branch_sync::RunWork, cx: &mut App) {
        cx.default_global::<Self>()
            .0
            .write()
            .unwrap_or_else(|error| error.into_inner())
            .insert(lane, work);
    }

    pub fn of(lane: &LaneId, cx: &App) -> Option<bongos_work_engine::branch_sync::RunWork> {
        cx.try_global::<Self>()?
            .0
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .get(lane)
            .cloned()
    }

    /// Forgets the run worktree of `lane`'s job when it ends.
    pub fn clear(lane: &LaneId, cx: &mut App) {
        if let Some(map) = cx.try_global::<Self>() {
            map.0
                .write()
                .unwrap_or_else(|error| error.into_inner())
                .remove(lane);
        }
    }
}

/// The work of `lane`'s current job: its primary lane tree and run branch when it runs in lane
/// trees, else the fresh run worktree the engine made for it.
pub fn job_work(lane: &LaneId, cx: &App) -> Option<bongos_work_engine::branch_sync::RunWork> {
    CurrentJobTrees::of(lane, cx)
        .and_then(|trees| crate::dispatch_job::run_work(&trees))
        .or_else(|| CurrentRunWork::of(lane, cx))
}

/// One repository of a job and where its run branch starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobRepository {
    pub name: String,
    /// The primary checkout.
    pub repository: PathBuf,
    /// What a missing lane tree is added at.
    pub add_from: String,
    /// What the run branch starts from.
    pub start: String,
    pub run_branch: String,
    /// The run that last used the lane's tree of this repository.
    pub last: Option<LastRun>,
}

impl JobRepository {
    /// A repository of a task job: the run branch starts at the head of the task branch and is
    /// named from it.
    pub fn for_task(
        name: impl Into<String>,
        repository: PathBuf,
        task_branch: &str,
        run_id: &str,
        attempt: u32,
        last: Option<LastRun>,
    ) -> Self {
        Self {
            name: name.into(),
            repository,
            add_from: task_branch.to_string(),
            start: format!("refs/heads/{task_branch}"),
            run_branch: run_branch_name(task_branch, run_id, attempt),
            last,
        }
    }

    /// A repository of a project job: the run branch starts at `start` (the run's
    /// `RunTree::Lane.start`) or, unset, at the repository's base branch, and is named from it.
    pub fn for_project(
        name: impl Into<String>,
        repository: PathBuf,
        start: Option<&str>,
        base_branch: &str,
        run_id: &str,
        attempt: u32,
        last: Option<LastRun>,
    ) -> Self {
        let start = start.unwrap_or(base_branch);
        Self {
            name: name.into(),
            repository,
            add_from: start.to_string(),
            start: start.to_string(),
            run_branch: run_branch_name(start, run_id, attempt),
            last,
        }
    }
}

/// Everything a job start needs for its trees.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobStart {
    /// The lane's locations as prepared for this job.
    pub locations: LaneLocations,
    /// The lanes of the table at their effective counts; a lane not among them is never reset.
    pub table_lanes: Vec<LaneId>,
    pub primary: JobRepository,
    pub extra: Vec<JobRepository>,
    pub save_max_file_bytes: u64,
    pub forbidden: Forbidden,
}

/// The trees of a started job, and the history entries of the saves made before the resets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartedTrees {
    pub trees: JobTrees,
    pub saved: Vec<(String, Saved)>,
    /// The repositories whose second tree was leased at the start, so not reset now; the next
    /// job start resets it.
    pub second_leased: Vec<String>,
    /// The repositories whose second tree this start reset, with its checks.
    pub second_reset: Vec<String>,
}

impl StartedTrees {
    /// The repositories whose second tree the lane may lend after this start: those it reset,
    /// and those leased at that moment, which passed the same checks when they were lent.
    pub fn second_checked(&self) -> BTreeSet<String> {
        self.second_reset
            .iter()
            .chain(&self.second_leased)
            .cloned()
            .collect()
    }
}

/// What a lane must never reset or clean, from the app's inputs: every primary checkout and the
/// project repository, every task worktree recorded in `tree`, and every location of the other
/// lanes in `all`.
pub fn forbidden_for(
    lane: &LaneId,
    inputs: &LocationInputs,
    all: &[LaneLocations],
    tree: &WorkTree,
) -> Forbidden {
    Forbidden {
        checkouts: inputs
            .repositories
            .iter()
            .map(|repository| repository.path.clone())
            .chain(inputs.project_repository.iter().cloned())
            .collect(),
        task_worktrees: tree
            .tasks()
            .into_iter()
            .filter_map(|task| task.file.as_ref()?.worktree.as_deref())
            .map(bongos_work_engine::worktrees_engine::expand_home)
            .collect(),
        other_lanes: all
            .iter()
            .filter(|locations| &locations.lane != lane)
            .flat_map(|locations| locations.items.iter().map(|item| item.path.clone()))
            .collect(),
    }
}

/// Makes the trees of a job: for each repository, the lane's persistent tree reset onto the run
/// branch when the binding lists it, else a fresh tree from `fresh`; then the lane's second tree
/// of it, when the binding gives one, reset where it stands (`reset --hard`, `clean -fd`). A
/// second tree leased at that moment is left as it is and the start does not wait; the following
/// start resets it. The reset holds the tree like a lease, so none is lent while it runs. Any
/// failure refuses the start as an environment wait with nothing deleted; trees reset before the
/// failure stay as reset.
pub async fn start_job_trees<F>(
    git: &Git,
    start: &JobStart,
    leases: &SecondTreeLeases,
    fresh: &F,
) -> Result<StartedTrees, WaitReason>
where
    F: AsyncFn(&JobRepository) -> Result<PathBuf, String>,
{
    let lane = &start.locations.lane;
    if !start.table_lanes.contains(lane) {
        return Err(WaitReason::Environment(format!(
            "{lane} is not in the lane table; its trees are not reset"
        )));
    }
    let mut trees: Option<JobTrees> = None;
    let mut saved = Vec::new();
    let mut second_leased = Vec::new();
    let mut second_reset = Vec::new();
    for repository in std::iter::once(&start.primary).chain(&start.extra) {
        let request = |second: bool| ResetRequest {
            locations: start.locations.clone(),
            repo: repository.name.clone(),
            repository: repository.repository.clone(),
            second,
            add_from: repository.add_from.clone(),
            start: repository.start.clone(),
            run_branch: repository.run_branch.clone(),
            last: if second {
                None
            } else {
                repository.last.clone()
            },
            save_max_file_bytes: start.save_max_file_bytes,
            forbidden: start.forbidden.clone(),
        };
        let path = if lane_tree(&start.locations, &repository.name, false).is_ok() {
            let outcome = reset_tree(git, &request(false))
                .await
                .map_err(|message| WaitReason::Environment(format!("{lane}: {message}")))?;
            if let Some(save) = outcome.saved {
                saved.push((repository.name.clone(), save));
            }
            lane_tree(&start.locations, &repository.name, false)
                .map_err(WaitReason::Environment)?
                .path
                .clone()
        } else {
            fresh(repository)
                .await
                .map_err(|message| WaitReason::Environment(format!("{lane}: {message}")))?
        };
        if let Ok(second) = lane_tree(&start.locations, &repository.name, true) {
            match leases.try_hold(&second.path) {
                None => second_leased.push(repository.name.clone()),
                // A named binding, never `_`: the hold must last across the reset's await so no
                // lease is given while the tree is reset.
                Some(_hold) => {
                    reset_tree(git, &request(true))
                        .await
                        .map_err(|message| WaitReason::Environment(format!("{lane}: {message}")))?;
                    second_reset.push(repository.name.clone());
                }
            }
        }
        let made =
            trees.get_or_insert_with(|| JobTrees::new(repository.name.clone(), path.clone()));
        made.insert(repository.name.clone(), path);
        made.set_branch(repository.name.clone(), repository.run_branch.clone());
    }
    let trees = trees.expect("the primary repository is always started");
    Ok(StartedTrees {
        trees,
        saved,
        second_leased,
        second_reset,
    })
}

/// Everything the preparation of one lane job reads, gathered from the app before it starts.
pub struct LaneJobRequest {
    /// The lane's locations to make: the overlap check, the disk floors, the create rule and the
    /// `after_tree_created` hooks ([`prepare_lane`]).
    pub prepare: PrepareRequest,
    pub profile: Option<Arc<dyn LaneProfileSource>>,
    /// The binding of the lane's kind; with none the lane has no directories and no lane tree.
    pub binding: Option<Binding>,
    /// The lane's token values; `repo` and `dirs` are filled in here.
    pub values: TokenValues,
    /// The project profile's edits of the lane's environment, applied after the binding's.
    pub profile_env: Vec<EnvEdit>,
    /// The job's repository, when its task names one with a branch; `None` runs it in a fresh
    /// run worktree as a hand start does.
    pub primary: Option<JobRepository>,
    /// The job's further repositories ([`JobRepositories::extra`]): when the primary runs in the
    /// lane's tree, each gets its tree as the primary does, else the job start waits. Empty for a
    /// job in one repository.
    pub extra: Vec<JobRepository>,
    /// The lanes of the table at their effective counts.
    pub table_lanes: Vec<LaneId>,
    pub save_max_file_bytes: u64,
    pub forbidden: Forbidden,
    pub git: Git,
    pub leases: SecondTreeLeases,
    /// The task's branch sync with its remote, when it applies (a remote authority with
    /// `github_lanes.enabled` on, and a repository with a URL); `None` cuts the run branch from
    /// the local task branch as before.
    pub sync: Option<RunSync>,
}

/// What a lane job's start syncs before its run branch is cut ([`branch_sync::run_start`]).
#[derive(Clone, Debug)]
pub struct RunSync {
    pub target: branch_sync::SyncTarget,
    pub task_id: String,
}

/// Syncs the task branch of `primary` with its remote and points its run branch's start at the
/// commit [`branch_sync::run_start`] chose: the task's work-in-progress snapshot when one descends
/// from the branch's tip, else that tip. A branch neither here nor on the remote keeps the start.
///
/// A refusal maps to a wait reason, as every other start refusal of a lane job does: an
/// environment failure (no remote, a rate limit, a worktree in the way) is
/// [`WaitReason::Environment`], retried at the next pass; diverged branches
/// ([`FailureReason::PushRejected`]) need a person to reconcile them, so they are
/// [`WaitReason::Failed`], which the wait graph shows as waiting on a person, and the lane tries
/// again at each pass until the branches are reconciled. Nothing is overwritten either way.
async fn sync_run_start(sync: &RunSync, primary: &mut JobRepository) -> Result<(), WaitReason> {
    let started = branch_sync::run_start(&sync.target, &sync.task_id, &primary.add_from).await;
    match started {
        Ok(Some(start)) => {
            if start.start != start.task_tip {
                log::info!(
                    "lanes: the run of {} starts at its snapshot {}",
                    sync.task_id,
                    start.start
                );
            }
            primary.start = start.start;
            Ok(())
        }
        Ok(None) => Ok(()),
        Err(error) if error.reason == FailureReason::PushRejected => Err(WaitReason::Failed(
            format!("branch sync of {}: {}", sync.task_id, error.message),
        )),
        Err(error) => Err(WaitReason::Environment(format!(
            "branch sync of {}: {error}",
            sync.task_id
        ))),
    }
}

/// Prepares a lane job: makes the lane's locations, resolves its environment and named
/// directories, then, when the binding lists the job's repository as a persistent tree, saves the
/// work the last run left there and resets the tree onto the job's run branch
/// ([`start_job_trees`]), so the run works in the lane's tree; otherwise the run gets a fresh run
/// worktree with the lane's environment and directories. Any failure is an environment wait.
pub fn prepare_lane_job(
    request: LaneJobRequest,
    cx: &mut App,
) -> Task<Result<JobSetup, WaitReason>> {
    let LaneJobRequest {
        prepare,
        profile,
        binding,
        values,
        profile_env,
        primary,
        extra,
        table_lanes,
        save_max_file_bytes,
        forbidden,
        git,
        leases,
        sync,
    } = request;
    let lane = prepare.lane.clone();
    let preparing = prepare_lane(prepare, profile, cx);
    cx.spawn(async move |cx| {
        let locations = preparing.await?.locations;
        let lane_dirs: BTreeMap<String, PathBuf> = locations
            .items
            .iter()
            .filter_map(|item| match &item.place {
                Place::Dir { name, base: false } => Some((name.clone(), item.path.clone())),
                _ => None,
            })
            .collect();
        let tip_values = TokenValues {
            repo: primary
                .as_ref()
                .map(|primary| primary.name.clone())
                .unwrap_or_default(),
            dirs: locations.dir_values(&[]),
            ..values.clone()
        };
        let env = match &binding {
            Some(binding) => tip_env(binding, &tip_values, &profile_env)
                .map_err(|error| WaitReason::Environment(format!("{lane}: {error}")))?,
            None => profile_env.clone(),
        };
        let in_lane_tree = primary
            .filter(|primary| lane_tree(&locations, &primary.name, false).is_ok())
            .zip(binding);
        let Some((mut primary, binding)) = in_lane_tree else {
            return Ok(JobSetup {
                env,
                lane_dirs,
                ..JobSetup::default()
            });
        };
        // The repository's common git directory, read in the person's own checkout: the run
        // trusts it, so git never runs by discovery in the lane's tree.
        let common_dir = crate::lane_git::common_dir(&git, &primary.repository)
            .await
            .map_err(|error| WaitReason::Environment(format!("{lane}: {error}")))?;
        if let Some(sync) = &sync {
            primary = cx
                .background_spawn({
                    let sync = sync.clone();
                    async move {
                        sync_run_start(&sync, &mut primary).await?;
                        Ok::<_, WaitReason>(primary)
                    }
                })
                .await?;
        }
        let start = JobStart {
            locations: locations.clone(),
            table_lanes,
            primary,
            extra,
            save_max_file_bytes,
            forbidden: forbidden.clone(),
        };
        let started = cx
            .background_spawn(async move {
                let fresh = async |repository: &JobRepository| -> Result<PathBuf, String> {
                    Err(format!(
                        "{} has no lane tree; a fresh tree beside a lane tree is not made",
                        repository.name
                    ))
                };
                start_job_trees(&git, &start, &leases, &fresh).await
            })
            .await?;
        for (repo, saved) in &started.saved {
            log::info!(
                "lanes: {lane} saved the work left in its tree of {repo}: {}",
                saved.history()
            );
        }
        let setup = LaneTreeSetup {
            binding,
            locations,
            values,
            profile: profile_env,
            forbidden,
            second_checked: started.second_checked(),
        };
        Ok(
            JobSetup::in_lane_tree(started.trees, common_dir, env, lane_dirs)
                .with_lane_trees(setup),
        )
    })
}
