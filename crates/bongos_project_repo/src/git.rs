//! A runner over the `git` binary. Every call runs with `GIT_TERMINAL_PROMPT=0`, so a missing
//! credential fails instead of waiting for input, and without the inherited variables that point
//! git at another repository (`GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE` and the like).

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

pub use bongos_git::GitError;

mod command;
mod objects;
mod rebase;
mod refs;
mod remote;

#[cfg(test)]
pub(crate) use command::refuse_job_written_repository_with;
pub use rebase::RebaseOutcome;
pub use remote::{PushFailure, RefSwap, classify_push_failure};

pub const DEFAULT_IDENTITY_NAME: &str = "bongos";
pub const DEFAULT_IDENTITY_EMAIL: &str = "bongos@localhost";

/// Who a commit made by bongos is by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub name: String,
    pub email: String,
}

impl Default for Identity {
    fn default() -> Self {
        Self {
            name: DEFAULT_IDENTITY_NAME.to_string(),
            email: DEFAULT_IDENTITY_EMAIL.to_string(),
        }
    }
}

/// A commit id.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CommitId(pub String);

/// A tree id.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TreeId(pub String);

/// The tree to read: a commit's, or a tree object directly.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TreeRef {
    Commit(CommitId),
    Tree(TreeId),
}

impl TreeRef {
    /// The object name git resolves to the tree.
    pub fn treeish(&self) -> &str {
        match self {
            TreeRef::Commit(CommitId(id)) | TreeRef::Tree(TreeId(id)) => id,
        }
    }
}

/// One file of a tree, as `git ls-tree -r` lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeEntry {
    pub mode: String,
    /// `blob`, or `commit` for a submodule.
    pub kind: String,
    pub object: String,
    /// Relative to the tree's root, `/`-separated.
    pub path: String,
}

/// One commit of a first-parent listing, as `git rev-list --parents --timestamp` prints it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedCommit {
    pub id: String,
    /// The committer time, in seconds since the epoch.
    pub committed_at: i64,
    /// Every parent, the first one first.
    pub parents: Vec<String>,
}

/// A located git binary.
#[derive(Clone, Debug)]
pub struct Git {
    binary: PathBuf,
    isolated: bool,
    job_roots: JobRootsSource,
    /// Configuration every command gets, as `-c key=value` before its arguments.
    config: Vec<(String, String)>,
    /// Environment variables every command gets, after the isolation ones.
    envs: Vec<(OsString, OsString)>,
    /// A secret variable every command gets; `Debug` never shows its value.
    secret: Option<(OsString, bongos_redact::SecretValue)>,
}

/// The job roots registry a [`Git`] consults: the process's, or one given by a test.
#[derive(Clone, Default)]
struct JobRootsSource(Option<std::sync::Arc<util::job_roots::JobRoots>>);

impl std::fmt::Debug for JobRootsSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let source = if self.0.is_some() { "given" } else { "process" };
        formatter.write_str(source)
    }
}

impl JobRootsSource {
    fn contains(&self, path: &Path) -> bool {
        match &self.0 {
            Some(roots) => roots.contains(path),
            None => util::job_roots::contains(path),
        }
    }
}

impl Git {
    /// Finds git on the `PATH` of this process.
    pub fn locate() -> Result<Self, GitError> {
        which::which("git")
            .map(Self::at)
            .map_err(|_| GitError::GitMissing)
    }

    /// Finds git in the directories of `path`, a `PATH`-style list. Lets a caller look up git
    /// without reading or changing the environment of the process.
    pub fn locate_in(path: &OsStr) -> Result<Self, GitError> {
        which::which_in("git", Some(path), ".")
            .map(Self::at)
            .map_err(|_| GitError::GitMissing)
    }

    /// A runner for the binary at `binary`.
    pub fn at(binary: PathBuf) -> Self {
        Self {
            binary,
            isolated: false,
            job_roots: JobRootsSource::default(),
            config: Vec::new(),
            envs: Vec::new(),
            secret: None,
        }
    }

    /// The git binary this runs.
    pub fn binary(&self) -> &Path {
        &self.binary
    }

    /// Whether this ignores the user's and the system's git configuration.
    pub fn is_isolated(&self) -> bool {
        self.isolated
    }

    /// Ignores the user's and the system's git configuration, for tests.
    pub fn isolated(mut self) -> Self {
        self.isolated = true;
        self
    }

    /// Sets the configuration `key` to `value` for every command, given as `-c key=value` before
    /// its arguments (`credential.helper`, for one). Error texts show it, so it holds no secret.
    pub fn config(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.config.push((key.into(), value.into()));
        self
    }

    /// Sets the environment variable `key` to `value` for every command, after the isolation
    /// variables, so it wins over them.
    pub fn env(mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        self.envs
            .push((key.as_ref().to_owned(), value.as_ref().to_owned()));
        self
    }

    /// Sets the secret variable `name` to `value` for every command, so a credential helper git
    /// starts can read it. The value goes into no argument, error text or `Debug` output.
    pub fn secret_env(mut self, name: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        let value = bongos_redact::SecretValue::new(value.as_ref().to_string_lossy());
        self.secret = Some((name.as_ref().to_owned(), value));
        self
    }

    /// Decides what lies inside a job root with `roots` instead of the process's registry, for
    /// tests.
    #[cfg(test)]
    pub(crate) fn with_job_roots(
        mut self,
        roots: std::sync::Arc<util::job_roots::JobRoots>,
    ) -> Self {
        self.job_roots = JobRootsSource(Some(roots));
        self
    }

    /// Makes `directory` (which must exist) a repository whose first branch is `branch`.
    pub async fn init_repo(&self, directory: &Path, branch: &str) -> Result<(), GitError> {
        self.run(directory, &["init", "-q", "-b", branch]).await?;
        Ok(())
    }

    /// Stages everything in `directory` and commits it, returning the new commit's id.
    pub async fn commit_all(
        &self,
        directory: &Path,
        message: &str,
        identity: &Identity,
    ) -> Result<String, GitError> {
        self.run(directory, &["add", "-A"]).await?;
        let args = [
            "-c".to_string(),
            format!("user.name={}", identity.name),
            "-c".to_string(),
            format!("user.email={}", identity.email),
            "-c".to_string(),
            "commit.gpgsign=false".to_string(),
            "commit".to_string(),
            "-q".to_string(),
            "--allow-empty".to_string(),
            "-m".to_string(),
            message.to_string(),
        ];
        self.run_os(directory, args.into_iter().map(OsString::from).collect())
            .await?;
        self.rev_parse(directory, "HEAD").await
    }

    /// Whether the checkout at `directory` has no uncommitted change, untracked files included.
    pub async fn is_clean(&self, directory: &Path) -> Result<bool, GitError> {
        Ok(self
            .run(
                directory,
                &["status", "--porcelain", "--untracked-files=all"],
            )
            .await?
            .is_empty())
    }

    /// Brings the index and files of the checkout at `directory` to its `HEAD` after the branch
    /// moved forward under it, removing the files the new commit no longer has.
    pub async fn update_checkout(&self, directory: &Path) -> Result<(), GitError> {
        self.run(directory, &["read-tree", "--reset", "-u", "HEAD"])
            .await?;
        Ok(())
    }

    /// Commits what is uncommitted in the checkout at `directory` as `identity`; `None` when
    /// there was nothing to commit.
    pub async fn commit_if_dirty(
        &self,
        directory: &Path,
        message: &str,
        identity: &Identity,
    ) -> Result<Option<String>, GitError> {
        if self.is_clean(directory).await? {
            return Ok(None);
        }
        self.run(directory, &["add", "-A"]).await?;
        self.run_as(directory, identity, &["commit", "-q", "-m", message])
            .await?;
        Ok(Some(self.rev_parse(directory, "HEAD").await?))
    }
}

/// Whether `branch` is a branch name `git check-ref-format --branch` would accept, judged here
/// without running git, and one git could never read as an option, a refspec, a range, a
/// revision expression or a full reference: not empty, no leading `-` or `.`, no `:`, `..`,
/// `//`, `@{`, white space or control byte, none of `~ ^ ? * [ \`, no component that starts with
/// `.` or ends in `.lock`, no trailing `/` or `.`, and neither `HEAD`, `@` nor a name under
/// `refs/`.
pub fn is_valid_branch_name(branch: &str) -> bool {
    const FORBIDDEN: &[char] = &['~', '^', '?', '*', '[', '\\', ':'];
    !branch.is_empty()
        && branch != "HEAD"
        && branch != "@"
        && !branch.starts_with('-')
        && !branch.starts_with('/')
        && !branch.starts_with("refs/")
        && !branch.ends_with('/')
        && !branch.ends_with('.')
        && !branch.contains("..")
        && !branch.contains("//")
        && !branch.contains("@{")
        && !branch
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
        && !branch.contains(FORBIDDEN)
        && branch
            .split('/')
            .all(|component| !component.starts_with('.') && !component.ends_with(".lock"))
}
