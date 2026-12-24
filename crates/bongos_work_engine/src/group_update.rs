//! Bringing a branch-owning group's branch up to date with the default branch, made by [`update`].
//!
//! An update merges the default branch into the group branch on the remote with a merge commit,
//! never rebasing and never rewriting either branch. Each attempt:
//!
//! 1. fetches the default branch's head `D` and the group branch's head `H` from the remote (a
//!    fetch that fails is [`UpdateOutcome::RemoteUnreachable`], and nothing is written);
//! 2. when `D` is reachable from `H` the group branch is up to date: nothing is merged or pushed
//!    ([`UpdateOutcome::UpToDate`]). A group branch just made from the default branch is, and so is
//!    one whose earlier update was pushed but not recorded (the caller records it now);
//! 3. otherwise makes a temporary git worktree of the repository detached at `H`, in a directory of
//!    its own under the run's directory, and merges `D` into it with `git merge --no-ff`, so the
//!    merge commit has `H` as its first parent and `D` as its second; a conflict aborts the merge
//!    and is [`UpdateOutcome::Conflict`], with nothing pushed;
//! 4. removes the temporary worktree, then pushes the merge commit as the group branch through a
//!    lease on `H` ([`bongos_project_repo::Git::push_branch_cas`]). A lease another writer beat (a
//!    landing moved the group branch since the fetch) is a lost race: the next attempt fetches
//!    again and merges on the new head.
//!
//! The temporary worktree is removed on every outcome. Only the group branch is ever pushed: no
//! leaf branch is read or written, and no task's record (its `base_sha` included) is touched.

use std::fmt;
use std::path::Path;

use bongos_project_repo::{PushFailure, is_valid_branch_name};
use bongos_work_model::groups;
use bongos_workflow_model::FailureReason;

use crate::group_branch::{GroupBranchError, GroupRepo};
use crate::group_landing::{CONTENTION_REASON, MergeFailure, Scratch, merge_no_ff};

/// One update of a group branch, for [`update`].
pub struct UpdateRequest<'a> {
    /// The checkout the update runs from and the remote that holds both branches.
    pub repo: &'a GroupRepo,
    /// The group branch on the remote.
    pub group_branch: &'a str,
    /// The branch the group branch follows on the remote.
    pub default_branch: &'a str,
    /// How many lost races the update tolerates: each lost race up to `retries` is followed by
    /// another attempt on the new head, and the loss after that halts it. With `retries = 1`, the
    /// first loss retries once and the second loss is [`UpdateOutcome::Halted`].
    pub retries: u32,
    /// The run's directory; each attempt's temporary worktree is made in a new directory in it,
    /// and removed before the attempt ends.
    pub run_directory: &'a Path,
}

/// How an update ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateOutcome {
    /// The group branch already holds the default branch's head; nothing was pushed.
    UpToDate,
    /// The default branch was merged in: `oid` is the merge commit, now the group branch's head on
    /// the remote.
    Merged { oid: String },
    /// The merge conflicted in `files`; nothing was pushed.
    Conflict { files: Vec<String> },
    /// More races were lost than the update tolerates; nothing was pushed by it.
    Halted(String),
    /// The remote could not be reached; nothing was pushed.
    RemoteUnreachable(String),
    /// The remote refused the credentials or the permission.
    Denied(String),
    /// Anything else, with what went wrong (a bad name, a git failure).
    Failed(String),
}

impl fmt::Display for UpdateOutcome {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UpToDate => formatter.write_str("up to date"),
            Self::Merged { oid } => write!(formatter, "merged at {oid}"),
            Self::Conflict { files } => {
                write!(formatter, "the merge conflicted in {}", files.join(", "))
            }
            Self::RemoteUnreachable(message) => write!(formatter, "remote unreachable: {message}"),
            Self::Denied(message) => write!(formatter, "remote denied access: {message}"),
            Self::Halted(message) | Self::Failed(message) => formatter.write_str(message),
        }
    }
}

impl UpdateOutcome {
    /// The failure reason of an outcome that is a failure: a halt is the reason of a landing that
    /// lost its races ([`CONTENTION_REASON`]), an unreachable remote the environment failure
    /// [`FailureReason::RemoteUnreachable`]. `None` for an update that left the branch current.
    pub fn failure_reason(&self) -> Option<FailureReason> {
        match self {
            Self::UpToDate | Self::Merged { .. } => None,
            Self::Conflict { .. } => Some(FailureReason::MergeConflict),
            Self::Halted(_) => Some(CONTENTION_REASON),
            Self::RemoteUnreachable(_) => Some(FailureReason::RemoteUnreachable),
            Self::Denied(_) => Some(FailureReason::PermissionDenied),
            Self::Failed(_) => Some(FailureReason::WorktreeUnavailable),
        }
    }

    /// The outcome as the group's run record keeps it ([`groups::update_ended`]).
    pub fn recorded(&self) -> groups::UpdateOutcome {
        match self {
            Self::UpToDate => groups::UpdateOutcome::UpToDate,
            Self::Merged { .. } => groups::UpdateOutcome::Merged,
            Self::Conflict { .. } => groups::UpdateOutcome::Conflicted,
            other => groups::UpdateOutcome::Failed {
                reason: other.to_string(),
            },
        }
    }
}

/// Brings `request.group_branch` up to date with `request.default_branch` (see the module
/// documentation).
pub async fn update(request: UpdateRequest<'_>) -> UpdateOutcome {
    let repo = request.repo;
    let group = request.group_branch;
    let default = request.default_branch;
    for (what, value) in [
        ("group branch", group),
        ("default branch", default),
        ("remote", repo.remote.as_str()),
    ] {
        if !is_valid_branch_name(value) {
            return UpdateOutcome::Failed(format!("not a {what} name: {value:?}"));
        }
    }
    let mut losses = 0u32;
    loop {
        let base = match repo.fetch(default).await {
            Ok(base) => base,
            Err(error) => return from_group_error(error),
        };
        let head = match repo.fetch(group).await {
            Ok(head) => head,
            Err(error) => return from_group_error(error),
        };
        if repo.git.is_ancestor(&repo.directory, &base, &head).await {
            return UpdateOutcome::UpToDate;
        }
        let merged = match merge_default(&request, &head, &base).await {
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
            Ok(()) => return UpdateOutcome::Merged { oid: merged },
            Err(PushFailure::Stale) => {
                losses += 1;
                if losses > request.retries {
                    return UpdateOutcome::Halted(format!("updating {group} lost {losses} races"));
                }
            }
            Err(failure @ PushFailure::Unreachable) => {
                return UpdateOutcome::RemoteUnreachable(message(&failure));
            }
            Err(failure @ PushFailure::Denied) => return UpdateOutcome::Denied(message(&failure)),
            Err(failure @ PushFailure::Other(_)) => {
                return UpdateOutcome::Failed(message(&failure));
            }
        }
    }
}

/// Merges `base` into `head` in a temporary worktree; the merge commit. The worktree is removed
/// whatever happened.
async fn merge_default(
    request: &UpdateRequest<'_>,
    head: &str,
    base: &str,
) -> Result<String, UpdateOutcome> {
    let repo = request.repo;
    let group = request.group_branch;
    let default = request.default_branch;
    let scratch = Scratch::add(repo, request.run_directory, "update-", head)
        .await
        .map_err(|(doing, error)| {
            UpdateOutcome::Failed(format!("{doing} for updating {group}: {error}"))
        })?;
    let message = format!("Update {group} from {default}");
    let merged = merge_no_ff(&repo.git, scratch.path(), base, &message)
        .await
        .map_err(|failure| match failure {
            MergeFailure::Conflict(files) => UpdateOutcome::Conflict { files },
            MergeFailure::Merge(error) => {
                UpdateOutcome::Failed(format!("merging {default} into {group} failed: {error}"))
            }
            MergeFailure::Read(error) => UpdateOutcome::Failed(format!(
                "reading the merge of {default} into {group}: {error}"
            )),
        });
    scratch.remove(repo).await;
    merged
}

fn from_group_error(error: GroupBranchError) -> UpdateOutcome {
    match error {
        GroupBranchError::RemoteUnreachable(message) => UpdateOutcome::RemoteUnreachable(message),
        GroupBranchError::Denied(message) => UpdateOutcome::Denied(message),
        other => UpdateOutcome::Failed(other.to_string()),
    }
}

#[cfg(test)]
#[path = "group_update_tests.rs"]
mod tests;
