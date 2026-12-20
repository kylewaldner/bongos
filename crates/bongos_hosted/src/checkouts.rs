//! The clones of a project's declared code repositories, under `<state dir>/repositories/<name>`.
//!
//! [`prepare`] clones each repository with `git clone --filter=blob:none`, or fetches it when a
//! valid clone is already there. A clone that a killed git left behind (its `HEAD` does not
//! resolve) is removed and cloned again. Each clone's own configuration names the declared URL
//! as `origin` and, as `credential.helper`, the headless binary in its `--git-credential <NAME>`
//! mode, which answers git with the value of the environment variable `NAME`. The token is set
//! in the environment of the git command alone, so it is written to no file, URL or argument.
//!
//! A clone or fetch that fails is an error naming the repository and its secret, classified as
//! [`FailureReason::RepositoryUnavailable`], or [`FailureReason::HostingRateLimit`] when git's
//! output says the host's rate limit refused it ([`classify_git_failure`]). Nothing is retried.

use std::{
    ffi::OsString,
    fmt, fs, io,
    path::{Component, Path, PathBuf},
    process::Output,
};

use bongos_confine::safe_git::SafeGit;
use bongos_workflow_model::FailureReason;

/// The folder of the state directory that holds the clones.
pub const REPOSITORIES_DIR: &str = "repositories";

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
}

impl<'a> GitSetup<'a> {
    pub(crate) fn new(lookup: &'a dyn Fn(&str) -> Option<OsString>) -> Self {
        Self {
            envs: Vec::new(),
            lookup,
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
    let mut clones = Vec::with_capacity(repositories.len());
    for repository in repositories {
        clones.push(prepare_one(state_dir, headless, repository, setup).await?);
    }
    Ok(clones)
}

async fn prepare_one(
    state_dir: &Path,
    headless: &Path,
    repository: &Repository,
    setup: &GitSetup<'_>,
) -> Result<PathBuf, CheckoutError> {
    let unavailable = |detail: String| {
        CheckoutError::new(repository, FailureReason::RepositoryUnavailable, detail)
    };
    check_name(&repository.name).map_err(unavailable)?;
    let helper = credential_helper(headless, &repository.token_variable)
        .map_err(|error| unavailable(error.to_string()))?;
    let token = (setup.lookup)(&repository.token_variable).filter(|token| !token.is_empty());
    let redact = |text: &str| match token.as_ref().and_then(|token| token.to_str()) {
        Some(token) => text.replace(token, "<redacted>"),
        None => text.to_string(),
    };
    let failed = |stderr: String| {
        let stderr = redact(&stderr);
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

    if fs::symlink_metadata(&clone).is_ok() {
        if is_valid_clone(&clone, &in_clone()).await {
            configure(&in_clone(), repository, &helper)
                .await
                .map_err(failed)?;
            run(&in_clone(), &["fetch", "--quiet", "--prune", "origin"])
                .await
                .map_err(failed)?;
            return Ok(clone);
        }
        remove(&clone).map_err(|error| {
            unavailable(format!(
                "removing the unfinished clone {}: {error}",
                clone.display()
            ))
        })?;
    }

    fs::create_dir_all(&repositories)
        .map_err(|error| unavailable(format!("creating {}: {error}", repositories.display())))?;
    let clone_arg = clone.as_os_str().to_string_lossy().into_owned();
    // No work tree yet: git creates the directory, with its git directory at `.git`.
    let cloning = with_helper(SafeGit::without_work_tree(&git_dir));
    run(
        &cloning,
        &[
            "clone",
            "--quiet",
            "--filter=blob:none",
            "--origin",
            "origin",
            "--",
            &repository.url,
            &clone_arg,
        ],
    )
    .await
    .map_err(failed)?;
    configure(&in_clone(), repository, &helper)
        .await
        .map_err(failed)?;
    Ok(clone)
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
    let mut command = git.command(args).await.map_err(|error| error.to_string())?;
    command
        .stdin(util::command::Stdio::null())
        .stdout(util::command::Stdio::piped())
        .stderr(util::command::Stdio::piped());
    let output = command
        .output()
        .await
        .map_err(|error| format!("cannot run git: {error}"))?;
    if output.status.success() {
        Ok(output)
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let subcommand = args.first().copied().unwrap_or_default();
        Err(if stderr.is_empty() {
            format!("git {subcommand} failed with {}", output.status)
        } else {
            format!("git {subcommand} failed: {stderr}")
        })
    }
}

/// Refuses a repository name that is not one plain folder name.
fn check_name(name: &str) -> Result<(), String> {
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
