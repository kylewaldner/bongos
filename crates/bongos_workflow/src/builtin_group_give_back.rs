//! The shipped `group-give-back` program node: lands a group run's branch (the branch of the run's
//! own tree) on its group branch on the remote ([`group_landing::land`] with
//! [`LandSource::RunBranch`]): a merge commit on the group head, pushed through a lease on it, with
//! no landing checks. It is a group run's merge node ([`crate::task_link::has_group_give_back`]).
//!
//! It writes no result and never marks the group done: a group's result is its finish's to write.
//!
//! Its output `result` is `given-back` (with the merge commit as `commit`) or `up-to-date` when
//! there was nothing to land: the run made no commits of its own, or an earlier try already
//! pushed them and the run did not end (then `commit` is that try's merge). Each lease admits one
//! push per head, so a give-back that loses its race to another write (a landing, an update)
//! fetches the new head and merges again, up to the landing retry bound; past it the try fails as
//! [`FailureReason::LandingContended`] with nothing pushed. An unreachable remote fails it as
//! [`FailureReason::RemoteUnreachable`] (an environment failure) with nothing pushed; a conflict
//! with what landed meanwhile as [`FailureReason::MergeConflict`].
//!
//! `with` keys, all optional and all expanded first, as `group-update` takes them:
//! `group_branch`, `retries` and `remote` ([`crate::builtin_group_update`]).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use bongos_project_repo::Git;
use bongos_work::group_branch::GroupRepo;
use bongos_work::group_landing::{
    self, LandOutcome, LandRequest, LandSource, LandingChecksRun, LandingResultWriter,
};
use bongos_work_model::TaskResult;
use bongos_workflow_model::{Failure, FailureReason, NodeKey};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use serde_json::{Value, json};

use crate::builtin_group_update::{DEFAULT_RETRIES, GroupTarget, follow_retries};
use crate::builtin_nodes::{BuiltinNode, BuiltinNodes, BuiltinStart};
use crate::builtin_run::{Tries, binding, failure};
use crate::runtime::Finish;

/// The `use` name of the node.
pub const GROUP_GIVE_BACK_USE: &str = crate::task_link::GROUP_GIVE_BACK_USE;

/// Registers the `group-give-back` built-in in the global registry; the default retry bound
/// follows the `task_groups.landing_retries` setting.
pub fn register(cx: &mut gpui::App) {
    let git = match Git::locate() {
        Ok(git) => git,
        Err(error) => {
            log::warn!("workflows: no git for the group-give-back built-in: {error}");
            return;
        }
    };
    let node = GroupGiveBackNode::new(git);
    follow_retries(node.retries.clone(), cx);
    BuiltinNodes::register(GROUP_GIVE_BACK_USE, Arc::new(node), cx);
}

/// What a try needs, read at its start.
struct Plan {
    repo: GroupRepo,
    run_branch: String,
    group_branch: String,
    retries: u32,
    scratch: PathBuf,
}

/// The `group-give-back` built-in.
pub struct GroupGiveBackNode {
    git: Git,
    /// The retry bound of a group that names none.
    retries: Arc<AtomicU32>,
    /// Runs between each fetch of the group branch and the push after it, for tests that lose the
    /// race.
    #[cfg(test)]
    before_push: Option<Arc<dyn Fn() + Send + Sync>>,
    tries: Tries,
}

impl GroupGiveBackNode {
    pub fn new(git: Git) -> Self {
        Self {
            git,
            retries: Arc::new(AtomicU32::new(DEFAULT_RETRIES)),
            #[cfg(test)]
            before_push: None,
            tries: Tries::default(),
        }
    }

    /// The retry bound of a group that names none, instead of the setting.
    pub fn with_default_retries(self, retries: u32) -> Self {
        self.retries.store(retries, Ordering::SeqCst);
        self
    }

    #[cfg(test)]
    pub(crate) fn before_push(mut self, hook: impl Fn() + Send + Sync + 'static) -> Self {
        self.before_push = Some(Arc::new(hook));
        self
    }

    #[cfg(test)]
    pub(crate) fn wait_finished(&self, count: usize) -> Vec<Finish> {
        self.tries.wait_for(count)
    }

    fn plan(&self, start: &BuiltinStart<'_>) -> Result<Plan, Failure> {
        let binding = binding(start)?;
        let target = GroupTarget::read(start, self.retries.load(Ordering::SeqCst))?;
        let run_branch = binding.worktree.branch.trim().to_string();
        if run_branch.is_empty() {
            return Err(failure(
                FailureReason::WorktreeUnavailable,
                start.key,
                "the run's tree is on no branch to give back",
            ));
        }
        // Git runs from the trusted checkout `start_group` set, never the run's tree: the run's
        // agent wrote that tree, so a crafted `.git` there could run code or redirect pushes.
        let directory = binding.checkout.worktree.clone().ok_or_else(|| {
            failure(
                FailureReason::WorktreeUnavailable,
                start.key,
                "the group run has no trusted checkout to give its branch back from",
            )
        })?;
        let repo = GroupRepo::new(self.git.clone(), directory, target.remote);
        #[cfg(test)]
        let repo = match &self.before_push {
            Some(hook) => {
                let hook = hook.clone();
                repo.before_push(move || hook())
            }
            None => repo,
        };
        Ok(Plan {
            repo,
            run_branch,
            group_branch: target.group_branch,
            retries: target.retries,
            scratch: target.scratch,
        })
    }
}

/// A run branch lands with no checks.
struct NoChecks;

impl LandingChecksRun for NoChecks {
    fn run<'a>(&'a self, _tree: &'a Path) -> BoxFuture<'a, Result<(), String>> {
        futures::future::ready(Ok(())).boxed()
    }
}

/// A run branch's landing writes no result; this refuses any that is asked of it.
struct NoResult;

impl LandingResultWriter for NoResult {
    fn write<'a>(
        &'a self,
        task: &'a str,
        _result: TaskResult,
    ) -> BoxFuture<'a, Result<(), String>> {
        futures::future::ready(Err(format!(
            "a give-back writes no result, and was asked to write one for {task}"
        )))
        .boxed()
    }
}

/// The try's result or failure for `outcome`.
pub(crate) fn finish_value(key: &NodeKey, outcome: &LandOutcome) -> Result<Value, Failure> {
    match outcome {
        LandOutcome::Landed {
            commit,
            recovered: false,
        } => Ok(json!({ "result": "given-back", "commit": commit })),
        LandOutcome::Landed {
            commit,
            recovered: true,
        } => Ok(json!({ "result": "up-to-date", "commit": commit })),
        LandOutcome::NothingToLand(_) => Ok(json!({ "result": "up-to-date" })),
        LandOutcome::Conflict { .. }
        | LandOutcome::CheckFailed(_)
        | LandOutcome::Halted(_)
        | LandOutcome::RemoteUnreachable(_)
        | LandOutcome::Denied(_)
        | LandOutcome::Unrecorded { .. }
        | LandOutcome::Failed(_) => Err(failure(
            outcome
                .failure_reason()
                .unwrap_or(FailureReason::WorktreeUnavailable),
            key,
            outcome.to_string(),
        )),
    }
}

fn run(plan: &Plan, key: &NodeKey) -> Result<Value, Failure> {
    let outcome = futures::executor::block_on(group_landing::land(LandRequest {
        repo: &plan.repo,
        source: LandSource::RunBranch {
            branch: plan.run_branch.clone(),
        },
        group_branch: &plan.group_branch,
        retries: plan.retries,
        checks: &NoChecks,
        writer: &NoResult,
        run_directory: &plan.scratch,
        now: bongos_work_model::now(),
    }));
    finish_value(key, &outcome)
}

impl BuiltinNode for GroupGiveBackNode {
    fn start(&self, start: BuiltinStart<'_>) -> Result<(), Failure> {
        let plan = self.plan(&start)?;
        let key = start.key.clone();
        let id = (start.run.to_string(), key.clone(), start.try_number);
        self.tries.spawn(id, move |_, _| run(&plan, &key))
    }

    fn poll(&self) -> Vec<Finish> {
        self.tries.poll()
    }

    fn stop(&self, tries: &[(String, NodeKey)]) {
        self.tries.stop(tries);
    }
}
