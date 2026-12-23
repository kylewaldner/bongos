//! Landing work on a branch-owning group's branch through a compare-and-swap, made by [`land`].
//!
//! A landing merges a source branch (a leaf task's branch, or a run's branch) into the group
//! branch on the remote, never rebasing and never rewriting the source branch. Each attempt:
//!
//! 1. fetches the group branch's head `H` from the remote (a fetch that fails is
//!    [`LandOutcome::RemoteUnreachable`], and nothing is written);
//! 2. makes a temporary git worktree of the repository, detached at `H`, in a directory of its
//!    own under the run's directory, and merges the source branch's head into it with
//!    `git merge --no-ff`, so the merge commit has `H` as its first parent and the source head as
//!    its second; a conflict aborts the merge and is [`LandOutcome::Conflict`];
//! 3. runs the leaf's landing checks ([`LandingChecksRun`]) on the merged tree (a run branch lands
//!    with none); a failure is [`LandOutcome::CheckFailed`] and nothing is pushed;
//! 4. removes the temporary worktree, then pushes the merge commit as the group branch through a
//!    lease on `H` ([`bongos_project_repo::Git::push_branch_cas`]). A lease another landing beat
//!    (the group branch moved since the fetch) is a lost race: the next attempt fetches the new
//!    head, merges again on it and reruns the checks.
//!
//! The temporary worktree is removed on every outcome. No lock file or marker is written: the
//! lease is the only coordination, so two engines landing at once both land, one after the other.
//!
//! A leaf's result is written only once its merge is on the remote: `kind = "branch"`,
//! `state = "merged"`, no URL, with [`Landed`] naming the group branch, the commit and the time.
//! A run branch's landing writes no result.

use std::fmt;
use std::path::{Path, PathBuf};

use bongos_project_repo::{
    DEFAULT_IDENTITY_EMAIL, DEFAULT_IDENTITY_NAME, Git, PushFailure, is_valid_branch_name,
};
use bongos_work_model::commands::{Context, Outcome, set_result};
use bongos_work_model::store::WorkTree;
use bongos_work_model::{Extra, Landed, ResultKind, ResultState, TaskResult, Timestamp};
use bongos_workflow_model::FailureReason;
use futures::future::BoxFuture;

use crate::group_branch::{GroupBranchError, GroupRepo};

/// What the history entries of a landing's result writes name as their author.
pub const AUTHOR: &str = "group-landing";

/// The branch a landing merges into the group branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LandSource {
    /// A leaf task's branch: its landing checks run on the merged tree, and its result is written
    /// once the merge is on the remote.
    Leaf { task: String, branch: String },
    /// A run's branch: it lands with no checks, and no result is written.
    RunBranch { branch: String },
}

impl LandSource {
    /// The source's local branch.
    pub fn branch(&self) -> &str {
        match self {
            Self::Leaf { branch, .. } | Self::RunBranch { branch } => branch,
        }
    }
}

/// Runs a leaf's landing checks on a merged tree.
pub trait LandingChecksRun: Send + Sync {
    /// Runs the checks in `tree`, a work tree of the merge; `Err` describes what failed.
    fn run<'a>(&'a self, tree: &'a Path) -> BoxFuture<'a, Result<(), String>>;
}

/// Writes a landed leaf's result. The app's writer queues [`landed_command`] on the work store
/// ([`crate::WorkStore::write`]), as the pull request watch writes its verdicts.
pub trait LandingResultWriter: Send + Sync {
    /// Writes `result` as the result of the task `task`; `Err` says why it was not written.
    fn write<'a>(&'a self, task: &'a str, result: TaskResult) -> BoxFuture<'a, Result<(), String>>;
}

/// One landing, for [`land`].
pub struct LandRequest<'a> {
    /// The checkout the landing runs from and the remote that holds the group branch. The source
    /// branch is read from the checkout's local branches.
    pub repo: &'a GroupRepo,
    pub source: LandSource,
    /// The group branch on the remote.
    pub group_branch: &'a str,
    /// How many lost races the landing tolerates: each lost race up to `retries` is followed by
    /// another attempt on the new head, and the loss after that halts it. With `retries = 1`, the
    /// first loss retries once and the second loss is [`LandOutcome::Halted`].
    pub retries: u32,
    pub checks: &'a dyn LandingChecksRun,
    pub writer: &'a dyn LandingResultWriter,
    /// The run's directory; each attempt's temporary worktree is made in a new directory in it,
    /// and removed before the attempt ends.
    pub run_directory: &'a Path,
    /// The time a leaf's result records as when it landed.
    pub now: Timestamp,
}

/// How a landing ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LandOutcome {
    /// The source is in the group branch at `commit`, the group branch's head on the remote: the
    /// merge commit this landing pushed, or (`recovered`) the merge commit of an earlier landing that
    /// is already in the group branch, when that landing pushed but its result was not written.
    Landed { commit: String, recovered: bool },
    /// The merge conflicted in `files`; nothing was pushed.
    Conflict { files: Vec<String> },
    /// A landing check failed on the merged tree; nothing was pushed.
    CheckFailed(String),
    /// More races were lost than the landing tolerates; nothing was pushed by it.
    Halted(String),
    /// The source branch has no commits of its own to land.
    NothingToLand(String),
    /// The remote could not be reached; nothing was pushed or written.
    RemoteUnreachable(String),
    /// The remote refused the credentials or the permission.
    Denied(String),
    /// The merge is on the remote at `commit`, but the leaf's result could not be written. A
    /// later landing of the same leaf writes it without pushing again.
    Unrecorded { commit: String, message: String },
    /// Anything else, with what went wrong (a bad name, a missing source branch, a git failure).
    Failed(String),
}

impl fmt::Display for LandOutcome {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Landed { commit, .. } => write!(formatter, "landed at {commit}"),
            Self::Conflict { files } => {
                write!(formatter, "the merge conflicted in {}", files.join(", "))
            }
            Self::CheckFailed(message) => write!(formatter, "a landing check failed: {message}"),
            Self::RemoteUnreachable(message) => write!(formatter, "remote unreachable: {message}"),
            Self::Denied(message) => write!(formatter, "remote denied access: {message}"),
            Self::Unrecorded { commit, message } => write!(
                formatter,
                "landed at {commit}, but the result was not written: {message}"
            ),
            Self::Halted(message) | Self::NothingToLand(message) | Self::Failed(message) => {
                formatter.write_str(message)
            }
        }
    }
}

/// The failure reason of a group branch write that lost more races than it tolerates (a landing,
/// an update or a give-back [`LandOutcome::Halted`]): other writes kept moving the branch.
pub const CONTENTION_REASON: FailureReason = FailureReason::LandingContended;

impl LandOutcome {
    /// The failure reason of an outcome that is a failure; `None` for a landing, a recovered
    /// landing and one with nothing to land.
    pub fn failure_reason(&self) -> Option<FailureReason> {
        match self {
            Self::Landed { .. } | Self::NothingToLand(_) => None,
            Self::Conflict { .. } => Some(FailureReason::MergeConflict),
            Self::CheckFailed(_) => Some(FailureReason::ChecksNotSatisfied),
            Self::Halted(_) => Some(CONTENTION_REASON),
            Self::RemoteUnreachable(_) => Some(FailureReason::RemoteUnreachable),
            Self::Denied(_) => Some(FailureReason::PermissionDenied),
            Self::Unrecorded { .. } => Some(FailureReason::ServiceUnavailable),
            Self::Failed(_) => Some(FailureReason::WorktreeUnavailable),
        }
    }
}

/// The result a leaf that landed in `into` at `commit` holds: a merged branch, landed at `at`.
pub fn landed_result(into: &str, commit: &str, at: Timestamp) -> TaskResult {
    let mut result = TaskResult {
        kind: ResultKind::Branch,
        url: None,
        state: Some(ResultState::Merged),
        urls: Vec::new(),
        extra: Extra::new(),
    };
    result.set_landed(Some(Landed {
        into: into.to_string(),
        commit: commit.to_string(),
        at,
    }));
    result
}

/// The command that writes `result` as the result of the task `task`, through `set_result`.
pub fn landed_command(
    task: String,
    result: TaskResult,
) -> impl Fn(&WorkTree, &Context) -> Outcome + Send + 'static {
    move |tree, ctx| set_result(tree, ctx, &task, result.clone())
}

/// Lands `request.source` on the group branch (see the module documentation).
///
/// Before merging, the fetched head `H` is compared with the source head `S`:
/// - `S` not reachable from `H`: it is merged.
/// - `S` reachable from `H`, and some merge commit on `H`'s first-parent chain has `S` as its
///   second parent: a landing merged it already (its result may not have been written). Nothing is
///   merged or pushed; a leaf's result is written with that merge commit, and the outcome is
///   [`LandOutcome::Landed`] with `recovered` set.
/// - `S` reachable from `H` otherwise (`S` is `H`, a former head, or a commit that came in some
///   other way): the source has no commits the group branch lacks, so it is
///   [`LandOutcome::NothingToLand`].
pub async fn land(request: LandRequest<'_>) -> LandOutcome {
    let repo = request.repo;
    let group = request.group_branch;
    let branch = request.source.branch();
    for (what, value) in [
        ("group branch", group),
        ("source branch", branch),
        ("remote", repo.remote.as_str()),
    ] {
        if !is_valid_branch_name(value) {
            return LandOutcome::Failed(format!("not a {what} name: {value:?}"));
        }
    }
    let source_ref = format!("refs/heads/{branch}^{{commit}}");
    let source = match repo
        .git
        .run(
            &repo.directory,
            &["rev-parse", "--verify", "--quiet", &source_ref],
        )
        .await
    {
        Ok(source) if !source.is_empty() => source,
        _ => {
            return LandOutcome::Failed(format!(
                "there is no local branch {branch} to land into {group}"
            ));
        }
    };
    let mut losses = 0u32;
    loop {
        let head = match repo.fetch(group).await {
            Ok(head) => head,
            Err(error) => return from_group_error(error),
        };
        if repo.git.is_ancestor(&repo.directory, &source, &head).await {
            return match landing_merge(repo, &source, &head).await {
                Ok(Some(merge)) => finish(&request, merge, true).await,
                Ok(None) => LandOutcome::NothingToLand(format!(
                    "nothing to land: {branch} has no commits that {group} lacks"
                )),
                Err(outcome) => outcome,
            };
        }
        let merged = match merge_and_check(&request, &head, &source).await {
            Ok(merged) => merged,
            Err(outcome) => return outcome,
        };
        #[cfg(any(test, feature = "test-support"))]
        if let Some(hook) = &repo.before_push {
            hook();
        }
        let pushed = repo
            .git
            .push_branch_cas(
                &repo.directory,
                &repo.remote,
                group,
                &merged,
                Some(&head),
                (repo.timeout)(),
            )
            .await;
        let message =
            |failure: &PushFailure| format!("pushing {group} to {} failed: {failure}", repo.remote);
        match pushed {
            Ok(()) => return finish(&request, merged, false).await,
            Err(PushFailure::Stale) => {
                losses += 1;
                if losses > request.retries {
                    return LandOutcome::Halted(format!(
                        "landing into {group} lost {losses} races"
                    ));
                }
            }
            Err(failure @ PushFailure::Unreachable) => {
                return LandOutcome::RemoteUnreachable(message(&failure));
            }
            Err(failure @ PushFailure::Denied) => return LandOutcome::Denied(message(&failure)),
            Err(failure @ PushFailure::Other(_)) => return LandOutcome::Failed(message(&failure)),
        }
    }
}

/// Writes a leaf's result once its source is in the group branch at `commit`.
async fn finish(request: &LandRequest<'_>, commit: String, recovered: bool) -> LandOutcome {
    if let LandSource::Leaf { task, .. } = &request.source {
        let result = landed_result(request.group_branch, &commit, request.now);
        if let Err(message) = request.writer.write(task, result).await {
            return LandOutcome::Unrecorded { commit, message };
        }
    }
    LandOutcome::Landed { commit, recovered }
}

/// The merge commit on the first-parent chain of `head` that has `source` as its second parent
/// (the shape of a landing's own merge), if there is one.
async fn landing_merge(
    repo: &GroupRepo,
    source: &str,
    head: &str,
) -> Result<Option<String>, LandOutcome> {
    let merges = repo
        .git
        .run(
            &repo.directory,
            &["log", "--first-parent", "--merges", "--format=%H %P", head],
        )
        .await
        .map_err(|error| LandOutcome::Failed(format!("reading the history of {head}: {error}")))?;
    Ok(merges.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        let merge = fields.next()?;
        (fields.nth(1) == Some(source)).then(|| merge.to_string())
    }))
}

/// Merges `source` onto `head` in a temporary worktree and runs a leaf's checks there; the merge
/// commit. The worktree is removed whatever happened.
async fn merge_and_check(
    request: &LandRequest<'_>,
    head: &str,
    source: &str,
) -> Result<String, LandOutcome> {
    let repo = request.repo;
    let failed = |doing: &str, error: &dyn fmt::Display| {
        LandOutcome::Failed(format!(
            "{doing} for landing into {}: {error}",
            request.group_branch
        ))
    };
    let scratch = Scratch::add(repo, request.run_directory, "landing-", head)
        .await
        .map_err(|(doing, error)| failed(doing, &error))?;
    let merged = merge_in(request, scratch.path(), source).await;
    scratch.remove(repo).await;
    merged
}

/// A temporary worktree of a group repository, detached at a commit, in a new directory of its
/// own. [`Scratch::remove`] removes it, its directory and git's record of it.
pub(crate) struct Scratch {
    directory: tempfile::TempDir,
    path: PathBuf,
    shown: String,
}

impl Scratch {
    /// A new worktree of `repo` detached at `head`, in a new directory named from `prefix` in
    /// `run_directory`. `Err` says what was being done and what failed.
    pub(crate) async fn add(
        repo: &GroupRepo,
        run_directory: &Path,
        prefix: &str,
        head: &str,
    ) -> Result<Self, (&'static str, String)> {
        std::fs::create_dir_all(run_directory)
            .map_err(|error| ("making the run directory", error.to_string()))?;
        let directory = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in(run_directory)
            .map_err(|error| ("making a scratch directory", error.to_string()))?;
        let path = directory.path().to_path_buf();
        let Some(shown) = path.to_str().map(str::to_string) else {
            return Err((
                "making a scratch directory",
                format!("{} is not valid UTF-8", path.display()),
            ));
        };
        // Best effort: a stale record of a removed scratch worktree must not block the add.
        if let Err(error) = repo.git.run(&repo.directory, &["worktree", "prune"]).await {
            log::warn!("group branch: pruning worktree records: {error}");
        }
        let scratch = Self {
            directory,
            path,
            shown,
        };
        let added = repo
            .git
            .run(
                &repo.directory,
                &[
                    "-c",
                    "core.hooksPath=/dev/null",
                    "worktree",
                    "add",
                    "--quiet",
                    "--detach",
                    &scratch.shown,
                    head,
                ],
            )
            .await;
        match added {
            Ok(_) => Ok(scratch),
            Err(error) => {
                scratch.remove(repo).await;
                Err(("making a scratch worktree", error.to_string()))
            }
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Removes the worktree, its directory and git's record of it.
    pub(crate) async fn remove(self, repo: &GroupRepo) {
        let shown = self.shown;
        let removed = repo
            .git
            .run(&repo.directory, &["worktree", "remove", "--force", &shown])
            .await;
        if let Err(error) = self.directory.close() {
            log::warn!("group branch: removing the scratch directory {shown}: {error}");
        }
        if removed.is_err()
            && let Err(error) = repo.git.run(&repo.directory, &["worktree", "prune"]).await
        {
            log::warn!("group branch: pruning the scratch worktree {shown}: {error}");
        }
    }
}

/// Why [`merge_no_ff`] made no merge commit.
pub(crate) enum MergeFailure {
    /// The merge conflicted in these files; it was aborted.
    Conflict(Vec<String>),
    /// The merge failed otherwise; it was aborted.
    Merge(String),
    /// The merge commit could not be read back.
    Read(String),
}

/// Merges `source` into the worktree `tree` with a merge commit (`git merge --no-ff`) titled
/// `message`; the merge commit. A failed merge is aborted, leaving `tree` at its head.
pub(crate) async fn merge_no_ff(
    git: &Git,
    tree: &Path,
    source: &str,
    message: &str,
) -> Result<String, MergeFailure> {
    let name = format!("user.name={DEFAULT_IDENTITY_NAME}");
    let email = format!("user.email={DEFAULT_IDENTITY_EMAIL}");
    let merged = git
        .run(
            tree,
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "commit.gpgsign=false",
                "-c",
                &name,
                "-c",
                &email,
                "merge",
                "--no-ff",
                "--no-edit",
                "--quiet",
                "-m",
                message,
                source,
            ],
        )
        .await;
    if let Err(error) = merged {
        let files: Vec<String> = git
            .run(tree, &["diff", "--name-only", "--diff-filter=U"])
            .await
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .filter(|file| !file.is_empty())
            .collect();
        if let Err(abort) = git.run(tree, &["merge", "--abort"]).await {
            log::warn!("group branch: aborting the merge of {source}: {abort}");
        }
        if files.is_empty() {
            return Err(MergeFailure::Merge(error.to_string()));
        }
        return Err(MergeFailure::Conflict(files));
    }
    git.run(tree, &["rev-parse", "--verify", "HEAD^{commit}"])
        .await
        .map_err(|error| MergeFailure::Read(error.to_string()))
}

/// The merge of `source` into the worktree `tree` (detached at the group head), then the checks.
async fn merge_in(
    request: &LandRequest<'_>,
    tree: &Path,
    source: &str,
) -> Result<String, LandOutcome> {
    let group = request.group_branch;
    let branch = request.source.branch();
    let message = format!("Land {branch} into {group}");
    let commit = merge_no_ff(&request.repo.git, tree, source, &message)
        .await
        .map_err(|failure| match failure {
            MergeFailure::Conflict(files) => LandOutcome::Conflict { files },
            MergeFailure::Merge(error) => {
                LandOutcome::Failed(format!("merging {branch} into {group} failed: {error}"))
            }
            MergeFailure::Read(error) => LandOutcome::Failed(format!(
                "reading the merge of {branch} into {group}: {error}"
            )),
        })?;
    if let LandSource::Leaf { .. } = request.source {
        request
            .checks
            .run(tree)
            .await
            .map_err(LandOutcome::CheckFailed)?;
    }
    Ok(commit)
}

fn from_group_error(error: GroupBranchError) -> LandOutcome {
    match error {
        GroupBranchError::RemoteUnreachable(message) => LandOutcome::RemoteUnreachable(message),
        GroupBranchError::Denied(message) => LandOutcome::Denied(message),
        other => LandOutcome::Failed(other.to_string()),
    }
}

#[cfg(test)]
#[path = "group_landing_tests.rs"]
mod tests;
