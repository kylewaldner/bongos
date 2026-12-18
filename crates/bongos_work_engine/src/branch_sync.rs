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
//!   says the host's rate limit refused it).
//! - When a lane's job ends, [`push`] pushes the task branch to `origin`, never forced: a remote
//!   tip that moved refuses it with [`FailureReason::PushRejected`] and the branch stays as it
//!   is. A push that fails otherwise is tried once more before it is reported.

use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Output;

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
    fn new(reason: FailureReason, message: impl Into<String>) -> Self {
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

/// Fetches `default_branch`, `branch` and `parent` from `origin` and decides where the start
/// cuts `branch` from (see the module documentation). The base is `parent` when the task is
/// stacked, else `default_branch`.
pub async fn prepare_start(
    target: &SyncTarget,
    branch: &str,
    default_branch: &str,
    parent: Option<&str>,
) -> Result<Cut, SyncError> {
    let git = target.git()?;
    let base = parent.unwrap_or(default_branch);
    let mut wanted = vec![default_branch, branch];
    wanted.extend(parent);
    wanted.sort_unstable();
    wanted.dedup();
    let on_remote = remote_heads(target, &git, &wanted).await?;
    fetch(target, &git, &on_remote).await?;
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
            let sha = match remote_tip(&git, &on_remote, base).await? {
                Some(sha) => Some(sha),
                None => resolve(&git, &head_ref(base)).await?,
            };
            Ok(Cut::Fresh { sha })
        }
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
    let reason = match classify_git_failure(&said) {
        FailureReason::HostingRateLimit => FailureReason::HostingRateLimit,
        _ if said.contains("[remote rejected]") => FailureReason::PushRejected,
        other => other,
    };
    Err(SyncError::new(
        reason,
        format!(
            "pushing {branch} to {ORIGIN} of {} failed twice: {said}",
            target.repository
        ),
    ))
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
    let output = util::command::new_command("git")
        .args(["rev-parse", "--absolute-git-dir"])
        .current_dir(worktree)
        .stdin(util::command::Stdio::null())
        .stdout(util::command::Stdio::piped())
        .stderr(util::command::Stdio::piped())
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
