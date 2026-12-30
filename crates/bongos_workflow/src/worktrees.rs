//! Run and branch worktrees (feature 20, D11). A run works in its own worktree on its own branch,
//! made from the head of the task branch; fan-out branches get theirs from the run branch. Nothing
//! here writes the task worktree or the user's checkout: git runs there only to read, and to add
//! worktrees and branches. Only [`crate::builtin_merge`] writes the task branch.
//!
//! Git runs as a subprocess through the shared git layer (`bongos_git`); the `git` crate has no merge API.

use std::ffi::OsString;
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::process::Output;
use std::time::{Duration, SystemTime};

use bongos_confine::safe_git::{SafeGit, linked_git_dir_from_record};
use bongos_git::{EnvPolicy, GitCommand};
use bongos_work::group_branch::{GroupBranchError, GroupRepo, ensure as ensure_group_branch};
use bongos_work_model::TaskFile;
use bongos_workflow_model::record::{EndState, Lifecycle};

use crate::WorkflowsSettings;

/// The refusal for a task that has no worktree or branch yet.
pub const NOT_STARTED: &str = "start the task first (task: start)";

/// The directory, under the repository, that holds run worktrees when `workflows.worktrees_dir`
/// is null. It sits inside `.bongos-worktrees`, which task worktrees already use, and the leading
/// dot cannot collide with a task slug.
pub const DEFAULT_RUNS_DIR: &str = ".bongos-worktrees/.runs";

const MIB: u64 = 1024 * 1024;

/// Runs git. Production uses [`Git::new`] with the user's git; tests add an isolated
/// environment with [`Git::env`].
#[derive(Clone, Debug)]
pub struct Git {
    binary: PathBuf,
    envs: Vec<(OsString, OsString)>,
}

impl Git {
    pub fn new(binary: impl Into<PathBuf>) -> Self {
        Self {
            binary: binary.into(),
            envs: Vec::new(),
        }
    }

    /// Adds an environment variable to every git this runs.
    pub fn env(mut self, key: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.envs.push((key.into(), value.into()));
        self
    }

    /// The project repository's git runner on the same binary, for the calls that go through it
    /// (the group branch's [`ensure_group_branch`]). It carries no environment of its own, so an
    /// isolated configuration (`GIT_CONFIG_GLOBAL` or `GIT_CONFIG_NOSYSTEM`, as tests set) is
    /// carried as its isolation; other variables are not needed by those calls.
    pub fn project_git(&self) -> bongos_project_repo::Git {
        let git = bongos_project_repo::Git::at(self.binary.clone());
        let isolated = self.envs.iter().any(|(key, _)| {
            key == "GIT_CONFIG_GLOBAL" || key == "GIT_CONFIG_NOSYSTEM" || key == "GIT_CONFIG_SYSTEM"
        });
        if isolated { git.isolated() } else { git }
    }

    /// Runs git with `args` in `directory` and returns its whole output, whatever the exit status.
    /// Replace refs are ignored (`GIT_NO_REPLACE_OBJECTS`): a program node may write `refs/`.
    pub async fn output(&self, directory: &Path, args: &[&str]) -> Result<Output, GitError> {
        let mut command = GitCommand::new(&self.binary, &EnvPolicy::PLAIN);
        command.current_dir(directory).args(args);
        // The caller's variables are applied after the policy, so they win.
        for (key, value) in &self.envs {
            command.env(key, value);
        }
        // A call dropped on a timeout (a behind fetch) must not orphan its git children.
        command
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|error| GitError {
                args: args.join(" "),
                message: error.to_string(),
            })
    }

    /// Runs git with `args` in `directory` and returns its trimmed output, or its error output as
    /// the error.
    pub async fn run(&self, directory: &Path, args: &[&str]) -> Result<String, GitError> {
        let output = self.output(directory, args).await?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
        } else {
            Err(GitError {
                args: args.join(" "),
                message: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            })
        }
    }

    /// [`Git::output`] in a tree with an explicit git directory: the command is built by
    /// [`SafeGit`], so git never discovers its repository from a `.git` in the tree. A job tree
    /// also gets the job tree protections (no hook, driver or external diff the tree could name).
    pub async fn output_at(&self, at: At<'_>, args: &[&str]) -> Result<Output, GitError> {
        let error = |message: String| GitError {
            args: args.join(" "),
            message,
        };
        let mut command = self
            .safe_at(at, args.first() == Some(&"merge"))
            .command(args)
            .await
            .map_err(|refusal| error(format!("{refusal:#}")))?;
        command
            .output()
            .await
            .map_err(|failure| error(failure.to_string()))
    }

    /// The [`SafeGit`] [`Git::output_at`] builds its commands with, for commands that may start
    /// git inside a gitlink (`merge`) when `may_enter_gitlinks` is set.
    pub(crate) fn safe_at(&self, at: At<'_>, may_enter_gitlinks: bool) -> SafeGit {
        let mut safe = SafeGit::new(at.git_dir, at.directory).binary(&self.binary);
        for (key, value) in &self.envs {
            safe = safe.env(key, value);
        }
        if at.job {
            safe = safe.untrusted_tree();
            // Only a merge can start git inside a gitlink; a command that cannot skips the walk.
            if !may_enter_gitlinks {
                safe = safe.allow_nested_repositories();
            }
        }
        safe
    }

    /// [`Git::run`] in a tree with an explicit git directory; see [`Git::output_at`].
    pub async fn run_at(&self, at: At<'_>, args: &[&str]) -> Result<String, GitError> {
        let output = self.output_at(at, args).await?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
        } else {
            Err(GitError {
                args: args.join(" "),
                message: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            })
        }
    }

    /// Whether the worktree at `at` has uncommitted changes, untracked files included.
    pub async fn is_dirty(&self, at: At<'_>) -> Result<bool, GitError> {
        let status = self
            .run_at(at, &["status", "--porcelain", "--untracked-files=normal"])
            .await?;
        Ok(!status.is_empty())
    }

    /// The files of the worktree at `at` with uncommitted changes, untracked files included (each
    /// one, not its directory), relative to the worktree's root.
    pub async fn changed_paths(&self, at: At<'_>) -> Result<Vec<PathBuf>, GitError> {
        let args = [
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=all",
        ];
        let output = self.output_at(at, &args).await?;
        if !output.status.success() {
            return Err(GitError {
                args: args.join(" "),
                message: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        Ok(output
            .stdout
            .split(|byte| *byte == 0)
            .filter_map(|entry| entry.get(3..).filter(|path| !path.is_empty()))
            .map(|path| PathBuf::from(String::from_utf8_lossy(path).into_owned()))
            .collect())
    }

    /// Merges `args` (a `git merge` command line after `merge`) in the worktree `at`. On a conflict
    /// it lists the unmerged files, runs `git merge --abort` and returns them; every branch stays
    /// as it was before the merge.
    pub(crate) async fn merge_or_abort(&self, at: At<'_>, args: &[&str]) -> Result<(), MergeError> {
        let mut command = vec!["merge"];
        command.extend_from_slice(args);
        let output = self.output_at(at, &command).await?;
        if output.status.success() {
            return Ok(());
        }
        let unmerged = self
            .run_at(at, &["diff", "--name-only", "--diff-filter=U"])
            .await
            .unwrap_or_default();
        let files: Vec<String> = unmerged
            .lines()
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect();
        // Abort whenever a merge is in progress, conflict or not, so nothing is left half done.
        let in_progress = self
            .run_at(at, &["rev-parse", "-q", "--verify", "MERGE_HEAD"])
            .await
            .is_ok();
        if in_progress || !files.is_empty() {
            self.run_at(at, &["merge", "--abort"]).await?;
        }
        if files.is_empty() {
            Err(MergeError::Git(GitError {
                args: command.join(" "),
                message: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            }))
        } else {
            Err(MergeError::Conflict(files))
        }
    }
}

/// A worktree and the git directory bongos recorded for it, which every host git command in it
/// names explicitly (see [`Git::output_at`]). The git directory comes from the caller's own record
/// of the tree, never from a `.git` in it.
#[derive(Clone, Copy, Debug)]
pub struct At<'a> {
    pub git_dir: &'a Path,
    pub directory: &'a Path,
    /// Whether a job may have written the tree: a run or branch worktree. The task worktree is
    /// the user's own and keeps the user's hooks and drivers.
    pub job: bool,
}

impl RunWorktree {
    /// The run worktree (or, for a branch's record, its branch worktree) as a job tree.
    pub fn at(&self) -> At<'_> {
        At {
            git_dir: &self.git_dir,
            directory: &self.path,
            job: true,
        }
    }
}

/// The common git directory of the linked git directory `git_dir`, from its `commondir` file; a
/// git directory without one is its own common directory.
pub(crate) fn common_dir_of(git_dir: &Path) -> Result<PathBuf, String> {
    // A tree with no repository of the run's (a snapshot, a work directory, a tree that is gone)
    // records no git directory; nothing is read relative to the working directory for it.
    if git_dir.as_os_str().is_empty() {
        return Err("no git directory is recorded".to_string());
    }
    let common = match std::fs::read_to_string(git_dir.join("commondir")) {
        Ok(text) => git_dir.join(text.trim_end_matches(['\n', '\r'])),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => git_dir.to_path_buf(),
        Err(error) => return Err(format!("{}: {error}", git_dir.display())),
    };
    common
        .canonicalize()
        .map_err(|error| format!("{}: {error}", common.display()))
}

/// The main checkout of the repository whose run worktree has the git directory `git_dir`, without
/// reading any tree.
pub(crate) fn repository_of(git_dir: &Path) -> Result<PathBuf, String> {
    let common = common_dir_of(git_dir)?;
    Ok(match common.file_name() {
        Some(name) if name == ".git" => common.parent().map(Path::to_path_buf).unwrap_or(common),
        _ => common,
    })
}

/// The git directory of the task worktree `task_tree`, trusted only as the common directory of the
/// run's own git directory `run_git_dir` says: a linked worktree of it ([`linked_git_dir_from_record`])
/// or its main checkout, whose `.git` directory is that common directory itself.
pub(crate) fn task_git_dir(task_tree: &Path, run_git_dir: &Path) -> Result<PathBuf, String> {
    let common = common_dir_of(run_git_dir)?;
    let gitlink = task_tree.join(".git");
    let main_checkout = std::fs::symlink_metadata(&gitlink)
        .is_ok_and(|metadata| metadata.file_type().is_dir())
        && gitlink.canonicalize().ok().as_ref() == Some(&common);
    if main_checkout {
        return Ok(common);
    }
    linked_git_dir_from_record(task_tree, &common).map_err(|error| format!("{error:#}"))
}

/// The git directory of the linked worktree just created at `path`, read with git itself before any
/// job ran there.
pub(crate) async fn read_git_dir(git: &Git, path: &Path) -> Result<PathBuf, GitError> {
    let text = git
        .run(path, &["rev-parse", "--path-format=absolute", "--git-dir"])
        .await?;
    Ok(PathBuf::from(text))
}

/// A git command that failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("git {args} failed: {message}")]
pub struct GitError {
    pub args: String,
    pub message: String,
}

/// Why a merge did not happen.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MergeError {
    /// The merge conflicted on these files and was aborted.
    #[error("merge conflict in {}", .0.join(", "))]
    Conflict(Vec<String>),
    #[error(transparent)]
    Git(#[from] GitError),
}

/// Why a run or branch worktree was not created.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WorktreeError {
    /// The task has no worktree or branch.
    #[error("{NOT_STARTED}")]
    NotStarted,
    /// The disk holding the run worktrees has less free space than the setting asks.
    #[error(
        "only {free_mb} MB free on the disk holding {}; workflows.min_free_disk_mb asks for {min_mb} MB",
        .location.display()
    )]
    LowDiskSpace {
        location: PathBuf,
        free_mb: u64,
        min_mb: u64,
    },
    #[error("creating {}: {message}", .path.display())]
    Io { path: PathBuf, message: String },
    /// A group run's branch could not be read from the remote ([`create_group_run`]); nothing
    /// was made.
    #[error("{0}")]
    Remote(GroupBranchError),
    #[error(transparent)]
    Git(#[from] GitError),
}

/// The remote a group run's branch is fetched from. Fixed: a workflow whose built-in nodes name
/// another remote (`with.remote`) is not honored at start, only by those nodes.
pub const GROUP_REMOTE: &str = "origin";

/// The default branch of the remote of `repo` as the checkout last learned it (`origin/HEAD`),
/// else `main`.
async fn remote_default_branch(git: &Git, repo: &Path) -> String {
    let head = format!("refs/remotes/{GROUP_REMOTE}/HEAD");
    git.run(repo, &["symbolic-ref", "--quiet", "--short", &head])
        .await
        .ok()
        .and_then(|name| {
            name.trim()
                .strip_prefix(&format!("{GROUP_REMOTE}/"))
                .map(str::to_string)
        })
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "main".to_string())
}

/// Creates the run worktree of attempt `attempt` of the group run `run_id` of the branch group
/// `slug`, in the repository checkout `repo`: a new branch ([`run_branch_name`] of the group
/// branch) cut from the group branch as `origin` has it, freshly fetched (the remote-only cut of a
/// branch group: a local branch of that name is never read), checked out at
/// `<runs dir>/<slug>-<short>-<attempt>/run`. A remote that cannot be reached or that has no such
/// branch makes nothing ([`WorktreeError::Remote`]); so does a disk with less than
/// `workflows.min_free_disk_mb` free. The checkout is only read, and fetched into.
pub async fn create_group_run(
    git: &Git,
    repo: &Path,
    slug: &str,
    group_branch: &str,
    run_id: &str,
    attempt: u32,
    settings: &WorkflowsSettings,
    free_space: &dyn Fn(&Path) -> Option<u64>,
) -> Result<RunWorktree, WorktreeError> {
    if !repo.is_dir() {
        return Err(WorktreeError::NotStarted);
    }
    if !bongos_project_repo::is_valid_branch_name(group_branch) {
        return Err(WorktreeError::Remote(GroupBranchError::InvalidName {
            what: "group branch",
            name: group_branch.to_string(),
        }));
    }
    let repository = repository_root(git, repo).await?;
    let runs = runs_dir(&repository, settings.worktrees_dir.as_deref());
    check_free_space(&runs, settings.min_free_disk_mb, free_space)?;
    // The group branch is made on the remote, from the default branch, when no job or leaf has
    // needed it before; a branch the remote has is adopted as it is.
    let default_branch = remote_default_branch(git, repo).await;
    let group_repo = GroupRepo::new(git.project_git(), repo, GROUP_REMOTE);
    ensure_group_branch(&group_repo, group_branch, &default_branch)
        .await
        .map_err(WorktreeError::Remote)?;
    let head_ref = format!("refs/heads/{group_branch}");
    let listed = git
        .run(repo, &["ls-remote", "--heads", GROUP_REMOTE, &head_ref])
        .await
        .map_err(|error| {
            WorktreeError::Remote(GroupBranchError::RemoteUnreachable(format!(
                "listing the branches of {GROUP_REMOTE} failed: {}",
                error.message
            )))
        })?;
    if !listed
        .lines()
        .any(|line| line.split_whitespace().nth(1) == Some(head_ref.as_str()))
    {
        return Err(WorktreeError::Remote(GroupBranchError::Failed(format!(
            "{GROUP_REMOTE} has no group branch {group_branch} to start the group run from; \
             nothing was started"
        ))));
    }
    let tracking = format!("refs/remotes/{GROUP_REMOTE}/{group_branch}");
    let refspec = format!("+{head_ref}:{tracking}");
    git.run(
        repo,
        &["fetch", "--quiet", "--no-tags", GROUP_REMOTE, &refspec],
    )
    .await
    .map_err(|error| {
        WorktreeError::Remote(GroupBranchError::RemoteUnreachable(format!(
            "fetching {group_branch} from {GROUP_REMOTE} failed: {}",
            error.message
        )))
    })?;
    let head = git
        .run(
            repo,
            &["rev-parse", "--verify", &format!("{tracking}^{{commit}}")],
        )
        .await
        .map_err(|error| {
            WorktreeError::Remote(GroupBranchError::Failed(format!(
                "reading the fetched {group_branch}: {}",
                error.message
            )))
        })?;
    let run_dir = run_dir(&runs, slug, run_id, attempt);
    let path = run_worktree_path(&run_dir);
    let branch = run_branch_name(group_branch, run_id, attempt);
    add_worktree(git, Added::From(repo), &run_dir, &path, &branch, &head).await?;
    let git_dir = read_git_dir(git, &path).await?;
    Ok(RunWorktree {
        run_dir,
        path,
        branch,
        git_dir,
    })
}

/// What a run worktree is made from: the task's slug, worktree and branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskCheckout {
    pub slug: String,
    pub worktree: Option<PathBuf>,
    pub branch: Option<String>,
}

impl TaskCheckout {
    pub fn from_task(slug: impl Into<String>, task: &TaskFile) -> Self {
        Self {
            slug: slug.into(),
            worktree: task.worktree.as_ref().map(PathBuf::from),
            branch: task.branch.clone(),
        }
    }
}

/// A worktree made for a run or one of its fan-out branches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunWorktree {
    /// The directory of the run attempt, `<dir>/<task slug>-<short>-<attempt>`.
    pub run_dir: PathBuf,
    pub path: PathBuf,
    pub branch: String,
    /// The worktree's linked git directory, read when the worktree was made and before any job ran
    /// there. Host git names it explicitly and never discovers one from the tree's `.git`.
    pub git_dir: PathBuf,
}

impl RunWorktree {
    /// The tree of a run whose start waits for its preflight: nothing is made yet.
    pub fn pending() -> Self {
        Self {
            run_dir: PathBuf::new(),
            path: PathBuf::new(),
            branch: String::new(),
            git_dir: PathBuf::new(),
        }
    }
}

/// The last 8 hex digits of a run id.
pub fn short_id(run_id: &str) -> String {
    let hex: Vec<char> = run_id
        .chars()
        .filter(char::is_ascii_hexdigit)
        .map(|digit| digit.to_ascii_lowercase())
        .collect();
    hex[hex.len().saturating_sub(8)..].iter().collect()
}

/// `<task branch>-run-<short>-<attempt>`.
pub fn run_branch_name(task_branch: &str, run_id: &str, attempt: u32) -> String {
    format!("{task_branch}-run-{}-{attempt}", short_id(run_id))
}

/// `<run branch>-<node>-<index>`: flat, because a ref `a/b` cannot coexist with `a/b/c`.
pub fn fan_out_branch_name(run_branch: &str, node: &str, index: u32) -> String {
    format!("{run_branch}-{node}-{index}")
}

/// The directory holding run worktrees: `workflows.worktrees_dir`, else
/// `<repo>/.bongos-worktrees/.runs`. `~` expands to the home directory and a relative path is
/// resolved against `repository`.
pub fn runs_dir(repository: &Path, worktrees_dir: Option<&Path>) -> PathBuf {
    runs_dir_with_home(repository, worktrees_dir, paths::home_dir())
}

/// [`runs_dir`] with the home directory given, so `clear finished` and its tests choose it.
fn runs_dir_with_home(repository: &Path, worktrees_dir: Option<&Path>, home: &Path) -> PathBuf {
    match worktrees_dir {
        Some(dir) => {
            let dir = dir.strip_prefix(".").unwrap_or(dir);
            match dir.strip_prefix("~") {
                Ok(rest) => home.join(rest),
                Err(_) => repository.join(dir),
            }
        }
        None => repository.join(DEFAULT_RUNS_DIR),
    }
}

/// The directory under a run directory that holds the scratch directories of program nodes:
/// `scratch/<node>/<branch>/<pass>-<try>`.
pub const SCRATCH_DIR: &str = "scratch";

/// The directory in a node's scratch directory that `TMPDIR` points at.
pub const SCRATCH_TMP_DIR: &str = "tmp";

/// Refuses a runs directory that `clear finished` must never remove from: a relative one, one with
/// a `..`, the filesystem root, or the home directory or the repository or any directory above
/// either (an empty `workflows.worktrees_dir`, `.` and `./` resolve to the repository).
fn refuse_runs_dir(runs: &Path, repository: &Path, home: &Path) -> Result<(), String> {
    let refused = !runs.is_absolute()
        || runs
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        || runs.parent().is_none()
        || home.starts_with(runs)
        || repository.starts_with(runs);
    if refused {
        Err(format!(
            "the runs directory {} is the filesystem root, the home directory, the repository or \
             above one of them; check workflows.worktrees_dir",
            runs.display()
        ))
    } else {
        Ok(())
    }
}

/// `path` with every symlink resolved, or `path` itself when it does not exist.
fn canonical_or_same(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Checks that `recorded`, as a run.toml recorded it, is exactly the run directory [`create_run`]
/// made for attempt `attempt` of run `run_id` of task `task_slug`: `run_dir(runs_dir(repository,
/// worktrees_dir), ...)`. `repository` is the main checkout of the task's own worktree, never one
/// derived from the record. The runs directory is refused when it is the filesystem root, the home
/// directory, the repository or above one of them, both as configured and with symlinks resolved;
/// the run directory may not be a symlink, and resolved it must sit directly in the resolved runs
/// directory, so neither a `..` nor a symlink leads elsewhere.
pub fn check_run_dir(
    recorded: &RunWorktree,
    repository: &Path,
    worktrees_dir: Option<&Path>,
    home: &Path,
    task_slug: &str,
    run_id: &str,
    attempt: u32,
) -> Result<(), String> {
    let refuse = |why: &str| {
        Err(format!(
            "{} is not the run directory this app made: {why}",
            recorded.run_dir.display()
        ))
    };
    let runs = runs_dir_with_home(repository, worktrees_dir, home);
    refuse_runs_dir(&runs, repository, home)?;
    let expected = run_dir(&runs, task_slug, run_id, attempt);
    let plain = recorded.run_dir.components().all(|component| {
        matches!(
            component,
            Component::RootDir | Component::Prefix(_) | Component::Normal(_)
        )
    });
    if !plain || !recorded.run_dir.is_absolute() {
        return refuse("it has a `.` or `..` or is relative");
    }
    if recorded.run_dir != expected {
        return refuse(&format!("expected {}", expected.display()));
    }
    if recorded.path != run_worktree_path(&recorded.run_dir) {
        return refuse("its run worktree is not in it");
    }
    let Ok(metadata) = std::fs::symlink_metadata(&recorded.run_dir) else {
        // Nothing on disk to remove.
        return Ok(());
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return refuse("it is a symlink or not a directory");
    }
    let canonical_runs = runs
        .canonicalize()
        .map_err(|error| format!("{}: {error}", runs.display()))?;
    refuse_runs_dir(
        &canonical_runs,
        &canonical_or_same(repository),
        &canonical_or_same(home),
    )?;
    let canonical = recorded
        .run_dir
        .canonicalize()
        .map_err(|error| format!("{}: {error}", recorded.run_dir.display()))?;
    match expected.file_name() {
        Some(name) if canonical == canonical_runs.join(name) => Ok(()),
        _ => refuse("with symlinks resolved it is outside the runs directory"),
    }
}

/// Checks that `recorded`'s branch, as a run.toml recorded it, is exactly the run branch
/// [`create_run`] made for attempt `attempt` of run `run_id` from the task branch `task_branch`
/// ([`run_branch_name`]), so `clear finished` never deletes a branch the app did not make.
pub fn check_run_branch(
    recorded: &RunWorktree,
    task_branch: Option<&str>,
    run_id: &str,
    attempt: u32,
) -> Result<(), String> {
    let Some(task_branch) = task_branch else {
        return Err(format!(
            "the task has no branch, so {} is not known to be the run branch this app made",
            recorded.branch
        ));
    };
    let expected = run_branch_name(task_branch, run_id, attempt);
    if recorded.branch == expected {
        Ok(())
    } else {
        Err(format!(
            "branch {} is not the run branch this app made: expected {expected}",
            recorded.branch
        ))
    }
}

/// `<runs dir>/<task slug>-<short>-<attempt>`.
pub fn run_dir(runs_dir: &Path, task_slug: &str, run_id: &str, attempt: u32) -> PathBuf {
    runs_dir.join(format!("{task_slug}-{}-{attempt}", short_id(run_id)))
}

/// `<run dir>/run`.
pub fn run_worktree_path(run_dir: &Path) -> PathBuf {
    run_dir.join("run")
}

/// `<run dir>/b-<node>-<index>`.
pub fn branch_worktree_path(run_dir: &Path, node: &str, index: u32) -> PathBuf {
    run_dir.join(format!("b-{node}-{index}"))
}

/// Free bytes on the disk holding `path`, from `sysinfo`: the mounted disk with the longest mount
/// point that holds the nearest existing ancestor of `path`. `None` when no disk matches.
pub fn disk_free_bytes(path: &Path) -> Option<u64> {
    let existing = path.ancestors().find(|ancestor| ancestor.exists())?;
    let existing = existing.canonicalize().ok()?;
    let disks = sysinfo::Disks::new_with_refreshed_list();
    disks
        .list()
        .iter()
        .filter(|disk| existing.starts_with(disk.mount_point()))
        .max_by_key(|disk| disk.mount_point().as_os_str().len())
        .map(|disk| disk.available_space())
}

/// Refuses when the disk holding `location` has less than `min_free_disk_mb` free. `free_space`
/// returns free bytes ([`disk_free_bytes`] in the app); when it cannot tell, the check passes.
pub fn check_free_space(
    location: &Path,
    min_free_disk_mb: u64,
    free_space: &dyn Fn(&Path) -> Option<u64>,
) -> Result<(), WorktreeError> {
    match free_space(location) {
        Some(free) if free < min_free_disk_mb.saturating_mul(MIB) => {
            Err(WorktreeError::LowDiskSpace {
                location: location.to_path_buf(),
                free_mb: free / MIB,
                min_mb: min_free_disk_mb,
            })
        }
        Some(_) => Ok(()),
        None => {
            log::warn!(
                "cannot tell the free space on the disk holding {}",
                location.display()
            );
            Ok(())
        }
    }
}

/// The main checkout of the repository `worktree` belongs to.
pub async fn repository_root(git: &Git, worktree: &Path) -> Result<PathBuf, GitError> {
    let common = git
        .run(
            worktree,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )
        .await?;
    let common = PathBuf::from(common);
    Ok(match common.file_name() {
        Some(name) if name == ".git" => common.parent().map(Path::to_path_buf).unwrap_or(common),
        _ => common,
    })
}

/// The branch checked out in `dir`; `None` for a detached HEAD or when git cannot tell.
pub async fn checked_out_branch(git: &Git, dir: &Path) -> Option<String> {
    git.run(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .await
        .ok()
        .filter(|branch| !branch.is_empty())
}

/// The worktree of the repository of the tree `at`, other than `own`, that has `branch` checked
/// out (a person's checkout or the main checkout included), from `git worktree list`.
pub(crate) async fn worktree_holding(
    git: &Git,
    at: At<'_>,
    branch: &str,
    own: &Path,
) -> Result<Option<PathBuf>, GitError> {
    let listing = git.run_at(at, &["worktree", "list", "--porcelain"]).await?;
    let wanted = format!("refs/heads/{branch}");
    let own = canonical_or_same(own);
    let mut path: Option<PathBuf> = None;
    for line in listing.lines() {
        if let Some(rest) = line.strip_prefix("worktree ") {
            path = Some(PathBuf::from(rest));
        } else if line.strip_prefix("branch ") == Some(wanted.as_str())
            && let Some(path) = &path
            && canonical_or_same(path) != own
        {
            return Ok(Some(path.clone()));
        }
    }
    Ok(None)
}

/// Creates the run worktree of attempt `attempt` of run `run_id`: a new branch
/// ([`run_branch_name`]) from the head of the task branch, checked out at
/// `<runs dir>/<task slug>-<short>-<attempt>/run`. Refuses a task with no worktree, and a disk
/// with less than `workflows.min_free_disk_mb` free. The task worktree is only read.
pub async fn create_run(
    git: &Git,
    task: &TaskCheckout,
    run_id: &str,
    attempt: u32,
    settings: &WorkflowsSettings,
    free_space: &dyn Fn(&Path) -> Option<u64>,
) -> Result<RunWorktree, WorktreeError> {
    let (Some(task_worktree), Some(task_branch)) = (&task.worktree, &task.branch) else {
        return Err(WorktreeError::NotStarted);
    };
    if !task_worktree.is_dir() {
        return Err(WorktreeError::NotStarted);
    }
    let repository = repository_root(git, task_worktree).await?;
    let runs = runs_dir(&repository, settings.worktrees_dir.as_deref());
    check_free_space(&runs, settings.min_free_disk_mb, free_space)?;
    let head = git
        .run(
            task_worktree,
            &[
                "rev-parse",
                "--verify",
                &format!("refs/heads/{task_branch}^{{commit}}"),
            ],
        )
        .await?;
    let run_dir = run_dir(&runs, &task.slug, run_id, attempt);
    let path = run_worktree_path(&run_dir);
    let branch = run_branch_name(task_branch, run_id, attempt);
    add_worktree(
        git,
        Added::From(task_worktree),
        &run_dir,
        &path,
        &branch,
        &head,
    )
    .await?;
    // Read right after git made the tree, before any job could write its `.git`.
    let git_dir = read_git_dir(git, &path).await?;
    Ok(RunWorktree {
        run_dir,
        path,
        branch,
        git_dir,
    })
}

/// Undoes a [`create_run`] whose start was then refused, before anything ran in it: removes the
/// run worktree `made` and its branch with git from the task's own worktree, then the run
/// directory ([`remove_run_dir`]). Each step is tried; the first failure is returned.
pub async fn discard_run(
    git: &Git,
    task: &TaskCheckout,
    made: &RunWorktree,
) -> Result<(), WorktreeError> {
    let Some(task_worktree) = &task.worktree else {
        return Err(WorktreeError::NotStarted);
    };
    let path = made.path.to_string_lossy();
    let removed = git
        .run(
            task_worktree,
            &["worktree", "remove", "--force", "--end-of-options", &path],
        )
        .await;
    let deleted = git
        .run(
            task_worktree,
            &["branch", "-D", "--end-of-options", &made.branch],
        )
        .await;
    let cleared = remove_run_dir(&made.run_dir).map_err(|error| WorktreeError::Io {
        path: made.run_dir.clone(),
        message: error.to_string(),
    });
    removed?;
    deleted?;
    cleared
}

/// The run worktree of attempt `attempt` of run `run_id` in a lane's tree at `path`, which the
/// lane already reset onto the run branch ([`run_branch_name`] of the task branch): the tree is
/// used as it is, and the run's own directory (its fan-out worktrees and scratch) is made where a
/// fresh run's would be. Refuses a task with no branch, a tree that is missing or has another
/// branch checked out, and a disk with less than `workflows.min_free_disk_mb` free.
///
/// `common_dir` is the repository's git common directory as the lane read it in the person's own
/// checkout; git never runs by discovery in the lane's tree, which jobs wrote. Without it the
/// directory is read in the task's own worktree, and a task with none is refused.
pub async fn lane_run(
    git: &Git,
    task: &TaskCheckout,
    run_id: &str,
    attempt: u32,
    path: &Path,
    common_dir: Option<&Path>,
    settings: &WorkflowsSettings,
    free_space: &dyn Fn(&Path) -> Option<u64>,
) -> Result<RunWorktree, WorktreeError> {
    let Some(task_branch) = &task.branch else {
        return Err(WorktreeError::NotStarted);
    };
    let refused = |message: String| WorktreeError::Io {
        path: path.to_path_buf(),
        message,
    };
    if !path.is_dir() {
        return Err(refused("the lane's tree is missing".to_string()));
    }
    let branch = run_branch_name(task_branch, run_id, attempt);
    // Earlier jobs wrote the lane's tree, so its `.git` is not trusted: the git directory is the
    // linked one under the repository's common directory that names the tree.
    let common = lane_common_dir(git, task, common_dir)
        .await
        .map_err(refused)?;
    let git_dir =
        linked_git_dir_from_record(path, &common).map_err(|error| refused(format!("{error:#}")))?;
    let at = At {
        git_dir: &git_dir,
        directory: path,
        job: true,
    };
    let checked_out = git
        .run_at(at, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .await
        .ok()
        .filter(|branch| !branch.is_empty());
    match checked_out {
        Some(checked_out) if checked_out == branch => {}
        Some(checked_out) => {
            return Err(refused(format!(
                "the lane's tree has {checked_out} checked out, not the run branch {branch}"
            )));
        }
        None => {
            return Err(refused(format!(
                "the lane's tree has no branch checked out, not the run branch {branch}"
            )));
        }
    }
    check_free_space(path, settings.min_free_disk_mb, free_space)?;
    let repository = repository_of(&git_dir).map_err(refused)?;
    let runs = runs_dir(&repository, settings.worktrees_dir.as_deref());
    let run_dir = run_dir(&runs, &task.slug, run_id, attempt);
    std::fs::create_dir_all(&run_dir).map_err(|error| WorktreeError::Io {
        path: run_dir.clone(),
        message: error.to_string(),
    })?;
    Ok(RunWorktree {
        run_dir,
        path: path.to_path_buf(),
        branch,
        git_dir,
    })
}

/// The common git directory of the repository of a lane's tree: the one the lane read in the
/// person's own checkout when it has it, else read in the task's own worktree (the person's tree,
/// trusted as [`create_run`] trusts it). Git never runs in the lane's tree, which jobs wrote.
async fn lane_common_dir(
    git: &Git,
    task: &TaskCheckout,
    common_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    let common = match (common_dir, &task.worktree) {
        (Some(common), _) => common.to_path_buf(),
        (None, Some(worktree)) if worktree.is_dir() => PathBuf::from(
            git.run(
                worktree,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )
            .await
            .map_err(|error| error.to_string())?,
        ),
        (None, _) => {
            return Err(
                "no trusted git directory is known for the lane's tree: the run names none and \
                 the task has no worktree"
                    .to_string(),
            );
        }
    };
    common
        .canonicalize()
        .map_err(|error| format!("{}: {error}", common.display()))
}

/// Creates the worktree of fan-out branch `index` of node `node` from the head of the run branch,
/// at `<run dir>/b-<node>-<index>`.
pub async fn create_branch(
    git: &Git,
    run: &RunWorktree,
    node: &str,
    index: u32,
) -> Result<RunWorktree, WorktreeError> {
    let head = git
        .run_at(
            run.at(),
            &[
                "rev-parse",
                "--verify",
                &format!("refs/heads/{}^{{commit}}", run.branch),
            ],
        )
        .await?;
    let path = branch_worktree_path(&run.run_dir, node, index);
    let branch = fan_out_branch_name(&run.branch, node, index);
    add_worktree(
        git,
        Added::FromRun(run),
        &run.run_dir,
        &path,
        &branch,
        &head,
    )
    .await?;
    let git_dir = read_git_dir(git, &path).await?;
    Ok(RunWorktree {
        run_dir: run.run_dir.clone(),
        path,
        branch,
        git_dir,
    })
}

/// Where `git worktree add` runs.
pub(crate) enum Added<'a> {
    /// In the task worktree.
    From(&'a Path),
    /// For the run worktree's repository, named by the run's recorded git directory; the tree
    /// itself is never read.
    FromRun(&'a RunWorktree),
}

pub(crate) async fn add_worktree(
    git: &Git,
    from: Added<'_>,
    run_dir: &Path,
    path: &Path,
    branch: &str,
    head: &str,
) -> Result<(), WorktreeError> {
    std::fs::create_dir_all(run_dir).map_err(|error| WorktreeError::Io {
        path: run_dir.to_path_buf(),
        message: error.to_string(),
    })?;
    let path = path.to_string_lossy();
    let args = [
        "worktree",
        "add",
        "-b",
        branch,
        "--end-of-options",
        &*path,
        head,
    ];
    match from {
        Added::From(task_worktree) => {
            git.run(task_worktree, &args).await?;
        }
        Added::FromRun(run) => {
            let error = |message: String| GitError {
                args: args.join(" "),
                message,
            };
            let mut safe = SafeGit::without_work_tree(&run.git_dir).binary(&git.binary);
            for (key, value) in &git.envs {
                safe = safe.env(key, value);
            }
            let mut command = safe
                .command(&args)
                .await
                .map_err(|refusal| error(format!("{refusal:#}")))?;
            let output = command
                .current_dir(run_dir)
                .output()
                .await
                .map_err(|failure| error(failure.to_string()))?;
            if !output.status.success() {
                return Err(
                    error(String::from_utf8_lossy(&output.stderr).trim().to_string()).into(),
                );
            }
        }
    }
    Ok(())
}

/// What a join did: the branches it merged, in branch order, and the conflict that stopped it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JoinOutcome {
    pub merged: Vec<u32>,
    /// The branch whose merge conflicted, and the files. Earlier branches stay merged; this one and
    /// the later ones are not, and every branch is left as it was.
    pub conflict: Option<(u32, Vec<String>)>,
}

/// The join of fan-out node `node`: merges each finished branch into the run branch, in the run
/// worktree, with `git merge --no-ff -m "Join <node> branch <i>"`, in branch order whatever order
/// `finished` lists them in, so the result does not depend on finish order. A conflict aborts that
/// merge and stops the join.
pub async fn join(
    git: &Git,
    run: &RunWorktree,
    node: &str,
    finished: &[u32],
) -> Result<JoinOutcome, GitError> {
    let mut order = finished.to_vec();
    order.sort_unstable();
    order.dedup();
    let mut outcome = JoinOutcome::default();
    for index in order {
        let branch = fan_out_branch_name(&run.branch, node, index);
        let message = format!("Join {node} branch {index}");
        match git
            .merge_or_abort(
                run.at(),
                &["--no-ff", "-m", &message, "--end-of-options", &branch],
            )
            .await
        {
            Ok(()) => outcome.merged.push(index),
            Err(MergeError::Conflict(files)) => {
                outcome.conflict = Some((index, files));
                break;
            }
            Err(MergeError::Git(error)) => return Err(error),
        }
    }
    Ok(outcome)
}

/// A finished run attempt that `workflow: clear finished` may remove.
#[derive(Clone, Debug, PartialEq)]
pub struct FinishedRun {
    pub run_id: String,
    pub lifecycle: Lifecycle,
    /// When the attempt ended or was cancelled.
    pub finished: SystemTime,
    /// The attempt's run worktree as its record says; its fan-out worktrees are found beside it.
    /// Checked against [`check_run_dir`] before anything in it is removed.
    pub worktree: RunWorktree,
    /// The attempt number, which the run directory's name carries.
    pub attempt: u32,
    /// The task the run is on, with its own worktree: the repository comes from there.
    pub checkout: TaskCheckout,
}

/// One worktree and branch to remove.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClearItem {
    pub path: PathBuf,
    pub branch: String,
    /// Why the item is kept, for a skipped item.
    pub reason: Option<String>,
    /// For a fan-out branch, the commits on it that are not on the run branch, when known.
    pub unmerged: Option<u32>,
    /// The short sha of saved work at the head of the branch (a commit whose subject starts with
    /// [`WORK_LEFT_BY`]): the worktree goes, but the branch is kept unless the plan's
    /// `delete_saved` is set.
    pub saved: Option<String>,
}

/// The subject prefix of the commit that saves the work a job left in its tree.
pub const WORK_LEFT_BY: &str = "work left by ";

/// Where saved work goes when the branch of its run cannot hold it.
pub const SAVED_WORK_REFS: &str = "refs/bongos/saved/";

/// A branch or a [`SAVED_WORK_REFS`] ref whose head is saved work, which `clear finished` lists
/// and keeps unless the person confirms deleting it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedWork {
    pub repository: PathBuf,
    /// The full ref name.
    pub reference: String,
    pub sha: String,
}

impl SavedWork {
    pub fn short_sha(&self) -> &str {
        &self.sha[..self.sha.len().min(12)]
    }

    /// The branch name, or the full ref name of a saved ref.
    pub fn name(&self) -> &str {
        self.reference
            .strip_prefix("refs/heads/")
            .unwrap_or(&self.reference)
    }
}

impl fmt::Display for SavedWork {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at {}", self.name(), self.short_sha())
    }
}

/// The branches and [`SAVED_WORK_REFS`] refs of `repository` whose head is saved work.
pub async fn saved_work(git: &Git, repository: &Path) -> Result<Vec<SavedWork>, GitError> {
    let listing = git
        .run(
            repository,
            &[
                "for-each-ref",
                "--format=%(refname)%00%(objectname)%00%(contents:subject)",
                "refs/heads/",
                SAVED_WORK_REFS,
            ],
        )
        .await?;
    Ok(listing
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\0');
            let reference = fields.next()?;
            let sha = fields.next()?;
            let subject = fields.next()?;
            subject.starts_with(WORK_LEFT_BY).then(|| SavedWork {
                repository: repository.to_path_buf(),
                reference: reference.to_string(),
                sha: sha.to_string(),
            })
        })
        .collect())
}

/// The worktrees of one run that `clear finished` would remove.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClearRun {
    pub run_id: String,
    pub run_dir: PathBuf,
    /// The main checkout of the task's own worktree, which git removes the worktrees from; `None`
    /// when the run directory was refused, and then nothing is removed.
    pub repository: Option<PathBuf>,
    /// Fan-out worktrees first, then the run worktree, so the run branch goes last.
    pub remove: Vec<ClearItem>,
    /// Worktrees with uncommitted changes, which are kept.
    pub skipped: Vec<ClearItem>,
    /// What [`apply_clear`] checks again right before it removes anything; `None` when the run
    /// was refused, and then nothing is removed.
    pub check: Option<ClearCheck>,
}

/// The record of a run and what it was checked against when the plan was made, so
/// [`apply_clear`] can check it again after the confirmation, right before removing anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClearCheck {
    pub worktree: RunWorktree,
    pub worktrees_dir: Option<PathBuf>,
    pub home: PathBuf,
    pub task_slug: String,
    pub task_branch: Option<String>,
    pub run_id: String,
    pub attempt: u32,
}

impl ClearCheck {
    fn new(run: &FinishedRun, worktrees_dir: Option<&Path>, home: &Path) -> Self {
        Self {
            worktree: run.worktree.clone(),
            worktrees_dir: worktrees_dir.map(Path::to_path_buf),
            home: home.to_path_buf(),
            task_slug: run.checkout.slug.clone(),
            task_branch: run.checkout.branch.clone(),
            run_id: run.run_id.clone(),
            attempt: run.attempt,
        }
    }

    /// [`check_run_dir`] and [`check_run_branch`] against `repository`.
    pub fn check(&self, repository: &Path) -> Result<(), String> {
        check_run_dir(
            &self.worktree,
            repository,
            self.worktrees_dir.as_deref(),
            &self.home,
            &self.task_slug,
            &self.run_id,
            self.attempt,
        )?;
        check_run_branch(
            &self.worktree,
            self.task_branch.as_deref(),
            &self.run_id,
            self.attempt,
        )
    }

    /// Why `item` is not a worktree and branch of this run: its worktree must sit directly in the
    /// run directory, and its branch must be the run branch or a fan-out branch of it.
    fn refuse_item(&self, item: &ClearItem) -> Option<String> {
        let run_branch = &self.worktree.branch;
        if item.path.parent() != Some(self.worktree.run_dir.as_path()) {
            return Some(format!(
                "{} is not in the run directory {}",
                item.path.display(),
                self.worktree.run_dir.display()
            ));
        }
        let ours = item.branch == *run_branch
            || item
                .branch
                .strip_prefix(run_branch.as_str())
                .is_some_and(|rest| rest.len() > 1 && rest.starts_with('-'));
        (!ours).then(|| {
            format!(
                "branch {} is not the run branch {run_branch} or one of its fan-out branches",
                item.branch
            )
        })
    }
}

/// What `clear finished` would do, listed for the confirmation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClearPlan {
    pub runs: Vec<ClearRun>,
    /// The saved work of the runs' repositories on no branch of an item: kept unless
    /// `delete_saved`.
    pub saved: Vec<SavedWork>,
    /// The person confirmed deleting the saved work: the item branches that hold it and `saved`.
    pub delete_saved: bool,
}

impl ClearPlan {
    /// How many branches and refs holding saved work the plan lists.
    pub fn saved_count(&self) -> usize {
        let on_items = self
            .runs
            .iter()
            .flat_map(|run| &run.remove)
            .filter(|item| item.saved.is_some())
            .count();
        on_items + self.saved.len()
    }

    /// The confirmation text: what is removed and what is skipped, then the saved work kept.
    pub fn summary(&self) -> String {
        let mut lines = Vec::new();
        let mut kept = Vec::new();
        for run in &self.runs {
            for item in &run.remove {
                let unmerged = match item.unmerged {
                    Some(count) if count > 0 => format!(", {count} unmerged commits"),
                    _ => String::new(),
                };
                lines.push(format!(
                    "remove {} ({}{unmerged})",
                    item.path.display(),
                    item.branch
                ));
                if let Some(sha) = &item.saved {
                    kept.push(format!("keep {} at {sha}: saved work", item.branch));
                }
            }
            for item in &run.skipped {
                lines.push(format!(
                    "skip {} ({}): {}",
                    item.path.display(),
                    item.branch,
                    item.reason.as_deref().unwrap_or("uncommitted changes")
                ));
            }
        }
        lines.extend(kept);
        for saved in &self.saved {
            lines.push(format!("keep {saved}: saved work"));
        }
        lines.join("\n")
    }

    pub fn skipped(&self) -> impl Iterator<Item = &ClearItem> {
        self.runs.iter().flat_map(|run| run.skipped.iter())
    }
}

/// Plans `workflow: clear finished`: the succeeded and cancelled runs that finished more than
/// `keep_finished_days` before `now`, with each of their worktrees to remove, and those with
/// uncommitted changes skipped. A run whose recorded run directory is not exactly the one the app
/// made in the task's own repository ([`check_run_dir`], with `workflows.worktrees_dir` and the
/// home directory `home`) is kept whole, with the reason. Every branch and [`SAVED_WORK_REFS`] ref
/// of the runs' repositories whose head is saved work is listed, on its item or in `saved`, and
/// kept unless the person confirms deleting it (`delete_saved`). Writes nothing.
pub async fn plan_clear(
    git: &Git,
    runs: &[FinishedRun],
    worktrees_dir: Option<&Path>,
    home: &Path,
    keep_finished_days: u64,
    now: SystemTime,
) -> Result<ClearPlan, GitError> {
    let keep = Duration::from_secs(keep_finished_days.saturating_mul(24 * 60 * 60));
    let mut plan = ClearPlan::default();
    // The saved work of each repository, listed once.
    let mut saved: Vec<(PathBuf, Vec<SavedWork>)> = Vec::new();
    for run in runs {
        let finished = matches!(
            run.lifecycle,
            Lifecycle::Ended(EndState::Succeeded) | Lifecycle::Cancelled
        );
        let old_enough = now.duration_since(run.finished).is_ok_and(|age| age > keep);
        if !finished || !old_enough {
            continue;
        }
        let mut clear = ClearRun {
            run_id: run.run_id.clone(),
            run_dir: run.worktree.run_dir.clone(),
            repository: None,
            remove: Vec::new(),
            skipped: Vec::new(),
            check: None,
        };
        match task_repository(git, run, worktrees_dir, home).await {
            Ok(repository) => {
                clear.repository = Some(repository);
                clear.check = Some(ClearCheck::new(run, worktrees_dir, home));
            }
            Err(reason) => {
                clear.skipped.push(ClearItem {
                    path: run.worktree.path.clone(),
                    branch: run.worktree.branch.clone(),
                    reason: Some(reason),
                    unmerged: None,
                    saved: None,
                });
                plan.runs.push(clear);
                continue;
            }
        }
        let repository = clear.repository.clone().unwrap_or_default();
        let index = match saved.iter().position(|(listed, _)| *listed == repository) {
            Some(index) => index,
            None => {
                saved.push((repository.clone(), saved_work(git, &repository).await?));
                saved.len() - 1
            }
        };
        for (mut item, git_dir) in run_worktrees(git, &run.worktree).await {
            let head = format!("refs/heads/{}", item.branch);
            let listed = &mut saved[index].1;
            if let Some(position) = listed.iter().position(|work| work.reference == head) {
                item.saved = Some(listed.remove(position).short_sha().to_string());
            }
            if item.reason.is_none() && item.path.is_dir() {
                let at = At {
                    git_dir: &git_dir,
                    directory: &item.path,
                    job: true,
                };
                match git.is_dirty(at).await {
                    Ok(false) => {}
                    Ok(true) => item.reason = Some("uncommitted changes".to_string()),
                    Err(error) => item.reason = Some(format!("git failed: {}", error.message)),
                }
            }
            if item.reason.is_some() {
                clear.skipped.push(item);
            } else {
                clear.remove.push(item);
            }
        }
        plan.runs.push(clear);
    }
    plan.saved = saved.into_iter().flat_map(|(_, listed)| listed).collect();
    Ok(plan)
}

/// The main checkout of the repository of `run`'s task, from the task's own worktree, once the
/// recorded run directory and run branch are checked against it ([`check_run_dir`],
/// [`check_run_branch`]).
async fn task_repository(
    git: &Git,
    run: &FinishedRun,
    worktrees_dir: Option<&Path>,
    home: &Path,
) -> Result<PathBuf, String> {
    let task_worktree = match &run.checkout.worktree {
        Some(worktree) if worktree.is_dir() => worktree,
        _ => return Err("the task worktree is gone, so its repository is unknown".to_string()),
    };
    let repository = repository_root(git, task_worktree)
        .await
        .map_err(|error| format!("git failed: {}", error.message))?;
    ClearCheck::new(run, worktrees_dir, home).check(&repository)?;
    Ok(repository)
}

/// The run worktree and its fan-out worktrees (`b-*` beside it), with their branches and the git
/// directory to run git with in each. A fan-out worktree's is the linked directory under the run's
/// common directory that names it ([`linked_git_dir_from_record`]), so nothing is trusted from
/// its own `.git`; one that has none is kept, with the reason.
async fn run_worktrees(git: &Git, run: &RunWorktree) -> Vec<(ClearItem, PathBuf)> {
    let mut items = Vec::new();
    let mut entries: Vec<PathBuf> = std::fs::read_dir(&run.run_dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| {
                    path.is_dir()
                        && path
                            .file_name()
                            .is_some_and(|name| name.to_string_lossy().starts_with("b-"))
                })
                .collect()
        })
        .unwrap_or_default();
    entries.sort();
    for path in entries {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let branch = format!(
            "{}-{}",
            run.branch,
            name.strip_prefix("b-").unwrap_or(&name)
        );
        // Only a worktree still on its own fan-out branch is removed with that branch.
        let linked = common_dir_of(&run.git_dir).and_then(|common| {
            linked_git_dir_from_record(&path, &common).map_err(|error| format!("{error:#}"))
        });
        let git_dir = match linked {
            Ok(git_dir) => git_dir,
            Err(error) => {
                items.push((
                    ClearItem {
                        path,
                        branch,
                        reason: Some(format!("git directory not trusted: {error}")),
                        unmerged: None,
                        saved: None,
                    },
                    PathBuf::new(),
                ));
                continue;
            }
        };
        let at = At {
            git_dir: &git_dir,
            directory: &path,
            job: true,
        };
        let reason = match git.run_at(at, &["symbolic-ref", "--short", "HEAD"]).await {
            Ok(head) if head == branch => None,
            Ok(head) => Some(format!("on branch {head}, not {branch}")),
            Err(_) => Some("HEAD is detached or unreadable".to_string()),
        };
        let unmerged = if reason.is_none() {
            let range = format!("{}..{branch}", run.branch);
            git.run_at(at, &["rev-list", "--count", "--end-of-options", &range])
                .await
                .ok()
                .and_then(|count| count.parse().ok())
        } else {
            None
        };
        items.push((
            ClearItem {
                path,
                branch,
                reason,
                unmerged,
                saved: None,
            },
            git_dir,
        ));
    }
    // Only a run worktree still on the run branch is removed with it. When the worktree is gone,
    // its branch name was checked against the record ([`check_run_branch`]) and goes alone.
    let reason = if run.path.is_dir() {
        match git
            .run_at(run.at(), &["symbolic-ref", "--short", "HEAD"])
            .await
        {
            Ok(head) if head == run.branch => None,
            Ok(head) => Some(format!("on branch {head}, not {}", run.branch)),
            Err(_) => Some("HEAD is detached or unreadable".to_string()),
        }
    } else {
        None
    };
    items.push((
        ClearItem {
            path: run.path.clone(),
            branch: run.branch.clone(),
            reason,
            unmerged: None,
            saved: None,
        },
        run.git_dir.clone(),
    ));
    items
}

/// What `clear finished` did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClearReport {
    pub removed: Vec<ClearItem>,
    /// Kept: uncommitted changes, or git refused, with the reason.
    pub skipped: Vec<(ClearItem, String)>,
    /// The branches and refs holding saved work that were kept, named with their short sha.
    pub kept_saved: Vec<String>,
    /// The branches and refs holding saved work that the person confirmed deleting.
    pub deleted_saved: Vec<String>,
}

impl fmt::Display for ClearReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "removed {} worktrees", self.removed.len())?;
        for (item, reason) in &self.skipped {
            write!(f, "\nskipped {}: {reason}", item.path.display())?;
        }
        for saved in &self.kept_saved {
            write!(f, "\nkept saved work {saved}")?;
        }
        for saved in &self.deleted_saved {
            write!(f, "\ndeleted saved work {saved}")?;
        }
        Ok(())
    }
}

/// Applies a confirmed [`ClearPlan`]: `git worktree remove` (never forced) and `git branch -D`
/// for each worktree, from `repository`, then, once all its worktrees are gone, the run directory
/// with [`remove_run_dir`], which never deletes recursively. A run directory that is not empty
/// after that is kept and reported. Each run is checked again first ([`ClearCheck`]), since the
/// disk may have changed since the plan: a run that no longer passes, or that has no check, is
/// kept whole, and an item whose worktree is not in the run directory or whose branch is not the
/// run branch or one of its fan-out branches is kept. A branch holding saved work and the plan's
/// `saved` are kept unless `delete_saved`; each saved entry is deleted in its own repository.
pub async fn apply_clear(git: &Git, repository: &Path, plan: &ClearPlan) -> ClearReport {
    let mut report = ClearReport::default();
    for run in &plan.runs {
        let mut all_removed = run.skipped.is_empty();
        for item in &run.skipped {
            report.skipped.push((
                item.clone(),
                item.reason
                    .clone()
                    .unwrap_or_else(|| "uncommitted changes".to_string()),
            ));
        }
        let checked = match &run.check {
            Some(check) if check.worktree.run_dir != run.run_dir => Err(format!(
                "{} is not the run directory that was checked",
                run.run_dir.display()
            )),
            Some(check) => check.check(repository).map(|()| check),
            None => Err("the run was not checked, so nothing in it is removed".to_string()),
        };
        let check = match checked {
            Ok(check) => check,
            Err(reason) => {
                for item in &run.remove {
                    report.skipped.push((item.clone(), reason.clone()));
                }
                continue;
            }
        };
        for item in &run.remove {
            if let Some(reason) = check.refuse_item(item) {
                all_removed = false;
                report.skipped.push((item.clone(), reason));
                continue;
            }
            if item.path.exists() {
                let path = item.path.to_string_lossy();
                if let Err(error) = git
                    .run(
                        repository,
                        &["worktree", "remove", "--end-of-options", &path],
                    )
                    .await
                {
                    all_removed = false;
                    report.skipped.push((item.clone(), error.message));
                    continue;
                }
            }
            let label = item
                .saved
                .as_ref()
                .map(|sha| format!("{} at {sha}", item.branch));
            match label {
                Some(label) if !plan.delete_saved => report.kept_saved.push(label),
                _ => match git
                    .run(
                        repository,
                        &["branch", "-D", "--end-of-options", &item.branch],
                    )
                    .await
                {
                    Ok(_) => report.deleted_saved.extend(label),
                    Err(error) => log::warn!("removing branch {}: {error}", item.branch),
                },
            }
            report.removed.push(item.clone());
        }
        if all_removed
            && std::fs::symlink_metadata(&run.run_dir).is_ok()
            && let Err(error) = remove_run_dir(&run.run_dir)
        {
            log::warn!("removing {}: {error}", run.run_dir.display());
            report.skipped.push((
                ClearItem {
                    path: run.run_dir.clone(),
                    branch: String::new(),
                    reason: None,
                    unmerged: None,
                    saved: None,
                },
                format!("kept the run directory: {error}"),
            ));
        }
    }
    for saved in &plan.saved {
        if !plan.delete_saved {
            report.kept_saved.push(saved.to_string());
            continue;
        }
        // `branch -D` refuses a branch a worktree has checked out; the old sha guards a saved ref
        // that moved since the plan.
        let deleting = match saved.reference.strip_prefix("refs/heads/") {
            Some(branch) => {
                git.run(
                    &saved.repository,
                    &["branch", "-D", "--end-of-options", branch],
                )
                .await
            }
            None => {
                git.run(
                    &saved.repository,
                    &["update-ref", "-d", &saved.reference, &saved.sha],
                )
                .await
            }
        };
        match deleting {
            Ok(_) => report.deleted_saved.push(saved.to_string()),
            Err(error) => {
                log::warn!("deleting {}: {error}", saved.reference);
                report
                    .kept_saved
                    .push(format!("{saved} ({})", error.message));
            }
        }
    }
    report
}

/// Removes a run directory whose worktrees git has removed, without ever deleting recursively:
/// only what the app itself leaves there goes, then the directory with the non-recursive
/// `remove_dir`, which fails when anything else is left. What the app leaves, beside the
/// worktrees, is the scratch tree of its program nodes:
/// `scratch/<node>/<branch>/<pass>-<try>/` with the file `result.json` and the directory `tmp/`.
/// The documents view (read-only) and its record are removed too ([`crate::documents_view::remove_view`]).
/// Only a regular file of that name is deleted and only directories that are not symlinks are
/// entered; every directory is removed with `remove_dir`, so one with anything else in it stays.
pub fn remove_run_dir(run_dir: &Path) -> std::io::Result<()> {
    fn real_dir(path: &Path) -> bool {
        std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_dir())
    }
    fn subdirs(path: &Path) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(path)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                    .map(|entry| entry.path())
                    .collect()
            })
            .unwrap_or_default();
        dirs.sort();
        dirs
    }
    // Failures below leave a directory that is not empty, which the final `remove_dir` reports.
    let scratch = run_dir.join(SCRATCH_DIR);
    if real_dir(&scratch) {
        for node in subdirs(&scratch) {
            for branch in subdirs(&node) {
                for attempt in subdirs(&branch) {
                    let result = attempt.join(crate::runner_program::SCRATCH_RESULT_FILE);
                    if std::fs::symlink_metadata(&result)
                        .is_ok_and(|metadata| metadata.file_type().is_file())
                    {
                        std::fs::remove_file(&result).ok();
                    }
                    std::fs::remove_dir(attempt.join(SCRATCH_TMP_DIR)).ok();
                    std::fs::remove_dir(&attempt).ok();
                }
                std::fs::remove_dir(&branch).ok();
            }
            std::fs::remove_dir(&node).ok();
        }
        std::fs::remove_dir(&scratch).ok();
    }
    // The documents view is read-only (directories 0o555) and has a record beside it.
    crate::documents_view::remove_view(run_dir);
    std::fs::remove_dir(run_dir)
}
