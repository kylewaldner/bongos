//! Task branch sync with the repository's remote, for work shared through a remote authority.
//!
//! It applies when the project's authority writes its shared state to a remote
//! ([`SharedWrites::Remote`]), the task's repository declares a `url`, and `github_lanes.enabled`
//! is on ([`applies`]); otherwise nothing here runs and every start and job end is as before.
//! Every git command goes through [`SafeGit`] on the checkout's common git directory, with the
//! repository's token (the secret its `token` names) given to the credential helper alone.
//!
//! - Before a task's branch or worktree is cut, [`prepare_start`] fetches the default branch, the
//!   task's branch and its stacked parent's branch from `origin`. A local task branch behind
//!   `origin/<branch>` is fast-forwarded; one that diverged from it refuses the start with
//!   [`FailureReason::PushRejected`], naming both tips, and nothing is overwritten. With no local
//!   branch the start continues `origin/<branch>` when it exists, else it cuts from the fetched
//!   base. A fetch that fails refuses the start with an environment reason
//!   ([`FailureReason::RepositoryUnavailable`], or [`FailureReason::HostingRateLimit`] when git
//!   says the host's rate limit refused it). A task of a branch-owning group starts from the
//!   group's branch on `origin` alone ([`BaseSource::RemoteOnly`]): a remote without it refuses
//!   the start with [`FailureReason::GroupBranchMissing`], a failed fetch with
//!   [`FailureReason::RemoteUnreachable`], and a local branch of that name is never read.
//! - When a lane's job ends, [`push`] pushes the task branch to `origin`, never forced: a remote
//!   tip that moved refuses it with [`FailureReason::PushRejected`] and the branch stays as it
//!   is. A push that fails otherwise is tried once more before it is reported.
//! - While a lane's job runs, [`snapshot_every`] takes a work-in-progress snapshot of its run
//!   worktree at each tick (every `push_interval_minutes`): [`snapshot`] commits the worktree's
//!   whole state (tracked changes, uncommitted and untracked files, honoring `.gitignore`) through
//!   a temporary index, on top of the run branch's tip, and leaves the worktree, its index and
//!   `HEAD` as they were; [`push_snapshot`] force-pushes it to [`wip_ref`] of the task on
//!   `origin`, a ref that belongs to that task alone. A snapshot that fails is dropped; the next
//!   tick pushes a newer one.
//! - At the job's end, [`give_back`] takes one last snapshot, then pushes the task branch. A push
//!   refused with [`FailureReason::PushRejected`] leaves the work in that snapshot. A job that
//!   succeeded and whose branch was pushed deletes the snapshot ref; a failed or dead job keeps it
//!   on purpose. The last snapshot is refused ([`SnapshotGuard`], with
//!   [`FailureReason::ProtectedPath`]) when its tree holds the run's documents view or a document
//!   the run wrote under `definitions/tasks/`; the give-back then fails and pushes nothing.
//! - A lane job's start ([`run_start`]) syncs the task branch as [`prepare_start`] does, then
//!   starts the run branch at the task's snapshot when `origin` has one that descends from the
//!   task branch's tip; a snapshot that does not is ignored, and with none the run branch starts
//!   at the task branch's tip. A task branch that a start makes here from `origin/<branch>` (a
//!   job in a fresh run worktree on a fresh machine) is made at that snapshot instead
//!   ([`snapshot_from`]), so the run continues the work a dead job pushed.

use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::Arc;

use futures::{Stream, StreamExt as _};

use bongos_confine::safe_git::SafeGit;
use bongos_hosted::checkouts::{classify_git_failure, credential_helper};
use bongos_project_repo::{GithubLanesSettings, ProjectRepo, SharedWrites};
use bongos_workflow_model::FailureReason;
use gpui::App;
use settings::Settings as _;

use crate::WorkStore;
use crate::repositories_engine::{RepositorySource, resolve_repository};
use crate::settings::Repository;
use crate::worktrees_engine::{common_git_dir, expand_home};

/// The remote a task branch is fetched from and pushed to.
pub const ORIGIN: &str = "origin";

/// Why a sync refused a start or a push failed: the failure reason a run records, and what git
/// said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncError {
    pub reason: FailureReason,
    pub message: String,
}

impl SyncError {
    pub(crate) fn new(reason: FailureReason, message: impl Into<String>) -> Self {
        Self {
            reason,
            message: message.into(),
        }
    }
}

impl fmt::Display for SyncError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.reason, self.message)
    }
}

impl std::error::Error for SyncError {}

/// One repository checkout to sync with its `origin`, and how git reaches it.
#[derive(Clone)]
pub struct SyncTarget {
    repository: String,
    checkout: PathBuf,
    /// The token's variable and value, given to the git command alone.
    token: Option<(String, OsString)>,
    /// The `credential.helper` that answers git with the token.
    helper: Option<String>,
    envs: Vec<(OsString, OsString)>,
}

impl fmt::Debug for SyncTarget {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SyncTarget")
            .field("repository", &self.repository)
            .field("checkout", &self.checkout)
            .field("token", &self.token.as_ref().map(|(name, _)| name))
            .finish()
    }
}

impl SyncTarget {
    /// The checkout `checkout` of the repository `repository`, with no token.
    pub fn new(repository: impl Into<String>, checkout: impl Into<PathBuf>) -> Self {
        Self {
            repository: repository.into(),
            checkout: checkout.into(),
            token: None,
            helper: None,
            envs: Vec::new(),
        }
    }

    /// Sets an environment variable for every git command.
    pub fn env(mut self, key: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.envs.push((key.into(), value.into()));
        self
    }

    /// The repository's name.
    pub fn repository(&self) -> &str {
        &self.repository
    }

    /// The repository's checkout.
    pub fn checkout(&self) -> &Path {
        &self.checkout
    }

    /// Git for the checkout's common git directory: no prompt, and the token's helper alone.
    fn git(&self) -> Result<SafeGit, SyncError> {
        let git_dir = common_git_dir(&self.checkout).map_err(|error| {
            SyncError::new(FailureReason::WorktreeUnavailable, format!("{error:#}"))
        })?;
        let mut git = SafeGit::without_work_tree(git_dir);
        for (key, value) in &self.envs {
            git = git.env(key, value);
        }
        git = git.env("GIT_ASKPASS", "").config("core.askPass", "");
        if let Some(helper) = &self.helper {
            git = git
                .config("credential.helper", "")
                .config("credential.helper", helper);
        }
        if let Some((name, value)) = &self.token {
            git = git.token_variable(name, value);
        }
        Ok(git)
    }

    /// [`SyncTarget::git`] as a [`bongos_project_repo::Git`], for the checkout itself: the
    /// target's variables, no prompt, and the token's helper alone.
    fn project_git(&self) -> Result<bongos_project_repo::Git, bongos_project_repo::GitError> {
        let mut git = bongos_project_repo::Git::locate()?;
        for (key, value) in &self.envs {
            git = git.env(key, value);
        }
        git = git.env("GIT_ASKPASS", "").config("core.askPass", "");
        if let Some(helper) = &self.helper {
            git = git
                .config("credential.helper", "")
                .config("credential.helper", helper);
        }
        if let Some((name, value)) = &self.token {
            git = git.secret_env(name, value);
        }
        Ok(git)
    }

    /// `text` with the token's value hidden.
    fn redact(&self, text: &str) -> String {
        match self.token.as_ref().and_then(|(_, value)| value.to_str()) {
            Some(token) if !token.is_empty() => text.replace(token, "<redacted>"),
            _ => text.to_string(),
        }
    }
}

/// Whether branch sync applies to `repository`: the authority shares state through a remote
/// (`remote`), `github_lanes.enabled` is on (`enabled`), and the repository declares a URL and
/// has a checkout here.
pub fn applies(remote: bool, enabled: bool, repository: &Repository) -> bool {
    remote
        && enabled
        && repository
            .url
            .as_deref()
            .is_some_and(|url| !url.trim().is_empty())
        && repository.has_path()
}

/// Whether `github_lanes.enabled` is on; off while its settings are not registered.
pub fn enabled(cx: &App) -> bool {
    GithubLanesSettings::try_get(cx).is_some_and(|settings| settings.enabled)
}

/// Whether `project`'s opened authority writes shared state to a remote.
pub fn shares_remotely(project: Option<&ProjectRepo>) -> bool {
    project
        .and_then(ProjectRepo::opened_authority)
        .is_some_and(|system| matches!(system.shared(), SharedWrites::Remote(_)))
}

/// The target of `repository` with its token, read from this process's environment, and the
/// engine's own executable as the credential helper.
pub fn target(repository: &Repository) -> SyncTarget {
    let lookup = |name: &str| std::env::var_os(name);
    let headless = std::env::current_exe().ok();
    target_with(repository, &lookup, headless.as_deref())
}

/// [`target`] with the token looked up by `lookup` and the helper run as `headless`. A token
/// that is not set, or no helper, leaves git with no credential.
pub fn target_with(
    repository: &Repository,
    lookup: &dyn Fn(&str) -> Option<OsString>,
    headless: Option<&Path>,
) -> SyncTarget {
    let mut target = SyncTarget::new(&repository.name, expand_home(&repository.path));
    let token = repository
        .token
        .as_deref()
        .and_then(|name| Some((name, lookup(name).filter(|value| !value.is_empty())?)));
    if let (Some((name, value)), Some(headless)) = (token, headless) {
        match credential_helper(headless, name) {
            Ok(helper) => {
                target.helper = Some(helper);
                target.token = Some((name.to_string(), value));
            }
            Err(error) => log::warn!(
                "branch sync: no credential for {}: {error:#}",
                repository.name
            ),
        }
    }
    target
}

/// The target of a start of a task in `repository` of `project`, when branch sync applies.
pub fn start_target(
    repository: &Repository,
    project: Option<&ProjectRepo>,
    cx: &App,
) -> Option<SyncTarget> {
    if !enabled(cx) {
        return None;
    }
    applies(shares_remotely(project), true, repository).then(|| target(repository))
}

/// The target and branch of the task `task_id` at the end of its job, when branch sync applies:
/// the authority shares state through a remote (`remote`), the setting is on, and the task has a
/// branch in a repository with a URL.
pub fn task_target(task_id: &str, remote: bool, cx: &App) -> Option<(SyncTarget, String)> {
    if !remote || !enabled(cx) {
        return None;
    }
    let tree = WorkStore::global(cx)?.read(cx).snapshot()?;
    let branch = tree.task_by_id(task_id)?.file.as_ref()?.branch.clone()?;
    let repositories = RepositorySource::all(cx);
    let repository = resolve_repository(&tree, task_id, &repositories)?;
    applies(true, true, repository).then(|| (target(repository), branch))
}

/// Where a start cuts the task's branch from, once [`prepare_start`] synced it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cut {
    /// The local branch, as it is or fast-forwarded to `origin/<branch>`; it is continued.
    Local,
    /// No local branch; the branch is made at `origin/<branch>`, which is at `sha`.
    Remote { sha: String },
    /// Neither has the branch; it is cut from the base, at `sha` (the fetched `origin/<base>`, or
    /// the local base when the remote has none). `None` when neither has the base.
    Fresh { sha: Option<String> },
}

/// Where [`prepare_start`] may read the base a fresh branch is cut from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BaseSource {
    /// The fetched `origin/<base>`, else the local base when the remote has none: as a start
    /// always did.
    Any,
    /// The fetched `origin/<base>` alone, for a task of a branch-owning group, whose base (the
    /// `parent`) is the group's branch. A remote without it refuses the start with
    /// [`FailureReason::GroupBranchMissing`]; a fetch that fails refuses it with
    /// [`FailureReason::RemoteUnreachable`]. The local branch of that name is never read, so a
    /// stale one is ignored.
    RemoteOnly,
}

/// Fetches `default_branch`, `branch` and `parent` from `origin` and decides where the start
/// cuts `branch` from (see the module documentation). The base is `parent` when the task is
/// stacked or in a branch-owning group, else `default_branch`; `source` says whether a base only
/// here may be used.
pub async fn prepare_start(
    target: &SyncTarget,
    branch: &str,
    default_branch: &str,
    parent: Option<&str>,
    source: BaseSource,
) -> Result<Cut, SyncError> {
    let git = target.git()?;
    let base = parent.unwrap_or(default_branch);
    let mut wanted = vec![default_branch, branch];
    wanted.extend(parent);
    wanted.sort_unstable();
    wanted.dedup();
    let unreachable = |error: SyncError| match source {
        BaseSource::Any => error,
        BaseSource::RemoteOnly => SyncError::new(
            FailureReason::RemoteUnreachable,
            format!(
                "the group branch {base} of {} could not be fetched from {ORIGIN}, so nothing \
                 was started: {}",
                target.repository, error.message
            ),
        ),
    };
    let on_remote = remote_heads(target, &git, &wanted)
        .await
        .map_err(unreachable)?;
    fetch(target, &git, &on_remote).await.map_err(unreachable)?;
    if source == BaseSource::RemoteOnly && !on_remote.iter().any(|name| name == base) {
        return Err(SyncError::new(
            FailureReason::GroupBranchMissing,
            format!(
                "{ORIGIN} of {} has no group branch {base}, which the task starts from; nothing \
                 was started and no local branch {base} was used",
                target.repository
            ),
        ));
    }
    let local = resolve(&git, &head_ref(branch)).await?;
    let remote = remote_tip(&git, &on_remote, branch).await?;
    match (local, remote) {
        (Some(local), Some(remote)) if local == remote => Ok(Cut::Local),
        (Some(local), Some(remote)) => {
            if is_ancestor(&git, &local, &remote).await? {
                if let Some(tree) = checked_out(&git, branch).await? {
                    return Err(SyncError::new(
                        FailureReason::WorktreeUnavailable,
                        format!(
                            "{branch} is behind {ORIGIN}/{branch} and checked out in {tree}; \
                             nothing was moved"
                        ),
                    ));
                }
                fast_forward(&git, branch, &remote, &local).await?;
                Ok(Cut::Local)
            } else if is_ancestor(&git, &remote, &local).await? {
                // Ahead of the remote: the job's give-back pushes it.
                Ok(Cut::Local)
            } else {
                Err(SyncError::new(
                    FailureReason::PushRejected,
                    format!(
                        "the local branch {branch} at {local} and {ORIGIN}/{branch} at {remote} \
                         of {} have diverged; nothing was overwritten",
                        target.repository
                    ),
                ))
            }
        }
        (Some(_), None) => Ok(Cut::Local),
        (None, Some(sha)) => Ok(Cut::Remote { sha }),
        (None, None) => {
            let sha = match (remote_tip(&git, &on_remote, base).await?, source) {
                (Some(sha), _) => Some(sha),
                (None, BaseSource::Any) => resolve(&git, &head_ref(base)).await?,
                // Checked above: the remote has the base.
                (None, BaseSource::RemoteOnly) => None,
            };
            Ok(Cut::Fresh { sha })
        }
    }
}

/// Makes sure `origin` of `target` has the group branch `group`, made from `default_branch` when
/// it has none ([`crate::group_branch::ensure`], through an absent lease, so a racing creator's
/// branch is adopted). Git runs with the target's variables, token and credential helper, as every
/// other sync command does ([`SyncTarget::project_git`]). A remote that
/// cannot be reached refuses with [`FailureReason::RemoteUnreachable`]; any other failure with
/// [`FailureReason::GroupBranchMissing`], saying what went wrong.
pub(crate) async fn ensure_group_branch(
    target: &SyncTarget,
    group: &str,
    default_branch: &str,
) -> Result<(), SyncError> {
    let missing = |message: String| {
        SyncError::new(
            FailureReason::GroupBranchMissing,
            format!(
                "the group branch {group} of {} could not be made on {ORIGIN}, so nothing was \
                 started: {message}",
                target.repository
            ),
        )
    };
    let git = target
        .project_git()
        .map_err(|error| missing(target.redact(&error.to_string())))?;
    let repo = crate::group_branch::GroupRepo::new(git, target.checkout(), ORIGIN);
    match crate::group_branch::ensure(&repo, group, default_branch).await {
        Ok(_) => Ok(()),
        Err(crate::group_branch::GroupBranchError::RemoteUnreachable(message)) => {
            Err(SyncError::new(
                FailureReason::RemoteUnreachable,
                format!(
                    "the group branch {group} of {} could not be made on {ORIGIN}, which could \
                     not be reached, so nothing was started: {}",
                    target.repository,
                    target.redact(&message)
                ),
            ))
        }
        Err(error) => Err(missing(target.redact(&error.to_string()))),
    }
}

/// What [`push`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pushed {
    /// `origin/<branch>` is the local branch now.
    Pushed,
    /// There is no local branch to push.
    NoBranch,
}

/// Pushes the local `branch` to the same branch on `origin`, never forced. A refusal because the
/// remote tip moved is [`FailureReason::PushRejected`] at once; any other failure is tried once
/// more, then reported with its reason.
pub async fn push(target: &SyncTarget, branch: &str) -> Result<Pushed, SyncError> {
    let git = target.git()?;
    if resolve(&git, &head_ref(branch)).await?.is_none() {
        return Ok(Pushed::NoBranch);
    }
    let refspec = format!("{}:{}", head_ref(branch), head_ref(branch));
    let args = ["push", "--porcelain", ORIGIN, refspec.as_str()];
    let mut said = String::new();
    for _ in 0..2 {
        let output = output(&git, &args).await?;
        if output.status.success() {
            return Ok(Pushed::Pushed);
        }
        said = target.redact(&both_streams(&output));
        if moved_remote_tip(&said) {
            return Err(SyncError::new(
                FailureReason::PushRejected,
                format!(
                    "{ORIGIN}/{branch} of {} moved on; the push was refused and {branch} stays \
                     as it is: {said}",
                    target.repository
                ),
            ));
        }
    }
    let reason = push_failure_reason(&said);
    let hint = if reason == FailureReason::ForgeAccessRefused {
        " (the token needs Workflows: write for a fine-grained token, or the workflow scope for a \
         classic token)"
    } else {
        ""
    };
    Err(SyncError::new(
        reason,
        format!(
            "pushing {branch} to {ORIGIN} of {} failed twice{hint}: {said}",
            target.repository
        ),
    ))
}

/// The reason for a push that failed twice, from what git said.
fn push_failure_reason(said: &str) -> FailureReason {
    let lower = said.to_lowercase();
    match classify_git_failure(said) {
        FailureReason::HostingRateLimit => FailureReason::HostingRateLimit,
        _ if lower.contains("refusing to allow") && lower.contains("workflow") => {
            FailureReason::ForgeAccessRefused
        }
        _ if said.contains("[remote rejected]") => FailureReason::PushRejected,
        other => other,
    }
}

/// Fetches `branch` from `origin` now and answers its tip; `None` when `origin` has no such
/// branch. The commits are in the checkout's object store afterwards, so a merge of the tip needs
/// nothing more. This is how a runner reads the branch of a parent another job pushed.
pub async fn fetch_tip(target: &SyncTarget, branch: &str) -> Result<Option<String>, SyncError> {
    let git = target.git()?;
    let on_remote = remote_heads(target, &git, &[branch]).await?;
    if on_remote.is_empty() {
        return Ok(None);
    }
    fetch(target, &git, &on_remote).await?;
    resolve(&git, &tracking_ref(branch)).await
}

/// The ref on `origin` that holds the work-in-progress snapshot of the task `task_id`.
pub fn wip_ref(task_id: &str) -> String {
    format!("refs/bongos/wip/{task_id}")
}

/// The author and committer of a snapshot commit.
const SNAPSHOT_IDENTITY: (&str, &str) = ("bongos", "bongos@localhost");

/// Commits the whole state of `worktree`, a work tree of the target's repository: its tracked
/// changes, its uncommitted and its untracked files (those `.gitignore` does not ignore). The
/// commit's parent is the tip of the local branch `run_branch`. The work goes through a temporary
/// index in a directory of its own, seeded from the parent's tree, so the worktree, its index and
/// its `HEAD` are left byte for byte as they were and no ref moves. The snapshot commit.
pub async fn snapshot(
    target: &SyncTarget,
    worktree: &Path,
    run_branch: &str,
) -> Result<String, SyncError> {
    snapshot_guarded(target, worktree, run_branch, &SnapshotGuard::default()).await
}

/// Paths a give-back snapshot must never hold: the run's documents view and the project
/// documents the run wrote. Those belong to the project repository and never reach a code
/// repository's remote. The empty guard (the default) refuses nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SnapshotGuard {
    /// The run's documents view directory.
    pub view_dir: Option<PathBuf>,
    /// The repository paths of the documents the run wrote; those under `definitions/tasks/`
    /// are refused in a snapshot's tree.
    pub written: Vec<String>,
}

/// The prefix of the repository paths of task documents.
const TASK_DOCUMENTS_PREFIX: &str = "definitions/tasks/";

/// `path` as a tree path: no `.` or empty segment (so no leading `./`, no `//`).
fn tree_path(path: &str) -> String {
    path.split('/')
        .filter(|segment| !segment.is_empty() && *segment != ".")
        .collect::<Vec<_>>()
        .join("/")
}

impl SnapshotGuard {
    /// The guard of a run's view directory and the repository paths it wrote, each a tree path.
    pub fn new(view_dir: Option<PathBuf>, written: impl IntoIterator<Item = String>) -> Self {
        let mut written: Vec<String> = written.into_iter().map(|path| tree_path(&path)).collect();
        written.sort();
        written.dedup();
        Self { view_dir, written }
    }

    fn is_empty(&self) -> bool {
        self.view_dir.is_none() && self.written.is_empty()
    }

    /// The view directory's path in `worktree`'s tree, when it is inside `worktree`. A relative
    /// view directory is taken relative to `worktree`.
    fn view_in_tree(&self, worktree: &Path) -> Option<String> {
        let view = self.view_dir.as_ref()?;
        let view = if view.is_relative() {
            worktree.join(view)
        } else {
            view.clone()
        };
        let canonical = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let inside = |view: &Path, tree: &Path| {
            let rel = view.strip_prefix(tree).ok()?;
            rel.components()
                .all(|part| part != std::path::Component::ParentDir)
                .then(|| tree_path(&rel.to_string_lossy().replace('\\', "/")))
        };
        // A path with a `..` in it is only compared once resolved.
        inside(&view, worktree).or_else(|| inside(&canonical(&view), &canonical(worktree)))
    }

    /// The first path of `paths` (a snapshot tree's paths in `worktree`) it refuses, and why.
    pub fn refusal<'a>(
        &self,
        worktree: &Path,
        paths: impl IntoIterator<Item = &'a str>,
    ) -> Option<String> {
        let view = self.view_in_tree(worktree);
        let written: Vec<String> = self
            .written
            .iter()
            .map(|path| tree_path(path))
            .filter(|path| path.starts_with(TASK_DOCUMENTS_PREFIX))
            .collect();
        for path in paths {
            if let Some(view) = &view
                && (view.is_empty()
                    || path == view
                    || path
                        .strip_prefix(view.as_str())
                        .is_some_and(|rest| rest.starts_with('/')))
            {
                return Some(format!("{path} is inside the run's documents view"));
            }
            if written.iter().any(|written| written == path) {
                return Some(format!("{path} is a document the run wrote"));
            }
        }
        None
    }
}

/// [`snapshot`] that refuses, with [`FailureReason::ProtectedPath`], a tree `guard` refuses; no
/// commit is made then.
async fn snapshot_guarded(
    target: &SyncTarget,
    worktree: &Path,
    run_branch: &str,
    guard: &SnapshotGuard,
) -> Result<String, SyncError> {
    let git = target.git()?;
    let parent = resolve(&git, &head_ref(run_branch)).await?.ok_or_else(|| {
        SyncError::new(
            FailureReason::WorktreeUnavailable,
            format!(
                "the run branch {run_branch} of {} is gone",
                target.repository
            ),
        )
    })?;
    let scratch = tempfile::Builder::new()
        .prefix("bongos-snapshot-")
        .tempdir()
        .map_err(|error| {
            SyncError::new(
                FailureReason::WorktreeUnavailable,
                format!("no directory for the snapshot's index: {error}"),
            )
        })?;
    let (name, email) = SNAPSHOT_IDENTITY;
    // The job wrote the tree: its protections apply (no hook, no filter driver, no submodule).
    let tree_git = git
        .for_git_dir(git.git_dir(), Some(worktree.to_path_buf()))
        .untrusted_tree()
        .env("GIT_INDEX_FILE", scratch.path().join("index"))
        .env("GIT_AUTHOR_NAME", name)
        .env("GIT_AUTHOR_EMAIL", email)
        .env("GIT_COMMITTER_NAME", name)
        .env("GIT_COMMITTER_EMAIL", email);
    local(&tree_git, &["read-tree", &parent]).await?;
    local(&tree_git, &["add", "-A"]).await?;
    let tree = local(&tree_git, &["write-tree"]).await?;
    if !guard.is_empty() {
        let listed = local(
            &tree_git,
            &["ls-tree", "-r", "-t", "-z", "--name-only", &tree],
        )
        .await?;
        if let Some(why) =
            guard.refusal(worktree, listed.split('\0').filter(|path| !path.is_empty()))
        {
            return Err(SyncError::new(
                FailureReason::ProtectedPath,
                format!(
                    "the snapshot of {run_branch} in {} was refused: {why}",
                    target.repository
                ),
            ));
        }
    }
    let message = format!("work in progress on {run_branch}");
    local(
        &tree_git,
        &["commit-tree", &tree, "-p", &parent, "-m", &message],
    )
    .await
}

/// Force-pushes the snapshot `commit` to the task's [`wip_ref`] on `origin`: one push of a
/// complete commit, which replaces the task's earlier snapshot. Tried once; a failure is the
/// caller's to drop, as the next snapshot replaces it.
pub async fn push_snapshot(
    target: &SyncTarget,
    task_id: &str,
    commit: &str,
) -> Result<(), SyncError> {
    let git = target.git()?;
    let refspec = format!("+{commit}:{}", wip_ref(task_id));
    remote(
        target,
        &git,
        &["push", "--quiet", "--porcelain", ORIGIN, &refspec],
    )
    .await
    .map(drop)
}

/// [`snapshot`] of `worktree`, then [`push_snapshot`] of it for `task_id`. The pushed commit. A
/// tree `guard` refuses is neither committed nor pushed ([`FailureReason::ProtectedPath`]).
pub async fn snapshot_and_push(
    target: &SyncTarget,
    task_id: &str,
    worktree: &Path,
    run_branch: &str,
    guard: &SnapshotGuard,
) -> Result<String, SyncError> {
    let commit = snapshot_guarded(target, worktree, run_branch, guard).await?;
    push_snapshot(target, task_id, &commit).await?;
    Ok(commit)
}

/// Deletes the task's [`wip_ref`] on `origin`; one that is not there is no error.
pub async fn delete_snapshot(target: &SyncTarget, task_id: &str) -> Result<(), SyncError> {
    let git = target.git()?;
    let refspec = format!(":{}", wip_ref(task_id));
    let output = output(&git, &["push", "--porcelain", ORIGIN, &refspec]).await?;
    if output.status.success() {
        return Ok(());
    }
    let said = target.redact(&both_streams(&output));
    if said.contains("remote ref does not exist") {
        return Ok(());
    }
    Err(SyncError::new(
        classify_git_failure(&said),
        format!(
            "deleting {} on {ORIGIN} of {} failed: {said}",
            wip_ref(task_id),
            target.repository
        ),
    ))
}

/// The work tree of a running job to snapshot: its path and the run branch it is on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunWork {
    pub worktree: PathBuf,
    pub run_branch: String,
}

/// Orders a job's timed snapshots before its end: each timed snapshot holds it while it pushes,
/// and the job's end [`SnapshotGate::close`]s it before its last snapshot, so no timed push lands
/// after the end's pushes and no snapshot is taken after it.
#[derive(Clone, Default)]
pub struct SnapshotGate(Arc<futures::lock::Mutex<bool>>);

impl SnapshotGate {
    /// Waits for a timed snapshot in flight, then lets no other start.
    pub async fn close(&self) {
        *self.0.lock().await = true;
    }
}

/// The timed driver of a running job's snapshots: at each item of `ticks` (one every
/// `push_interval_minutes` in the app) it takes a [`snapshot_and_push`] of `work` for `task_id`
/// and hands what came of it to `report`. A failure is dropped there (logged), and the next tick
/// pushes a newer snapshot. Returns when `ticks` ends or at the first tick after `gate` closed.
/// Each snapshot is guarded by what `guard` returns at its tick (the run's writes grow as it
/// runs); one it refuses is not pushed.
pub async fn snapshot_every(
    ticks: impl Stream<Item = ()>,
    gate: &SnapshotGate,
    target: &SyncTarget,
    task_id: &str,
    work: &RunWork,
    guard: impl Fn() -> SnapshotGuard,
    mut report: impl FnMut(&Result<String, SyncError>),
) {
    let mut ticks = std::pin::pin!(ticks);
    while ticks.next().await.is_some() {
        let closed = gate.0.lock().await;
        if *closed {
            return;
        }
        let pushed =
            snapshot_and_push(target, task_id, &work.worktree, &work.run_branch, &guard()).await;
        drop(closed);
        if let Err(error) = &pushed {
            log::warn!("branch sync: a snapshot of {task_id} was dropped: {error}");
        }
        report(&pushed);
    }
}

/// What a job's end gives back: the task branch, and the work in a last snapshot first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GiveBack {
    pub task_id: String,
    pub branch: String,
    /// The job's run worktree, when it ran in one this process knows.
    pub work: Option<RunWork>,
    /// Whether the job succeeded; only then is the snapshot ref deleted.
    pub succeeded: bool,
    /// What the last snapshot must not hold; a snapshot it refuses fails the give-back.
    pub guard: SnapshotGuard,
}

/// What a give-back did: the push, the task branch commit it concerns and the last snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GivenBack {
    pub pushed: Pushed,
    /// The task branch commit the push sent, or the local branch commit when nothing was pushed;
    /// `None` when there is no local branch.
    pub tip: Option<String>,
    /// The commit the last snapshot wrote; `None` when none was taken (or the non-strict
    /// give-back dropped its failure).
    pub snapshot: Option<String>,
}

/// The last snapshot of a give-back, guarded by its [`SnapshotGuard`], then pushed.
async fn last_snapshot(
    target: &SyncTarget,
    give_back: &GiveBack,
    work: &RunWork,
) -> Result<String, SyncError> {
    let commit =
        snapshot_guarded(target, &work.worktree, &work.run_branch, &give_back.guard).await?;
    push_snapshot(target, &give_back.task_id, &commit).await?;
    Ok(commit)
}

/// Ends a job's sync: the last snapshot of its work (a failure is logged and dropped), then the
/// plain [`push`] of the task branch. When the job succeeded and the branch was pushed, the
/// task's snapshot ref is deleted; otherwise (a failed or dead job, a refused push) it is kept,
/// with the work in it. What the push came to. A snapshot the guard refuses is not dropped: the
/// give-back fails with it ([`FailureReason::ProtectedPath`]) and pushes nothing.
pub async fn give_back(target: &SyncTarget, give_back: &GiveBack) -> Result<GivenBack, SyncError> {
    let mut snapshot = None;
    if let Some(work) = &give_back.work {
        match last_snapshot(target, give_back, work).await {
            Ok(commit) => snapshot = Some(commit),
            Err(error) if error.reason == FailureReason::ProtectedPath => return Err(error),
            Err(error) => log::warn!(
                "branch sync: the last snapshot of {} was dropped: {error}",
                give_back.task_id
            ),
        }
    }
    push_given_back(target, give_back, snapshot).await
}

/// [`give_back`] for an end that releases the task's claim afterwards: a last snapshot that
/// fails (or that the guard refuses) is the give-back's error and nothing is pushed after it, so
/// the claim is kept rather than released with work that never reached `origin`.
pub async fn give_back_strict(
    target: &SyncTarget,
    give_back: &GiveBack,
) -> Result<GivenBack, SyncError> {
    let mut snapshot = None;
    if let Some(work) = &give_back.work {
        snapshot = Some(last_snapshot(target, give_back, work).await?);
    }
    push_given_back(target, give_back, snapshot).await
}

/// The task branch's push of a give-back, after its last snapshot.
async fn push_given_back(
    target: &SyncTarget,
    give_back: &GiveBack,
    snapshot: Option<String>,
) -> Result<GivenBack, SyncError> {
    let pushed = push(target, &give_back.branch).await?;
    // With no branch pushed, the snapshot may hold the only copy of the work: it is kept.
    if give_back.succeeded
        && pushed == Pushed::Pushed
        && let Err(error) = delete_snapshot(target, &give_back.task_id).await
    {
        log::warn!(
            "branch sync: the snapshot of {} was not deleted: {error}",
            give_back.task_id
        );
    }
    let git = target.git()?;
    let tip = resolve(&git, &head_ref(&give_back.branch)).await?;
    Ok(GivenBack {
        pushed,
        tip,
        snapshot,
    })
}

/// The tree a given-back task's work is at on `origin`, as a hosted note counts tries on it: the
/// tree of the task's snapshot ([`wip_ref`]) when it descends from the task branch's tip there,
/// else the tree of that tip (never a comparison of commit times). `None` when `origin` has
/// neither. Commits this checkout lacks are fetched first.
pub async fn given_back_tree(
    target: &SyncTarget,
    task_id: &str,
    branch: &str,
) -> Result<Option<String>, SyncError> {
    let git = target.git()?;
    let snapshot_ref = wip_ref(task_id);
    let branch_ref = head_ref(branch);
    let listing = remote(
        target,
        &git,
        &["ls-remote", ORIGIN, &branch_ref, &snapshot_ref],
    )
    .await?;
    let listed = |wanted: &str| {
        listing
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .find(|(_, name)| *name == wanted)
            .map(|(sha, _)| sha.to_string())
    };
    let (tip, snapshot) = (listed(&branch_ref), listed(&snapshot_ref));
    let mut missing = Vec::new();
    for (sha, reference) in [(&tip, &branch_ref), (&snapshot, &snapshot_ref)] {
        if let Some(sha) = sha
            && resolve(&git, sha).await?.is_none()
        {
            missing.push(reference.clone());
        }
    }
    if !missing.is_empty() {
        let mut args = vec!["fetch", "--quiet", "--no-tags", ORIGIN];
        args.extend(missing.iter().map(String::as_str));
        remote(target, &git, &args).await?;
    }
    let commit = match (tip, snapshot) {
        (Some(tip), Some(snapshot)) if is_ancestor(&git, &tip, &snapshot).await? => snapshot,
        (Some(tip), _) => tip,
        (None, Some(snapshot)) => snapshot,
        (None, None) => return Ok(None),
    };
    local(&git, &["rev-parse", &format!("{commit}^{{tree}}")])
        .await
        .map(Some)
}

/// The default branch of the repository the task `task_id` has its branch in, as the repository
/// declares it; `None` when it declares none (or the task is not known).
pub fn task_default_branch(task_id: &str, cx: &App) -> Option<String> {
    let tree = WorkStore::global(cx)?.read(cx).snapshot()?;
    let repositories = RepositorySource::all(cx);
    resolve_repository(&tree, task_id, &repositories)?
        .default_branch
        .clone()
}

/// The names the task branch `branch` changed since its merge base with the default branch,
/// with the commit the branch is at here. The default branch is `base` when the repository
/// declares one (its fetched `origin/<base>`, else the local `<base>`), else the checkout's
/// `origin/HEAD`, else `main` the same way. Read from this checkout alone (no fetch): it runs
/// right after the branch was pushed. A rename names both its old and its new name. An error
/// when the branch or the default branch is not here, or git fails.
pub async fn changed_since_base(
    target: &SyncTarget,
    branch: &str,
    base: Option<&str>,
) -> Result<(String, Vec<String>), SyncError> {
    let git = target.git()?;
    let missing = |what: String| SyncError::new(FailureReason::WorktreeUnavailable, what);
    let head = resolve(&git, &head_ref(branch))
        .await?
        .ok_or_else(|| missing(format!("the branch {branch} is not in this checkout")))?;
    let candidates = match base {
        Some(base) => vec![tracking_ref(base), head_ref(base)],
        None => vec![
            format!("refs/remotes/{ORIGIN}/HEAD"),
            tracking_ref("main"),
            head_ref("main"),
        ],
    };
    let mut base_tip = None;
    for reference in &candidates {
        if let Some(sha) = resolve(&git, reference).await? {
            base_tip = Some(sha);
            break;
        }
    }
    let base_tip = base_tip.ok_or_else(|| {
        missing(format!(
            "the default branch {} is not in this checkout",
            base.unwrap_or("main")
        ))
    })?;
    let merge_base = local(&git, &["merge-base", &base_tip, &head]).await?;
    let output = output(
        &git,
        &[
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            &merge_base,
            &head,
        ],
    )
    .await?;
    if !output.status.success() {
        return Err(missing(format!(
            "git diff failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let names = output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .collect();
    Ok((head, names))
}

/// Where a lane job's run branch starts, once [`run_start`] synced the task branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunStart {
    /// The task branch's tip.
    pub task_tip: String,
    /// The commit the run branch starts at: the task's snapshot when it descends from
    /// `task_tip`, else `task_tip`.
    pub start: String,
}

/// Syncs the task branch `branch` of `task_id` as [`prepare_start`] does (a branch only on
/// `origin` is made here at its tip), then decides where a lane job's run branch starts: at the
/// task's snapshot ([`wip_ref`]) when `origin` has one that descends from the branch's tip, else
/// at that tip. `None` when the branch is neither here nor on `origin`.
pub async fn run_start(
    target: &SyncTarget,
    task_id: &str,
    branch: &str,
) -> Result<Option<RunStart>, SyncError> {
    let cut = prepare_start(target, branch, branch, None, BaseSource::Any).await?;
    let git = target.git()?;
    let task_tip = match cut {
        Cut::Local => resolve(&git, &head_ref(branch)).await?,
        Cut::Remote { sha } => {
            // Made only while it is still missing.
            local(&git, &["update-ref", &head_ref(branch), &sha, ""]).await?;
            Some(sha)
        }
        Cut::Fresh { .. } => None,
    };
    let Some(task_tip) = task_tip else {
        return Ok(None);
    };
    // The snapshot only refines the start: the task branch's tip is a valid start without it, so
    // a snapshot that cannot be fetched or checked is logged and skipped, never a failed start.
    let snapshot = match fetch_snapshot(target, &git, task_id).await {
        Ok(snapshot) => snapshot,
        Err(error) => {
            log::warn!(
                "branch sync: the snapshot of {task_id} could not be fetched ({error}); \
                 the run starts at {branch} at {task_tip}"
            );
            None
        }
    };
    let descends = match &snapshot {
        Some(snapshot) => match is_ancestor(&git, &task_tip, snapshot).await {
            Ok(descends) => descends,
            Err(error) => {
                log::warn!(
                    "branch sync: the snapshot {snapshot} of {task_id} could not be checked \
                     ({error}); it is ignored"
                );
                false
            }
        },
        None => false,
    };
    let start = match snapshot {
        Some(snapshot) if descends => snapshot,
        Some(snapshot) => {
            log::info!(
                "branch sync: the snapshot {snapshot} of {task_id} does not descend from \
                 {branch} at {task_tip}; it is ignored"
            );
            task_tip.clone()
        }
        None => task_tip.clone(),
    };
    Ok(Some(RunStart { task_tip, start }))
}

/// The task's snapshot ([`wip_ref`]) on `origin`, fetched here, when it descends from `tip` and
/// is not `tip` itself: the work a dead or ended job of the task pushed on top of the branch.
/// `None` when `origin` has none, or one that does not descend from `tip`.
pub async fn snapshot_from(
    target: &SyncTarget,
    task_id: &str,
    tip: &str,
) -> Result<Option<String>, SyncError> {
    let git = target.git()?;
    match fetch_snapshot(target, &git, task_id).await? {
        Some(snapshot) if snapshot != tip && is_ancestor(&git, tip, &snapshot).await? => {
            Ok(Some(snapshot))
        }
        Some(snapshot) => {
            log::info!(
                "branch sync: the snapshot {snapshot} of {task_id} does not descend from {tip}; \
                 it is ignored"
            );
            Ok(None)
        }
        None => Ok(None),
    }
}

/// Fetches the task's snapshot from `origin` into the same ref here; its commit, `None` when
/// `origin` has none.
async fn fetch_snapshot(
    target: &SyncTarget,
    git: &SafeGit,
    task_id: &str,
) -> Result<Option<String>, SyncError> {
    let reference = wip_ref(task_id);
    let listing = remote(target, git, &["ls-remote", ORIGIN, &reference]).await?;
    let listed = listing
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .any(|(_, name)| name == reference);
    if !listed {
        return Ok(None);
    }
    let refspec = format!("+{reference}:{reference}");
    remote(
        target,
        git,
        &["fetch", "--quiet", "--no-tags", ORIGIN, &refspec],
    )
    .await?;
    resolve(git, &reference).await
}

/// The file, in the git directory of a task's worktree, that records its setup command ran.
pub const SETUP_DONE_FILE: &str = "bongos-setup-done";

/// Runs `command` in `worktree` ([`run_setup_command`]) unless it already ran there: a success
/// is recorded in [`SETUP_DONE_FILE`] in the worktree's own git directory (a linked worktree's,
/// or a primary checkout's `.git`), outside its working tree, so a start that finds the worktree
/// again runs nothing. Whether it ran now.
pub async fn run_setup_once(command: &str, worktree: &Path) -> Result<bool, String> {
    let marker = git_dir(worktree)
        .await
        .map(|git_dir| git_dir.join(SETUP_DONE_FILE));
    if marker.as_deref().is_some_and(Path::exists) {
        return Ok(false);
    }
    run_setup_command(command, worktree).await?;
    if let Some(marker) = marker
        && let Err(error) = std::fs::write(&marker, format!("{command}\n"))
    {
        log::warn!("recording the setup of {}: {error}", worktree.display());
    }
    Ok(true)
}

/// The git directory of the work tree `worktree`, as `git rev-parse --absolute-git-dir` says;
/// `None` when git cannot tell.
async fn git_dir(worktree: &Path) -> Option<PathBuf> {
    let output = bongos_git::GitCommand::new("git", &bongos_git::EnvPolicy::PLAIN)
        .args(["rev-parse", "--absolute-git-dir"])
        .current_dir(worktree)
        .output()
        .await
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (output.status.success() && !text.is_empty()).then(|| PathBuf::from(text))
}

/// Runs the repository's setup command `command` in `worktree` with the shell, as a program node
/// runs: no input, its output kept for the error. The error says how it failed.
pub async fn run_setup_command(command: &str, worktree: &Path) -> Result<(), String> {
    let output = util::command::new_command("sh")
        .arg("-c")
        .arg(command)
        .current_dir(worktree)
        .stdin(util::command::Stdio::null())
        .stdout(util::command::Stdio::piped())
        .stderr(util::command::Stdio::piped())
        .output()
        .await
        .map_err(|error| format!("the setup command `{command}` did not start: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    Err(format!(
        "the setup command `{command}` failed in {} ({}): {}",
        worktree.display(),
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}

fn head_ref(branch: &str) -> String {
    format!("refs/heads/{branch}")
}

fn tracking_ref(branch: &str) -> String {
    format!("refs/remotes/{ORIGIN}/{branch}")
}

/// Whether git's push output says the remote tip is not an ancestor of what was pushed.
fn moved_remote_tip(said: &str) -> bool {
    said.contains("[rejected]") || said.contains("non-fast-forward") || said.contains("fetch first")
}

fn both_streams(output: &Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    format!("{} {}", stdout.trim(), stderr.trim())
        .trim()
        .to_string()
}

/// Runs `args` and returns what git did, whatever its exit status.
async fn output(git: &SafeGit, args: &[&str]) -> Result<Output, SyncError> {
    let not_run = |error: String| SyncError::new(FailureReason::WorktreeUnavailable, error);
    let mut command = git
        .command(args)
        .await
        .map_err(|error| not_run(format!("{error:#}")))?;
    command
        .stdin(util::command::Stdio::null())
        .stdout(util::command::Stdio::piped())
        .stderr(util::command::Stdio::piped());
    command
        .output()
        .await
        .map_err(|error| not_run(format!("cannot run git: {error}")))
}

/// Runs a local `args` that must succeed; its trimmed standard output.
async fn local(git: &SafeGit, args: &[&str]) -> Result<String, SyncError> {
    let output = output(git, args).await?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).trim().to_string());
    }
    Err(SyncError::new(
        FailureReason::WorktreeUnavailable,
        format!(
            "git {} failed: {}",
            args.first().copied().unwrap_or_default(),
            String::from_utf8_lossy(&output.stderr).trim()
        ),
    ))
}

/// The fetched tip of `origin/<name>`; `None` when `origin` has no such branch (a stale
/// remote-tracking ref of a deleted branch is not read).
async fn remote_tip(
    git: &SafeGit,
    on_remote: &[String],
    name: &str,
) -> Result<Option<String>, SyncError> {
    if on_remote.iter().any(|known| known == name) {
        resolve(git, &tracking_ref(name)).await
    } else {
        Ok(None)
    }
}

/// The commit `reference` names, `None` when it does not exist.
async fn resolve(git: &SafeGit, reference: &str) -> Result<Option<String>, SyncError> {
    let commit = format!("{reference}^{{commit}}");
    let output = output(git, &["rev-parse", "--verify", "--quiet", &commit]).await?;
    Ok(output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string()))
}

async fn is_ancestor(git: &SafeGit, ancestor: &str, of: &str) -> Result<bool, SyncError> {
    let output = output(git, &["merge-base", "--is-ancestor", ancestor, of]).await?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(SyncError::new(
            FailureReason::WorktreeUnavailable,
            format!(
                "git merge-base failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        )),
    }
}

/// The work tree `branch` is checked out in, if any.
async fn checked_out(git: &SafeGit, branch: &str) -> Result<Option<String>, SyncError> {
    let listing = local(git, &["worktree", "list", "--porcelain"]).await?;
    let wanted = format!("branch {}", head_ref(branch));
    let mut tree = None;
    for line in listing.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            tree = Some(path.to_string());
        } else if line == wanted {
            return Ok(tree);
        }
    }
    Ok(None)
}

/// Moves `branch` from `old` to `new`, only while it is still at `old`.
async fn fast_forward(git: &SafeGit, branch: &str, new: &str, old: &str) -> Result<(), SyncError> {
    let message = format!("fast-forward to {ORIGIN}/{branch}");
    local(
        git,
        &["update-ref", "-m", &message, &head_ref(branch), new, old],
    )
    .await
    .map(drop)
}

/// The names among `wanted` that `origin` has a branch of.
async fn remote_heads(
    target: &SyncTarget,
    git: &SafeGit,
    wanted: &[&str],
) -> Result<Vec<String>, SyncError> {
    let refs: Vec<String> = wanted.iter().map(|name| head_ref(name)).collect();
    let mut args = vec!["ls-remote", "--heads", ORIGIN];
    args.extend(refs.iter().map(String::as_str));
    let listing = remote(target, git, &args).await?;
    Ok(listing
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .filter_map(|(_, name)| name.strip_prefix("refs/heads/"))
        .filter(|name| wanted.contains(name))
        .map(str::to_string)
        .collect())
}

/// Fetches `names` from `origin` into their remote-tracking refs.
async fn fetch(target: &SyncTarget, git: &SafeGit, names: &[String]) -> Result<(), SyncError> {
    if names.is_empty() {
        return Ok(());
    }
    let refspecs: Vec<String> = names
        .iter()
        .map(|name| format!("+{}:{}", head_ref(name), tracking_ref(name)))
        .collect();
    let mut args = vec!["fetch", "--quiet", "--no-tags", ORIGIN];
    args.extend(refspecs.iter().map(String::as_str));
    remote(target, git, &args).await.map(drop)
}

/// Runs `args`, which reach `origin`; a failure is an environment reason from git's output.
async fn remote(target: &SyncTarget, git: &SafeGit, args: &[&str]) -> Result<String, SyncError> {
    let output = output(git, args).await?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).trim().to_string());
    }
    let said = target.redact(String::from_utf8_lossy(&output.stderr).trim());
    Err(SyncError::new(
        classify_git_failure(&said),
        format!(
            "git {} of {} from {ORIGIN} failed: {said}",
            args.first().copied().unwrap_or_default(),
            target.repository
        ),
    ))
}

#[cfg(test)]
#[path = "branch_sync_tests.rs"]
mod tests;
