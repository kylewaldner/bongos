//! The branch a branch-owning group's tasks share on the remote, made once by [`ensure`].
//!
//! [`ensure`] fetches the group branch when the remote has it and adopts it as it is: nothing is
//! pushed and no group record is read, so whoever made it first (another engine, another machine)
//! wins. When the remote has none, the fetched head of the default branch is pushed as the group
//! branch through an absent lease ([`Git::push_branch_cas`] with no expected value), so of two
//! creators racing only one push lands; the other's is stale, and it fetches and adopts the
//! branch that won. A remote that cannot be reached creates nothing.

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use bongos_project_repo::{Git, PushFailure, is_valid_branch_name};
use futures::FutureExt as _;
use futures::future::BoxFuture;

/// Makes the future a remote operation gives up at; it never resolves when none is set.
pub type Timeout = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

/// The repository a group branch is ensured in: a checkout, the remote (by name) it shares the
/// branch through, and how long a remote operation may take.
#[derive(Clone)]
pub struct GroupRepo {
    pub(crate) git: Git,
    pub(crate) directory: PathBuf,
    pub(crate) remote: String,
    pub(crate) timeout: Timeout,
    /// Runs between the fetch and the push (of a new branch, or of a landing), for tests that
    /// lose the race.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) before_push: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl fmt::Debug for GroupRepo {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GroupRepo")
            .field("directory", &self.directory)
            .field("remote", &self.remote)
            .finish()
    }
}

impl GroupRepo {
    /// The checkout `directory` run by `git`, sharing its group branches through the remote
    /// named `remote`, with no time limit.
    pub fn new(git: Git, directory: impl Into<PathBuf>, remote: impl Into<String>) -> Self {
        Self {
            git,
            directory: directory.into(),
            remote: remote.into(),
            timeout: Arc::new(|| futures::future::pending().boxed()),
            #[cfg(any(test, feature = "test-support"))]
            before_push: None,
        }
    }

    /// The repository with every remote operation given up when a future of `timeout` resolves.
    pub fn with_timeout(mut self, timeout: Timeout) -> Self {
        self.timeout = timeout;
        self
    }

    /// The repository with `hook` run between each fetch and the push after it, for tests that
    /// lose the race.
    #[cfg(any(test, feature = "test-support"))]
    pub fn before_push(mut self, hook: impl Fn() + Send + Sync + 'static) -> Self {
        self.before_push = Some(Arc::new(hook));
        self
    }

    /// The remote's branches among `branches`, as (branch, object id).
    async fn remote_heads(
        &self,
        branches: &[&str],
    ) -> Result<Vec<(String, String)>, GroupBranchError> {
        let patterns: Vec<String> = branches.iter().map(|branch| head_ref(branch)).collect();
        let patterns: Vec<&str> = patterns.iter().map(String::as_str).collect();
        let listed = self
            .git
            .list_remote_refs(&self.directory, &self.remote, &patterns, (self.timeout)())
            .await
            .map_err(|failure| self.remote_failure("listing the branches of", failure))?;
        Ok(listed
            .into_iter()
            .filter_map(|(reference, oid)| {
                let branch = reference.strip_prefix("refs/heads/")?;
                branches
                    .contains(&branch)
                    .then(|| (branch.to_string(), oid))
            })
            .collect())
    }

    /// Whether the remote has the branch `name`, by `git ls-remote`. A name git would not take as
    /// a branch name is an error before git runs.
    pub async fn branch_exists(&self, name: &str) -> Result<bool, GroupBranchError> {
        if !is_valid_branch_name(name) {
            return Err(GroupBranchError::InvalidName {
                what: "branch",
                name: name.to_string(),
            });
        }
        Ok(!self.remote_heads(&[name]).await?.is_empty())
    }

    /// Fetches `branch` of the remote into its remote-tracking ref here; the commit it is at.
    pub(crate) async fn fetch(&self, branch: &str) -> Result<String, GroupBranchError> {
        let tracking = format!("refs/remotes/{}/{branch}", self.remote);
        let refspec = format!("+{}:{tracking}", head_ref(branch));
        self.git
            .fetch_refspecs(&self.directory, &self.remote, &[refspec], (self.timeout)())
            .await
            .map_err(|error| {
                GroupBranchError::RemoteUnreachable(format!(
                    "fetching {branch} from {} failed: {error}",
                    self.remote
                ))
            })?;
        let commit = format!("{tracking}^{{commit}}");
        self.git
            .run(
                &self.directory,
                &["rev-parse", "--verify", "--quiet", &commit],
            )
            .await
            .map_err(|error| {
                GroupBranchError::Failed(format!("reading the fetched {branch}: {error}"))
            })
    }

    /// Fetches `branch` of the remote as it is now; the commit it is at. A branch the remote does
    /// not have, or a remote that cannot be reached, is an error.
    pub async fn fetch_head(&self, branch: &str) -> Result<String, GroupBranchError> {
        if !is_valid_branch_name(branch) {
            return Err(GroupBranchError::InvalidName {
                what: "branch",
                name: branch.to_string(),
            });
        }
        self.fetch(branch).await
    }

    /// Whether `commit` (a full object id) is `head` or one of its ancestors here. Anything that
    /// is not an object id is not contained, so it never reaches git as an option.
    pub async fn contains(&self, commit: &str, head: &str) -> bool {
        let object_id = |text: &str| {
            matches!(text.len(), 40 | 64) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
        };
        object_id(commit)
            && object_id(head)
            && self.git.is_ancestor(&self.directory, commit, head).await
    }

    fn remote_failure(&self, doing: &str, failure: PushFailure) -> GroupBranchError {
        let message = format!("{doing} {} failed: {failure}", self.remote);
        match failure {
            PushFailure::Unreachable => GroupBranchError::RemoteUnreachable(message),
            PushFailure::Denied => GroupBranchError::Denied(message),
            PushFailure::Stale | PushFailure::Other(_) => GroupBranchError::Failed(message),
        }
    }
}

/// Why [`ensure`] made no group branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupBranchError {
    /// A name git would not take as a branch (or remote) name, or could read as something else;
    /// refused before git runs.
    InvalidName { what: &'static str, name: String },
    /// The remote could not be reached to read, fetch or push; nothing was created.
    RemoteUnreachable(String),
    /// The remote refused the credentials or the permission.
    Denied(String),
    /// The remote has neither the group branch nor the default branch to make it from.
    DefaultBranchMissing(String),
    /// Anything else, with what went wrong.
    Failed(String),
}

impl fmt::Display for GroupBranchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidName { what, name } => write!(formatter, "not a {what} name: {name:?}"),
            Self::RemoteUnreachable(message) => write!(formatter, "remote unreachable: {message}"),
            Self::Denied(message) => write!(formatter, "remote denied access: {message}"),
            Self::DefaultBranchMissing(message) | Self::Failed(message) => {
                formatter.write_str(message)
            }
        }
    }
}

impl std::error::Error for GroupBranchError {}

/// Makes sure the remote of `repo` has the group branch `name`, and returns the commit it is at,
/// fetched here. A branch the remote has already is adopted as it is (no group record is read and
/// nothing is pushed). Otherwise the fetched head of `default_branch` is pushed as `name` through
/// an absent lease; a lease another creator beat is followed by a fetch of the branch that won.
pub async fn ensure(
    repo: &GroupRepo,
    name: &str,
    default_branch: &str,
) -> Result<String, GroupBranchError> {
    for (what, value) in [
        ("group branch", name),
        ("default branch", default_branch),
        ("remote", repo.remote.as_str()),
    ] {
        if !is_valid_branch_name(value) {
            return Err(GroupBranchError::InvalidName {
                what,
                name: value.to_string(),
            });
        }
    }
    let heads = repo.remote_heads(&[name, default_branch]).await?;
    let listed = |branch: &str| {
        heads
            .iter()
            .find(|(listed, _)| listed == branch)
            .map(|(_, oid)| oid.clone())
    };
    if listed(name).is_some() {
        return repo.fetch(name).await;
    }
    if listed(default_branch).is_none() {
        return Err(GroupBranchError::DefaultBranchMissing(format!(
            "{} has neither the group branch {name} nor the default branch {default_branch} to \
             make it from",
            repo.remote
        )));
    }
    let head = repo.fetch(default_branch).await?;
    #[cfg(any(test, feature = "test-support"))]
    if let Some(hook) = &repo.before_push {
        hook();
    }
    let pushed = repo
        .git
        .push_branch_cas(
            &repo.directory,
            &repo.remote,
            name,
            &head,
            None,
            (repo.timeout)(),
        )
        .await;
    match pushed {
        Ok(()) => repo.fetch(name).await,
        Err(PushFailure::Stale) => {
            // Another creator made it first: its branch is the group's.
            if repo.remote_heads(&[name]).await?.is_empty() {
                return Err(GroupBranchError::Failed(format!(
                    "pushing {name} to {} was refused as stale, yet the remote has no {name}",
                    repo.remote
                )));
            }
            repo.fetch(name).await
        }
        Err(failure) => Err(repo.remote_failure(&format!("pushing {name} to"), failure)),
    }
}

fn head_ref(branch: &str) -> String {
    format!("refs/heads/{branch}")
}

#[cfg(test)]
#[path = "group_branch_tests.rs"]
mod tests;
