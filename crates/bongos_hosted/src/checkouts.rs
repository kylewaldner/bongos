//! The clones of a project's declared code repositories, under `<state dir>/repositories/<name>`.
//!
//! [`prepare`] clones each repository in full (no partial clone filter: a private git on the clone
//! shares its object directory with no promisor remote, so every blob must be there), or fetches
//! it when a valid clone is already there. A clone that a killed git left behind (its `HEAD` does not
//! resolve) is removed and cloned again. Each clone's own configuration names the declared URL
//! as `origin` and, as `credential.helper`, the headless binary in its `--git-credential <NAME>`
//! mode, which answers git with the value of the environment variable `NAME`. The token is set
//! in the environment of the git command alone, so it is written to no file, URL or argument.
//!
//! When the clone path holds no valid clone, the paths a [`Repository`] lists in `keep` (a restored
//! keyed cache under the clone path) survive: each one that is a real directory is renamed into
//! `<state dir>/cache-hold/<name>/<i>`, the rest is removed, the clone is made, and each held path
//! is renamed back where the clone has nothing (a path the clone tracks wins, and the held copy is
//! removed). A symlink, a path with a symlink above it, or a path that does not stay inside the
//! clone is never held and never followed. A hold left by a failed clone or a crash is removed
//! before the next one. This takes one job per runner.
//!
//! A clone or fetch that fails is an error naming the repository and its secret, classified as
//! [`FailureReason::RepositoryUnavailable`], or [`FailureReason::HostingRateLimit`] when git's
//! output says the host's rate limit refused it ([`classify_git_failure`]). A fresh clone that
//! fails in a transient way (a dropped connection, a name that does not resolve, a stall: see
//! [`is_transient_git_failure`]) is removed and tried again, up to three times with a growing
//! pause; a clone that runs 30 minutes is stopped, and so is one that moves under 1000 bytes a
//! second for a minute. A refusal (authentication, not found) and a rate limit are not retried,
//! and neither is a fetch.

use std::{
    ffi::OsString,
    fmt, fs, io,
    path::{Component, Path, PathBuf},
    process::Output,
    time::Duration,
};

use bongos_confine::safe_git::SafeGit;
use bongos_hosted_model::plan::PlanRepository;
use bongos_hosted_model::tokens::TokenRef;
use bongos_workflow_model::FailureReason;

use crate::cache_words::WarmRepository;

/// The folder of the state directory that holds the clones.
pub const REPOSITORIES_DIR: &str = "repositories";

/// The folder of the state directory where [`prepare`] holds the kept paths of a repository
/// (`<state dir>/cache-hold/<name>/<i>`) while it makes the clone.
pub const HOLD_DIR: &str = "cache-hold";

/// The flag of the headless binary that answers git's credential requests.
const CREDENTIAL_FLAG: &str = "--git-credential";

/// One declared code repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repository {
    /// The folder its clone gets under `<state dir>/repositories`.
    pub name: String,
    /// The URL it is cloned and fetched from; it holds no credential.
    pub url: String,
    /// The environment variable (the secret's name) that holds its token.
    pub token_variable: String,
    /// Paths relative to its clone that a restore may have put there before the clone exists
    /// (a restored keyed cache): kept across a fresh clone ([`prepare`]), see [`HOLD_DIR`].
    pub keep: Vec<String>,
}

impl Repository {
    /// A repository cloned from `url` into the folder `name`, with the token `token` names.
    pub fn new(
        name: impl Into<String>,
        url: impl Into<String>,
        token: TokenRef,
        keep: Vec<String>,
    ) -> Self {
        Self {
            name: name.into(),
            url: url.into(),
            token_variable: token.secret_name().as_str().to_string(),
            keep,
        }
    }

    /// A declared repository of a hosted plan, keeping `keep` across a fresh clone.
    pub fn for_plan(repository: &PlanRepository, keep: Vec<String>) -> Self {
        Self::new(
            repository.name.as_str(),
            repository.url.as_str(),
            repository.token_ref(),
            keep,
        )
    }

    /// The repository a warm checkout reads.
    pub fn for_warm(repository: &WarmRepository) -> Self {
        Self::new(
            repository.name.as_str(),
            repository.url.as_str(),
            TokenRef::new(repository.token.as_str()),
            Vec::new(),
        )
    }

    /// The token the repository is cloned and fetched with, by name.
    pub fn token(&self) -> TokenRef {
        TokenRef::new(self.token_variable.as_str())
    }
}

/// A repository that could not be cloned or fetched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckoutError {
    repository: String,
    secret: String,
    reason: FailureReason,
    detail: String,
}

impl CheckoutError {
    fn new(repository: &Repository, reason: FailureReason, detail: impl Into<String>) -> Self {
        Self {
            repository: repository.name.clone(),
            secret: repository.token_variable.clone(),
            reason,
            detail: detail.into(),
        }
    }

    /// The failure reason a run records for it.
    pub fn failure_reason(&self) -> FailureReason {
        self.reason
    }

    /// The declared name of the repository.
    pub fn repository(&self) -> &str {
        &self.repository
    }

    /// The name of the secret that holds the repository's token.
    pub fn secret(&self) -> &str {
        &self.secret
    }

    /// What git or the file system said.
    pub fn detail(&self) -> &str {
        &self.detail
    }
}

/// What a clone or fetch that failed for `reason` says, without git's output (which can hold the
/// repository's URL).
pub fn failure_words(reason: FailureReason) -> &'static str {
    match reason {
        FailureReason::HostingRateLimit => "was refused by the host's rate limit",
        _ => "is unavailable",
    }
}

impl fmt::Display for CheckoutError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = failure_words(self.reason);
        write!(
            formatter,
            "repository {} {what} (token secret {}): {}",
            self.repository, self.secret, self.detail
        )
    }
}

impl std::error::Error for CheckoutError {}

/// The failure reason of a git clone or fetch that failed with `stderr`: the host's rate limit
/// ([`FailureReason::HostingRateLimit`]) when git reports one (HTTP 429, "too many requests",
/// "rate limit" or "secondary rate limit", the latter usually with a 403), otherwise
/// [`FailureReason::RepositoryUnavailable`].
pub fn classify_git_failure(stderr: &str) -> FailureReason {
    let text = stderr.to_ascii_lowercase();
    let rate_limited = ["rate limit", "rate-limit", "ratelimit", "too many requests"]
        .iter()
        .any(|phrase| text.contains(phrase))
        || ["http 429", "error: 429", "status 429", " 429 "]
            .iter()
            .any(|phrase| text.contains(phrase));
    if rate_limited {
        FailureReason::HostingRateLimit
    } else {
        FailureReason::RepositoryUnavailable
    }
}

/// Clones or fetches every repository in `repositories` under `<state_dir>/repositories`, each
/// with its token variable from this process's environment set for its git commands, and
/// configures the credential helper `headless --git-credential <NAME>` in each clone. Returns
/// the clones' paths in declaration order. With no repository, does nothing at all. Stops at the
/// first repository that fails.
pub async fn prepare(
    state_dir: &Path,
    headless: &Path,
    repositories: &[Repository],
) -> Result<Vec<PathBuf>, CheckoutError> {
    let lookup = |name: &str| std::env::var_os(name);
    prepare_with(state_dir, headless, repositories, &GitSetup::new(&lookup)).await
}

/// [`prepare`], and a clone that was already there is then moved to the tip of the remote's
/// default branch (see [`prepare_at_tip_with`]).
pub async fn prepare_at_tip(
    state_dir: &Path,
    headless: &Path,
    repositories: &[Repository],
) -> Result<Vec<PathBuf>, CheckoutError> {
    let lookup = |name: &str| std::env::var_os(name);
    prepare_at_tip_with(state_dir, headless, repositories, &GitSetup::new(&lookup)).await
}

/// Configures the credential helper `headless --git-credential <token_variable>` in the
/// repository-local configuration of the project checkout `checkout` (its `.git`).
pub async fn configure_checkout(
    checkout: &Path,
    token_variable: &str,
    headless: &Path,
) -> anyhow::Result<()> {
    let lookup = |_: &str| None;
    let setup = GitSetup::new(&lookup);
    let git = setup.git(SafeGit::new(checkout.join(".git"), checkout));
    let helper = credential_helper(headless, token_variable)?;
    write_helper(&git, &helper).await.map_err(|stderr| {
        anyhow::anyhow!(
            "configuring the credential helper of {}: {stderr}",
            checkout.display()
        )
    })?;
    Ok(())
}

/// How git is run: extra environment for every command (tests isolate git's configuration with
/// it) and where token values are looked up.
pub(crate) struct GitSetup<'a> {
    pub(crate) envs: Vec<(OsString, OsString)>,
    pub(crate) lookup: &'a dyn Fn(&str) -> Option<OsString>,
    /// How many times a fresh clone is tried when it fails in a transient way.
    pub(crate) clone_attempts: u32,
    /// The wait before the next clone attempt is this times the number of attempts made.
    pub(crate) clone_pause: Duration,
    /// How long one clone may run before it is stopped; `None` for no limit.
    pub(crate) clone_deadline: Option<Duration>,
}

impl<'a> GitSetup<'a> {
    pub(crate) fn new(lookup: &'a dyn Fn(&str) -> Option<OsString>) -> Self {
        Self {
            envs: Vec::new(),
            lookup,
            clone_attempts: 3,
            clone_pause: Duration::from_secs(5),
            clone_deadline: Some(Duration::from_secs(30 * 60)),
        }
    }

    /// `git` with this setup's environment, no prompt for a credential and no askpass program.
    fn git(&self, mut git: SafeGit) -> SafeGit {
        for (key, value) in &self.envs {
            git = git.env(key, value);
        }
        git.env("GIT_ASKPASS", "").config("core.askPass", "")
    }
}

/// [`prepare`] with `setup` running git.
pub(crate) async fn prepare_with(
    state_dir: &Path,
    headless: &Path,
    repositories: &[Repository],
    setup: &GitSetup<'_>,
) -> Result<Vec<PathBuf>, CheckoutError> {
    prepare_each(state_dir, headless, repositories, setup, false).await
}

/// [`prepare_with`], and a clone that was there already is moved to the tip of the remote's
/// default branch after its fetch: `git remote set-head origin --auto`, then a detached checkout
/// of `refs/remotes/origin/HEAD`, without `--force`, so a change in the work tree that the move
/// would overwrite fails it (an error naming the repository) instead of being lost. A fresh
/// clone is on that tip already.
pub(crate) async fn prepare_at_tip_with(
    state_dir: &Path,
    headless: &Path,
    repositories: &[Repository],
    setup: &GitSetup<'_>,
) -> Result<Vec<PathBuf>, CheckoutError> {
    prepare_each(state_dir, headless, repositories, setup, true).await
}

async fn prepare_each(
    state_dir: &Path,
    headless: &Path,
    repositories: &[Repository],
    setup: &GitSetup<'_>,
    at_tip: bool,
) -> Result<Vec<PathBuf>, CheckoutError> {
    let mut clones = Vec::with_capacity(repositories.len());
    for repository in repositories {
        clones.push(prepare_one(state_dir, headless, repository, setup, at_tip).await?);
    }
    Ok(clones)
}

async fn prepare_one(
    state_dir: &Path,
    headless: &Path,
    repository: &Repository,
    setup: &GitSetup<'_>,
    at_tip: bool,
) -> Result<PathBuf, CheckoutError> {
    let unavailable = |detail: String| {
        CheckoutError::new(repository, FailureReason::RepositoryUnavailable, detail)
    };
    check_name(&repository.name).map_err(unavailable)?;
    let helper = credential_helper(headless, &repository.token_variable)
        .map_err(|error| unavailable(error.to_string()))?;
    let token = (setup.lookup)(&repository.token_variable).filter(|token| !token.is_empty());
    let redactor = bongos_redact::Redactor::new(
        token
            .as_ref()
            .and_then(|token| token.to_str())
            .map(bongos_redact::SecretValue::new),
    )
    .with_marker("<redacted>");
    let failed = |stderr: String| {
        let stderr = redactor.redact_str(&stderr).into_owned();
        CheckoutError::new(repository, classify_git_failure(&stderr), stderr)
    };

    let repositories = state_dir.join(REPOSITORIES_DIR);
    let clone = repositories.join(&repository.name);
    let git_dir = clone.join(".git");
    // Every command resets the helpers other configuration names and asks this one only.
    let with_helper = |git: SafeGit| {
        let git = setup
            .git(git)
            .config("credential.helper", "")
            .config("credential.helper", &helper);
        match &token {
            Some(token) => git.token_variable(&repository.token_variable, token),
            None => git,
        }
    };
    let in_clone = || with_helper(SafeGit::new(&git_dir, &clone));

    let hold = state_dir.join(HOLD_DIR).join(&repository.name);
    // A hold that a failed clone or a crash left is from an earlier run; it is never restored.
    clear_hold(&hold);
    let mut held = Vec::new();
    if fs::symlink_metadata(&clone).is_ok() {
        if is_valid_clone(&clone, &in_clone()).await {
            configure(&in_clone(), repository, &helper)
                .await
                .map_err(failed)?;
            // A clone an earlier version made with a blob filter lacks blobs a private git
            // cannot fetch: drop the promisor settings and fetch everything again.
            // No match makes git exit 1, which means a full clone.
            let settings = run(
                &in_clone(),
                &[
                    "config",
                    "--get-regexp",
                    "^(remote\\.origin\\.(promisor|partialclonefilter)|extensions\\.partialclone)$",
                ],
            )
            .await
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
            .unwrap_or_default();
            let is_set = |key: &str| {
                settings
                    .lines()
                    .any(|line| line.split_whitespace().next() == Some(key))
            };
            if !settings.trim().is_empty() {
                // Only the filter goes first, so the refetch is unfiltered. The promisor
                // settings stay until it succeeds: if it fails, the next run retries it, and
                // git can still fetch the blobs it lacks.
                if is_set("remote.origin.partialclonefilter") {
                    run(
                        &in_clone(),
                        &["config", "--unset-all", "remote.origin.partialclonefilter"],
                    )
                    .await
                    .map_err(failed)?;
                }
                run(
                    &in_clone(),
                    &["fetch", "--quiet", "--refetch", "--prune", "origin"],
                )
                .await
                .map_err(failed)?;
                for key in ["remote.origin.promisor", "extensions.partialclone"] {
                    if is_set(key) {
                        run(&in_clone(), &["config", "--unset-all", key])
                            .await
                            .map_err(failed)?;
                    }
                }
            } else {
                run(&in_clone(), &["fetch", "--quiet", "--prune", "origin"])
                    .await
                    .map_err(failed)?;
            }
            if at_tip {
                run(&in_clone(), &["remote", "set-head", "origin", "--auto"])
                    .await
                    .map_err(failed)?;
                run(
                    &in_clone(),
                    &[
                        "checkout",
                        "--quiet",
                        "--detach",
                        "refs/remotes/origin/HEAD",
                    ],
                )
                .await
                .map_err(failed)?;
            }
            return Ok(clone);
        }
        held = hold_kept(&clone, &hold, &repository.keep);
        remove(&clone).map_err(|error| {
            unavailable(format!(
                "removing the unfinished clone {}: {error}",
                clone.display()
            ))
        })?;
    }

    fs::create_dir_all(&repositories)
        .map_err(|error| unavailable(format!("creating {}: {error}", repositories.display())))?;
    // No work tree yet: git creates the directory, with its git directory at `.git`.
    let cloning = with_helper(SafeGit::without_work_tree(&git_dir))
        .config("http.lowSpeedLimit", "1000")
        .config("http.lowSpeedTime", "60");
    clone_fresh(&cloning, repository, &clone, setup)
        .await
        .map_err(failed)?;
    configure(&in_clone(), repository, &helper)
        .await
        .map_err(failed)?;
    restore_held(&clone, &hold, &held);
    clear_hold(&hold);
    Ok(clone)
}

/// Clones `repository` into `clone` with `cloning`, up to `setup.clone_attempts` times. A clone
/// that fails in a transient way ([`is_transient_git_failure`]) and has attempts left is removed
/// (whatever it left), waits `clone_pause * attempt` and is tried again; any other failure, or the
/// last one, is the error (git's standard error), with no partial clone left behind. Each clone
/// is stopped when it runs longer than `setup.clone_deadline`.
async fn clone_fresh(
    cloning: &SafeGit,
    repository: &Repository,
    clone: &Path,
    setup: &GitSetup<'_>,
) -> Result<(), String> {
    let clone_arg = clone.as_os_str().to_string_lossy().into_owned();
    let mut attempt = 1;
    loop {
        let result = run_until(
            cloning,
            &[
                "clone",
                "--quiet",
                "--origin",
                "origin",
                "--",
                &repository.url,
                &clone_arg,
            ],
            setup.clone_deadline,
        )
        .await;
        let Err(stderr) = result else {
            return Ok(());
        };
        // A clone that cannot be removed would make the next attempt fail with "already exists",
        // hiding the real failure; so the removal is tried twice and the original failure wins.
        if fs::symlink_metadata(clone).is_ok() && remove(clone).is_err() && remove(clone).is_err() {
            return Err(stderr);
        }
        let retry = attempt < setup.clone_attempts
            && classify_git_failure(&stderr) != FailureReason::HostingRateLimit
            && is_transient_git_failure(&stderr);
        if !retry {
            return Err(stderr);
        }
        let pause = setup.clone_pause * attempt;
        if !pause.is_zero() {
            wait(pause).await;
        }
        attempt += 1;
    }
}

/// Whether the standard error of a failed clone says the network or the host failed for a moment
/// (so trying again can work), not that the credential or the repository is wrong: an allowlist
/// of connection, transfer and server-error words that no authentication or not-found word
/// overrules.
pub(crate) fn is_transient_git_failure(stderr: &str) -> bool {
    const TRANSIENT: &[&str] = &[
        "could not resolve host",
        "failed to connect",
        "connection timed out",
        "connection reset",
        "connection refused",
        "early eof",
        "remote end hung up",
        "rpc failed",
        "operation too slow",
        "operation timed out",
        "transfer closed",
        "unexpected disconnect",
        "ssl_read",
        "ssl_error_syscall",
        "ssl connection",
        "gnutls",
        "index-pack failed",
        "returned error: 50",
        "git clone stalled",
    ];
    const REFUSED: &[&str] = &[
        "authentication failed",
        "could not read username",
        "permission denied",
        "repository not found",
        "not found",
        "does not appear to be a git repository",
        "returned error: 401",
        "returned error: 403",
        "returned error: 404",
        "terminal prompts disabled",
    ];
    let text = stderr.to_ascii_lowercase();
    !REFUSED.iter().any(|marker| text.contains(marker))
        && TRANSIENT.iter().any(|marker| text.contains(marker))
}

/// A line on standard error about a kept path; never a failure.
fn note(text: &str) {
    use std::io::Write as _;
    let _ = writeln!(io::stderr(), "github: {text}");
}

/// `relative` as a path that stays under its base: plain components only, at least one.
fn plain_relative(relative: &str) -> Option<PathBuf> {
    let path = Path::new(relative);
    let mut count = 0;
    for component in path.components() {
        match component {
            Component::Normal(_) => count += 1,
            Component::CurDir => {}
            _ => return None,
        }
    }
    (count > 0).then(|| path.components().collect())
}

/// Whether every folder from `base` down to the parent of `relative` is a real directory, or is
/// not there yet (the rest of the way is then made); a symlink or a file on the way is not.
fn parents_are_real(base: &Path, relative: &Path) -> bool {
    let mut at = base.to_path_buf();
    let Some(parent) = relative.parent() else {
        return true;
    };
    for component in parent.components() {
        at.push(component);
        match fs::symlink_metadata(&at) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return false,
            Err(_) => return true,
        }
    }
    true
}

/// Removes the hold folder `hold` (a leftover or a spent one); never follows a symlink.
fn clear_hold(hold: &Path) {
    if fs::symlink_metadata(hold).is_ok()
        && let Err(error) = remove(hold)
    {
        note(&format!(
            "cannot remove the cache hold {}: {error}",
            hold.display()
        ));
    }
}

/// Renames each kept path of `clone` that is a real directory (with no symlink above it) into
/// `hold/<i>`, `i` its place in `keep`; the paths held, as `(i, relative)`. The clone is a real
/// directory or nothing: a symlink at the clone path holds nothing.
fn hold_kept(clone: &Path, hold: &Path, keep: &[String]) -> Vec<(usize, PathBuf)> {
    let mut held = Vec::new();
    if keep.is_empty() || !fs::symlink_metadata(clone).is_ok_and(|metadata| metadata.is_dir()) {
        return held;
    }
    if let Err(error) = fs::create_dir_all(hold) {
        note(&format!(
            "cannot make the cache hold {}: {error}",
            hold.display()
        ));
        return held;
    }
    let plain: Vec<Option<PathBuf>> = keep.iter().map(|path| plain_relative(path)).collect();
    for (index, relative) in keep.iter().enumerate() {
        let Some(relative) = plain[index].clone() else {
            note(&format!(
                "kept path {relative:?} does not stay inside the clone; not kept"
            ));
            continue;
        };
        // A path under another kept path (or equal to an earlier one) goes with the outer one.
        let covered = plain.iter().enumerate().any(|(other, outer)| {
            outer.as_ref().is_some_and(|outer| {
                relative.starts_with(outer) && (*outer != relative || other < index)
            })
        });
        if covered {
            continue;
        }
        let from = clone.join(&relative);
        let real = fs::symlink_metadata(&from).is_ok_and(|metadata| metadata.is_dir());
        if !real || !parents_are_real(clone, &relative) {
            continue;
        }
        match fs::rename(&from, hold.join(index.to_string())) {
            Ok(()) => held.push((index, relative)),
            Err(error) => note(&format!("cannot hold {}: {error}", from.display())),
        }
    }
    held
}

/// Renames each held path back into the new `clone` where it has nothing; a path the clone has
/// (tracked, or a symlink or file) wins and the held copy is removed. The rest of `hold` is left
/// to the caller.
fn restore_held(clone: &Path, hold: &Path, held: &[(usize, PathBuf)]) {
    for (index, relative) in held {
        let from = hold.join(index.to_string());
        let to = clone.join(relative);
        let empty = fs::symlink_metadata(&to).is_err();
        if !empty || !parents_are_real(clone, relative) {
            note(&format!(
                "the clone has {} already; the held copy is removed",
                to.display()
            ));
        } else if let Some(parent) = to.parent()
            && let Err(error) = fs::create_dir_all(parent)
        {
            note(&format!("cannot make {}: {error}", parent.display()));
        } else if let Err(error) = fs::rename(&from, &to) {
            note(&format!("cannot restore {}: {error}", to.display()));
        }
        if fs::symlink_metadata(&from).is_ok()
            && let Err(error) = remove(&from)
        {
            note(&format!(
                "cannot remove the held copy {}: {error}",
                from.display()
            ));
        }
    }
}

/// Writes the clone's own `origin` URL and credential helper.
async fn configure(git: &SafeGit, repository: &Repository, helper: &str) -> Result<(), String> {
    run(git, &["config", "remote.origin.url", &repository.url]).await?;
    write_helper(git, helper).await
}

/// Makes `helper` the repository's only credential helper: an empty value first resets the
/// helpers the user's and system's configuration name, so git asks this one alone.
async fn write_helper(git: &SafeGit, helper: &str) -> Result<(), String> {
    run(git, &["config", "--replace-all", "credential.helper", ""]).await?;
    run(git, &["config", "--add", "credential.helper", helper]).await?;
    Ok(())
}

/// Whether `clone` holds a finished clone: a real directory whose `.git` is a directory and
/// whose `HEAD` resolves to a commit. A clone a killed git left behind fails the last check.
async fn is_valid_clone(clone: &Path, git: &SafeGit) -> bool {
    let is_dir = |path: &Path| fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir());
    if !is_dir(clone) || !is_dir(&clone.join(".git")) {
        return false;
    }
    run(git, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
        .await
        .is_ok()
}

/// Removes what is at `path`: a directory with its contents, or a file or symlink itself.
fn remove(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

/// Runs `args` through `git` with no standard input; the error is git's standard error (or why
/// git did not start).
async fn run(git: &SafeGit, args: &[&str]) -> Result<Output, String> {
    run_until(git, args, None).await
}

/// Waits `duration` on the real clock: a clone pause and deadline are about real network time, not
/// something a test scheduler advances.
#[allow(clippy::disallowed_methods)]
async fn wait(duration: Duration) {
    smol::Timer::after(duration).await;
}

/// [`run`], and git is killed when it has not ended within `deadline` (`None`: no limit); the error
/// then says it stalled.
async fn run_until(
    git: &SafeGit,
    args: &[&str],
    deadline: Option<Duration>,
) -> Result<Output, String> {
    let subcommand = args.first().copied().unwrap_or_default();
    let mut command = git.command(args).await.map_err(|error| error.to_string())?;
    command
        .stdin(util::command::Stdio::null())
        .stdout(util::command::Stdio::piped())
        .stderr(util::command::Stdio::piped());
    if deadline.is_some() {
        // Only a command with a deadline is dropped while it runs; stop git then.
        command.kill_on_drop(true);
    }
    let output = match deadline {
        None => command.output().await,
        Some(limit) => {
            let ran = async { Some(command.output().await) };
            let timer = async {
                wait(limit).await;
                None
            };
            match smol::future::or(ran, timer).await {
                Some(output) => output,
                None => {
                    return Err(format!(
                        "git {subcommand} stalled: no end within {limit:?}; stopped"
                    ));
                }
            }
        }
    }
    .map_err(|error| format!("cannot run git: {error}"))?;
    if output.status.success() {
        Ok(output)
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(if stderr.is_empty() {
            format!("git {subcommand} failed with {}", output.status)
        } else {
            format!("git {subcommand} failed: {stderr}")
        })
    }
}

/// The clone of `repository` that [`prepare`] makes under `state_dir`.
pub fn clone_path(state_dir: &Path, repository: &Repository) -> PathBuf {
    state_dir.join(REPOSITORIES_DIR).join(&repository.name)
}

/// What a create-only push of a ref found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefPushed {
    /// The remote ref is at the commit: it was created, or was there at that commit already.
    At,
    /// The remote ref is at another commit; nothing was changed.
    Taken,
}

/// Fetches the remote ref `ref_name` of `repository` into the ref of the same name in its clone
/// (made by [`prepare`]), with its token from this process's environment. The commit it is at,
/// or `None` when the remote has no such ref.
pub async fn fetch_ref(
    state_dir: &Path,
    repository: &Repository,
    ref_name: &str,
) -> Result<Option<String>, CheckoutError> {
    let lookup = |name: &str| std::env::var_os(name);
    fetch_ref_with(state_dir, repository, ref_name, &GitSetup::new(&lookup)).await
}

/// Creates the remote ref `ref_name` of `repository` at `commit` (which its clone holds),
/// create-only (`--force-with-lease=<ref>:`): a ref already at `commit` is [`RefPushed::At`], one
/// at another commit [`RefPushed::Taken`].
pub async fn push_ref_create(
    state_dir: &Path,
    repository: &Repository,
    ref_name: &str,
    commit: &str,
) -> Result<RefPushed, CheckoutError> {
    let lookup = |name: &str| std::env::var_os(name);
    push_ref_create_with(
        state_dir,
        repository,
        ref_name,
        commit,
        &GitSetup::new(&lookup),
    )
    .await
}

/// The git of the clone of `repository`, with its token set for this command alone.
fn clone_git(state_dir: &Path, repository: &Repository, setup: &GitSetup<'_>) -> SafeGit {
    let clone = clone_path(state_dir, repository);
    let git = setup.git(SafeGit::new(clone.join(".git"), &clone));
    match (setup.lookup)(&repository.token_variable).filter(|token| !token.is_empty()) {
        Some(token) => git.token_variable(&repository.token_variable, token),
        None => git,
    }
}

/// The commit the remote ref `ref_name` is at, `None` when there is none.
async fn remote_ref(git: &SafeGit, ref_name: &str) -> Result<Option<String>, String> {
    let output = run(git, &["ls-remote", "--refs", "origin", ref_name]).await?;
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(text.lines().find_map(|line| {
        let (commit, name) = line.split_once('\t')?;
        (name.trim() == ref_name).then(|| commit.trim().to_string())
    }))
}

pub(crate) async fn fetch_ref_with(
    state_dir: &Path,
    repository: &Repository,
    ref_name: &str,
    setup: &GitSetup<'_>,
) -> Result<Option<String>, CheckoutError> {
    let failed =
        |stderr: String| CheckoutError::new(repository, classify_git_failure(&stderr), stderr);
    let git = clone_git(state_dir, repository, setup);
    if remote_ref(&git, ref_name).await.map_err(failed)?.is_none() {
        return Ok(None);
    }
    let refspec = format!("+{ref_name}:{ref_name}");
    run(&git, &["fetch", "--quiet", "--no-tags", "origin", &refspec])
        .await
        .map_err(failed)?;
    let output = run(
        &git,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{ref_name}^{{commit}}"),
        ],
    )
    .await
    .map_err(failed)?;
    Ok(Some(
        String::from_utf8_lossy(&output.stdout).trim().to_string(),
    ))
}

pub(crate) async fn push_ref_create_with(
    state_dir: &Path,
    repository: &Repository,
    ref_name: &str,
    commit: &str,
    setup: &GitSetup<'_>,
) -> Result<RefPushed, CheckoutError> {
    let failed =
        |stderr: String| CheckoutError::new(repository, classify_git_failure(&stderr), stderr);
    let git = clone_git(state_dir, repository, setup);
    let lease = format!("--force-with-lease={ref_name}:");
    let refspec = format!("{commit}:{ref_name}");
    let pushed = run(&git, &["push", "--quiet", &lease, "origin", &refspec]).await;
    // A refused push is read back: the ref may be there already, at this commit or another.
    match remote_ref(&git, ref_name).await {
        Ok(Some(at)) if at == commit => Ok(RefPushed::At),
        Ok(Some(_)) => Ok(RefPushed::Taken),
        Ok(None) => Err(failed(pushed.err().unwrap_or_else(|| {
            format!("{ref_name} is not on the remote after the push")
        }))),
        Err(error) => match pushed {
            Ok(_) => Ok(RefPushed::At),
            Err(push_error) => Err(failed(format!("{push_error}; {error}"))),
        },
    }
}

/// The folder of the state directory that holds the empty git directories the remote-only ref
/// calls run in, one per repository.
pub const REMOTE_REFS_DIR: &str = "remote-refs";

/// An empty bare git directory for `repository` under `<state_dir>/remote-refs`, made when it is
/// not there, and the git that runs in it against the repository's URL, asking only the
/// credential helper `headless --git-credential <token_variable>`, with the token set for each
/// command alone. A job that holds no clone (the dispatcher) reads and deletes remote refs here.
async fn remote_only_git(
    state_dir: &Path,
    headless: &Path,
    repository: &Repository,
    setup: &GitSetup<'_>,
) -> Result<SafeGit, CheckoutError> {
    let unavailable = |detail: String| {
        CheckoutError::new(repository, FailureReason::RepositoryUnavailable, detail)
    };
    check_name(&repository.name).map_err(unavailable)?;
    let helper = credential_helper(headless, &repository.token_variable)
        .map_err(|error| unavailable(error.to_string()))?;
    let dir = state_dir
        .join(REMOTE_REFS_DIR)
        .join(format!("{}.git", repository.name));
    let mut git = setup
        .git(SafeGit::without_work_tree(&dir))
        .config("credential.helper", "")
        .config("credential.helper", &helper);
    if let Some(token) =
        (setup.lookup)(&repository.token_variable).filter(|token| !token.is_empty())
    {
        git = git.token_variable(&repository.token_variable, token);
    }
    if fs::symlink_metadata(dir.join("HEAD")).is_err() {
        let parent = state_dir.join(REMOTE_REFS_DIR);
        fs::create_dir_all(&parent)
            .map_err(|error| unavailable(format!("creating {}: {error}", parent.display())))?;
        run(&git, &["init", "--bare", "--quiet"])
            .await
            .map_err(unavailable)?;
    }
    Ok(git)
}

/// The refs of `repository`'s remote whose names start with `prefix`, read with `git ls-remote`
/// and the repository's token from this process's environment; no clone is needed.
pub async fn list_remote_refs(
    state_dir: &Path,
    headless: &Path,
    repository: &Repository,
    prefix: &str,
) -> Result<Vec<String>, CheckoutError> {
    let lookup = |name: &str| std::env::var_os(name);
    let setup = GitSetup::new(&lookup);
    let git = remote_only_git(state_dir, headless, repository, &setup).await?;
    let failed =
        |stderr: String| CheckoutError::new(repository, classify_git_failure(&stderr), stderr);
    let pattern = format!("{prefix}*");
    let output = run(
        &git,
        &["ls-remote", "--refs", "--", &repository.url, &pattern],
    )
    .await
    .map_err(failed)?;
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(text
        .lines()
        .filter_map(|line| {
            let (_, name) = line.split_once('\t')?;
            let name = name.trim();
            name.starts_with(prefix).then(|| name.to_string())
        })
        .collect())
}

/// The default branch of `repository`'s remote and the commit it is at, read with
/// `git ls-remote --symref -- <url> HEAD` and the repository's token from this process's
/// environment; no clone is needed. A remote whose `HEAD` names no branch is an error.
pub async fn remote_head(
    state_dir: &Path,
    headless: &Path,
    repository: &Repository,
) -> Result<(String, String), CheckoutError> {
    let lookup = |name: &str| std::env::var_os(name);
    remote_head_with(state_dir, headless, repository, &GitSetup::new(&lookup)).await
}

/// [`remote_head`] with `setup` running git.
pub(crate) async fn remote_head_with(
    state_dir: &Path,
    headless: &Path,
    repository: &Repository,
    setup: &GitSetup<'_>,
) -> Result<(String, String), CheckoutError> {
    let git = remote_only_git(state_dir, headless, repository, setup).await?;
    let failed =
        |stderr: String| CheckoutError::new(repository, classify_git_failure(&stderr), stderr);
    let output = run(
        &git,
        &["ls-remote", "--symref", "--", &repository.url, "HEAD"],
    )
    .await
    .map_err(failed)?;
    let text = String::from_utf8_lossy(&output.stdout);
    let mut branch = None;
    let mut commit = None;
    for line in text.lines() {
        let Some((value, name)) = line.split_once('\t') else {
            continue;
        };
        if name.trim() != "HEAD" {
            continue;
        }
        match value.strip_prefix("ref:") {
            Some(target) => {
                branch = target
                    .trim()
                    .strip_prefix("refs/heads/")
                    .map(str::to_string);
            }
            None => commit = Some(value.trim().to_string()),
        }
    }
    match (branch, commit) {
        (Some(branch), Some(commit)) if !branch.is_empty() && !commit.is_empty() => {
            Ok((branch, commit))
        }
        _ => Err(CheckoutError::new(
            repository,
            FailureReason::RepositoryUnavailable,
            "the remote's HEAD names no default branch",
        )),
    }
}

/// Deletes the ref `ref_name` of `repository`'s remote (`git push <url> :<ref>`), with the
/// repository's token from this process's environment; no clone is needed.
pub async fn delete_remote_ref(
    state_dir: &Path,
    headless: &Path,
    repository: &Repository,
    ref_name: &str,
) -> Result<(), CheckoutError> {
    let lookup = |name: &str| std::env::var_os(name);
    let setup = GitSetup::new(&lookup);
    let git = remote_only_git(state_dir, headless, repository, &setup).await?;
    let failed =
        |stderr: String| CheckoutError::new(repository, classify_git_failure(&stderr), stderr);
    let refspec = format!(":{ref_name}");
    run(&git, &["push", "--quiet", "--", &repository.url, &refspec])
        .await
        .map_err(failed)?;
    Ok(())
}

/// Refuses a repository name that is not one plain folder name.
pub(crate) fn check_name(name: &str) -> Result<(), String> {
    let mut components = Path::new(name).components();
    let plain = matches!(components.next(), Some(Component::Normal(_)))
        && components.next().is_none()
        && !name.contains(['/', '\\'])
        && !name.starts_with('.');
    if plain {
        Ok(())
    } else {
        Err(format!("{name:?} is not a plain folder name"))
    }
}

/// The `credential.helper` value that runs `headless --git-credential <token_variable>`, each
/// part quoted for the shell git runs it with. The variable must be a plain variable name.
pub fn credential_helper(headless: &Path, token_variable: &str) -> anyhow::Result<String> {
    let plain = token_variable
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && token_variable
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_');
    if !plain {
        anyhow::bail!("the token secret name {token_variable:?} is not a plain variable name");
    }
    let Some(headless) = headless.to_str() else {
        anyhow::bail!(
            "the headless binary's path is not UTF-8: {}",
            headless.display()
        );
    };
    Ok(format!(
        "!{} {CREDENTIAL_FLAG} {}",
        shell_quote(headless),
        shell_quote(token_variable)
    ))
}

/// `text` in single quotes for a POSIX shell.
fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

#[cfg(test)]
mod remote_head_tests {
    use std::ffi::OsString;
    use std::path::Path;

    use super::{GitSetup, Repository, remote_head_with};

    /// Git isolated from the user's and the system's configuration.
    fn isolated(home: &Path) -> Vec<(OsString, OsString)> {
        vec![
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
            ("HOME".into(), home.into()),
        ]
    }

    fn git(dir: &Path, home: &Path, args: &[&str]) -> String {
        let mut command = util::command::new_command("git");
        for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
            command.env_remove(name);
        }
        command
            .current_dir(dir)
            .envs(isolated(home))
            .args(["-c", "user.name=test", "-c", "user.email=test@localhost"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args);
        let output = smol::block_on(command.output()).unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    #[test]
    fn remote_head_names_the_default_branch_and_its_tip() {
        let temp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(temp.path()).unwrap();
        let home = base.join("home");
        let source = base.join("source");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&source).unwrap();
        git(
            &base,
            &home,
            &["init", "-q", "--bare", "-b", "trunk", "app.git"],
        );
        git(&source, &home, &["init", "-q", "-b", "trunk"]);
        std::fs::write(source.join("README"), "one\n").unwrap();
        git(&source, &home, &["add", "README"]);
        git(&source, &home, &["commit", "-q", "-m", "one"]);
        let bare = base.join("app.git");
        git(
            &source,
            &home,
            &["push", "-q", bare.to_str().unwrap(), "trunk"],
        );
        let tip = git(&source, &home, &["rev-parse", "HEAD"]);
        let repository = Repository {
            name: "app".into(),
            url: format!("file://{}", bare.display()),
            token_variable: "APP_TOKEN".into(),
            keep: Vec::new(),
        };
        let lookup = |_: &str| None;
        let mut setup = GitSetup::new(&lookup);
        setup.envs = isolated(&home);
        let head = smol::block_on(remote_head_with(
            &base.join("state"),
            &base.join("bongos-headless"),
            &repository,
            &setup,
        ))
        .unwrap();
        assert_eq!(head, ("trunk".to_string(), tip));
    }
}
