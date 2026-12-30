//! The landing of a change by pull request (`landing = "pull-request"`).
//!
//! [`PullRequestLanding`] runs the same landing as [`LockLanding`] (the shared lock, the fetch of
//! the remote main, the rebase and every check), but ends by pushing the change's branch (never
//! the main) and opening a pull request for it through [`PullRequests`]. The change ends as "sent
//! as pull request #N" and stays requested. The pull request is merged by someone else, and a
//! later refresh that adopts a remote main holding the change's commit marks the change landed
//! (the project's `mark_requests_landed`, a local check against the adopted main). A merge that
//! rewrites the commit (a squash or rebase merge on the forge) does not put the sent commit on
//! the main; [`PullRequests::state`] reads the forge's own merged state instead, which says the
//! request merged whatever the method.
//!
//! Under a hosted job, `landing = "pull-request"` needs a personal-access token or an App
//! credential: a push made with the job's `GITHUB_TOKEN` starts no workflow runs, so the checks
//! the request waits for would never run.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bongos_git::gh::{Credentials, GhClass, GhCommand, GhFailure, GhPolicy, GhRunError};
use bongos_project_repo::{
    FetchedMain, MergedRequest, RemoteLanding, RemoteLock, RemoteMain, RequestToSend, SentRequest,
    StateError,
};
use bongos_project_repo_model::authority::RetryPolicy;
use futures::future::BoxFuture;
use gpui::Task;

use crate::landing::LockLanding;

/// The base branch of every pull request.
const BASE_BRANCH: &str = bongos_project_repo::MAIN_BRANCH;

/// A pull request to open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewPullRequest {
    pub base: String,
    pub head: String,
    pub title: String,
    pub body: String,
}

/// What the landing by pull request needs from the forge.
pub trait PullRequests: Send + Sync + 'static {
    /// Opens a pull request and answers its number.
    fn open(&self, request: NewPullRequest) -> BoxFuture<'static, Result<u64, StateError>>;

    /// The number of the open pull request whose head is `branch`.
    fn find_open(&self, branch: &str) -> BoxFuture<'static, Result<Option<u64>, StateError>>;

    /// What became of the pull request `number`: open, closed unmerged, or merged by any method
    /// (a merge commit, a squash or a rebase), read from the forge's own merged state rather
    /// than from the ancestry of the sent commit.
    fn state(&self, number: u64) -> BoxFuture<'static, Result<RequestState, StateError>>;
}

/// The state of a pull request on the forge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestState {
    Open,
    /// Closed without being merged.
    Closed,
    /// Merged; `commit` is the commit the merge put on the base branch (the merge commit, the
    /// squashed commit or the last rebased commit), when the forge names it.
    Merged {
        commit: Option<String>,
    },
}

/// The pull requests of the GitHub repository the authority's remote is, through the `gh`
/// command line. Every command names that repository (`--repo`), so the request is made where
/// the branch was pushed, whatever repository `gh` would pick in the checkout. Every command is
/// an argument array run without a shell, and each value is joined to its flag (`--title=...`),
/// so user text is never read as a flag of its own.
pub struct GhPullRequests {
    directory: PathBuf,
    /// The authority's remote: a URL, or the name of a remote of the repository at `directory`.
    remote: String,
    /// The `gh` program run: `gh` from `PATH` unless set.
    program: PathBuf,
}

impl GhPullRequests {
    pub fn new(directory: PathBuf, remote: String) -> Self {
        GhPullRequests {
            directory,
            remote,
            program: PathBuf::from("gh"),
        }
    }

    /// Runs `program` in place of `gh` from `PATH`.
    pub fn with_program(mut self, program: PathBuf) -> Self {
        self.program = program;
        self
    }

    /// The `HOST/OWNER/NAME` of the remote's repository, read from its URL.
    async fn repository(directory: PathBuf, remote: String) -> Result<String, StateError> {
        if let Some(repository) = repository_of(&remote) {
            return Ok(repository);
        }
        let url = if plain(&remote).is_ok() && !remote.contains(':') {
            let output = bongos_git::GitCommand::new("git", &bongos_git::EnvPolicy::PLAIN)
                .current_dir(&directory)
                .args(["remote", "get-url", remote.as_str()])
                .output()
                .await
                .map_err(|error| StateError::Denied(format!("running git: {error}")))?;
            output
                .status
                .success()
                .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
        } else {
            None
        };
        url.as_deref().and_then(repository_of).ok_or_else(|| {
            StateError::Denied(format!(
                "the remote `{remote}` is not a GitHub repository's address, so no pull request \
                 can be made for it; name the remote by its https or ssh URL"
            ))
        })
    }

    fn run(
        &self,
        arguments: impl FnOnce(&str) -> Vec<String> + Send + 'static,
    ) -> BoxFuture<'static, Result<String, StateError>> {
        let directory = self.directory.clone();
        let remote = self.remote.clone();
        let program = self.program.clone();
        Box::pin(async move {
            let repository = Self::repository(directory.clone(), remote).await?;
            let result = GhCommand::new(&program, &GhPolicy::PLAIN, Credentials::CliLogin)
                .current_dir(&directory)
                .args(arguments(&repository))
                .run(futures::future::pending())
                .await;
            match result {
                Ok(stdout) => Ok(stdout.trim().to_string()),
                Err(GhRunError::Failed(failure)) => Err(gh_failure(&failure)),
                Err(GhRunError::Spawn(error) | GhRunError::Read(error)) => Err(
                    StateError::RemoteUnreachable(format!("running gh: {error}")),
                ),
                Err(error @ GhRunError::TimedOut) => Err(StateError::RemoteUnreachable(format!(
                    "running gh: {error}"
                ))),
            }
        })
    }
}

/// The error of a failed `gh` command: a failure [`classify`](bongos_git::gh::classify) finds
/// offline (a network phrase, or a run stopped by a signal) is an unreachable remote, whatever
/// else its text names; anything else is a refusal. The text is the trimmed error output.
pub fn gh_failure(failure: &GhFailure) -> StateError {
    let text = failure.stderr.trim().to_string();
    if failure.exit.is_none() || failure.has(GhClass::Offline) {
        StateError::RemoteUnreachable(text)
    } else {
        StateError::Denied(text)
    }
}

/// The `HOST/OWNER/NAME` of the repository at `url` (`https://host/owner/name.git`,
/// `ssh://git@host/owner/name`, `git@host:owner/name.git`), or `None` for anything else (a
/// remote's name, a local path).
pub fn repository_of(url: &str) -> Option<String> {
    let url = url.trim();
    let (host, path) = match url.split_once("://") {
        Some((scheme, rest)) => {
            if !matches!(scheme, "https" | "http" | "ssh" | "git") {
                return None;
            }
            let (authority, path) = rest.split_once('/')?;
            let host = authority
                .rsplit_once('@')
                .map_or(authority, |(_, host)| host);
            (host.split_once(':').map_or(host, |(host, _)| host), path)
        }
        None => {
            let (authority, path) = url.split_once(':')?;
            if authority.contains('/') {
                return None;
            }
            (
                authority
                    .rsplit_once('@')
                    .map_or(authority, |(_, host)| host),
                path,
            )
        }
    };
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let mut parts = path.split('/');
    let (owner, name) = (parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    for part in [host, owner, name] {
        plain(part).ok()?;
        if part.contains(['/', ':', '@']) {
            return None;
        }
    }
    Some(format!("{host}/{owner}/{name}"))
}

/// The arguments of `gh pr create` for `request` in `repository` (`HOST/OWNER/NAME`).
pub fn create_arguments(repository: &str, request: &NewPullRequest) -> Vec<String> {
    vec![
        "pr".to_string(),
        "create".to_string(),
        format!("--repo={repository}"),
        format!("--base={}", request.base),
        format!("--head={}", request.head),
        format!("--title={}", request.title),
        format!("--body={}", request.body),
    ]
}

/// The arguments of `gh pr list` for the open request whose head is `branch` in `repository`.
pub fn list_arguments(repository: &str, branch: &str) -> Vec<String> {
    vec![
        "pr".to_string(),
        "list".to_string(),
        format!("--repo={repository}"),
        "--state=open".to_string(),
        "--json=number".to_string(),
        "--jq=.[0].number".to_string(),
        format!("--head={branch}"),
    ]
}

/// The arguments of `gh pr view` reading the state of the request `number` in `repository`.
pub fn view_arguments(repository: &str, number: u64) -> Vec<String> {
    vec![
        "pr".to_string(),
        "view".to_string(),
        number.to_string(),
        format!("--repo={repository}"),
        "--json=state,mergedAt,mergeCommit".to_string(),
    ]
}

/// The state of a request in the JSON `gh pr view --json=state,mergedAt,mergeCommit` prints. A
/// request is merged when its state is `MERGED` or it has a merge time, whichever way it was
/// merged.
pub fn parse_request_state(json: &str) -> Result<RequestState, StateError> {
    #[derive(serde::Deserialize)]
    struct MergeCommit {
        oid: Option<String>,
    }
    #[derive(serde::Deserialize)]
    struct View {
        state: Option<String>,
        #[serde(rename = "mergedAt")]
        merged_at: Option<String>,
        #[serde(rename = "mergeCommit")]
        merge_commit: Option<MergeCommit>,
    }
    let view: View = serde_json::from_str(json).map_err(|error| {
        StateError::Denied(format!("unreadable pull request state {json:?}: {error}"))
    })?;
    let state = view.state.unwrap_or_default().to_ascii_uppercase();
    let merged = state == "MERGED" || view.merged_at.is_some_and(|at| !at.trim().is_empty());
    if merged {
        let commit = view
            .merge_commit
            .and_then(|commit| commit.oid)
            .filter(|oid| !oid.trim().is_empty());
        return Ok(RequestState::Merged { commit });
    }
    match state.as_str() {
        "OPEN" => Ok(RequestState::Open),
        "CLOSED" => Ok(RequestState::Closed),
        other => Err(StateError::Denied(format!(
            "unknown pull request state {other:?}"
        ))),
    }
}

/// A branch name or object id that is safe to pass to `gh`: no leading dash, no whitespace.
fn plain(value: &str) -> Result<(), StateError> {
    if value.is_empty() || value.starts_with('-') || value.chars().any(char::is_whitespace) {
        return Err(StateError::Denied(format!("not a plain name: {value:?}")));
    }
    Ok(())
}

impl PullRequests for GhPullRequests {
    fn open(&self, request: NewPullRequest) -> BoxFuture<'static, Result<u64, StateError>> {
        if request.title.trim().is_empty() {
            return Box::pin(futures::future::ready(Err(StateError::Denied(
                "a pull request needs a subject".to_string(),
            ))));
        }
        if let Err(error) = plain(&request.head).and(plain(&request.base)) {
            return Box::pin(futures::future::ready(Err(error)));
        }
        let output = self.run(move |repository| create_arguments(repository, &request));
        Box::pin(async move {
            // `gh pr create` prints the address of the new request: `.../pull/<number>`.
            let output = output.await?;
            output
                .lines()
                .last()
                .and_then(|url| url.rsplit('/').next())
                .and_then(|number| number.parse().ok())
                .ok_or_else(|| StateError::Denied(format!("no pull request number in {output:?}")))
        })
    }

    fn find_open(&self, branch: &str) -> BoxFuture<'static, Result<Option<u64>, StateError>> {
        if let Err(error) = plain(branch) {
            return Box::pin(futures::future::ready(Err(error)));
        }
        let branch = branch.to_string();
        let output = self.run(move |repository| list_arguments(repository, &branch));
        Box::pin(async move { Ok(output.await?.parse().ok()) })
    }

    fn state(&self, number: u64) -> BoxFuture<'static, Result<RequestState, StateError>> {
        let output = self.run(move |repository| view_arguments(repository, number));
        Box::pin(async move { parse_request_state(&output.await?) })
    }
}

/// The landing of the `github` authority by pull request. Cloning shares it.
#[derive(Clone)]
pub struct PullRequestLanding {
    lock: LockLanding,
    requests: Arc<dyn PullRequests>,
}

impl PullRequestLanding {
    pub fn new(lock: LockLanding, requests: Arc<dyn PullRequests>) -> Self {
        PullRequestLanding { lock, requests }
    }

    /// What became of the pull request `number` on the forge, merged whatever the method.
    pub fn request_state(&self, number: u64) -> Task<Result<RequestState, StateError>> {
        let requests = self.requests.clone();
        self.lock
            .executor()
            .spawn(async move { requests.state(number).await })
    }
}

impl RemoteLanding for PullRequestLanding {
    fn lock(&self, main: &RemoteMain, limit: Duration) -> Task<Result<RemoteLock, StateError>> {
        self.lock.lock(main, limit)
    }

    fn fetch(&self, main: &RemoteMain) -> Task<Result<FetchedMain, StateError>> {
        self.lock.fetch(main)
    }

    /// Never called: a landing by pull request sends a request instead of pushing the main.
    fn push(
        &self,
        _main: &RemoteMain,
        _commit: &str,
        _expected: Option<&str>,
    ) -> Task<Result<(), StateError>> {
        Task::ready(Err(StateError::Denied(
            "a landing by pull request does not push the main".to_string(),
        )))
    }

    fn retry(&self) -> RetryPolicy {
        self.lock.retry()
    }

    fn pause(&self, retries: u32) -> Task<()> {
        self.lock.pause(retries)
    }

    fn sends_requests(&self) -> bool {
        true
    }

    fn request_branch_value(
        &self,
        _main: &RemoteMain,
        branch: &str,
    ) -> Task<Result<Option<String>, StateError>> {
        let lock = self.lock.clone();
        let branch = branch.to_string();
        self.lock
            .executor()
            .spawn(async move { lock.branch_value(&branch).await })
    }

    fn push_request_branch(
        &self,
        _main: &RemoteMain,
        branch: &str,
        commit: &str,
        expected: Option<&str>,
    ) -> Task<Result<(), StateError>> {
        let lock = self.lock.clone();
        let (branch, commit) = (branch.to_string(), commit.to_string());
        let expected = expected.map(str::to_string);
        self.lock.executor().spawn(async move {
            lock.push_branch(&branch, &commit, expected.as_deref())
                .await
        })
    }

    /// Reuses the pull request open for the branch, or opens one.
    fn send_request(
        &self,
        _main: &RemoteMain,
        request: RequestToSend,
    ) -> Task<Result<SentRequest, StateError>> {
        let requests = self.requests.clone();
        self.lock.executor().spawn(async move {
            let number = match requests.find_open(&request.branch).await? {
                Some(number) => number,
                None => {
                    requests
                        .open(NewPullRequest {
                            base: BASE_BRANCH.to_string(),
                            head: request.branch.clone(),
                            title: request.title,
                            body: request.body,
                        })
                        .await?
                }
            };
            Ok(SentRequest { number })
        })
    }

    /// Asks the forge ([`Self::request_state`]): merged by any method counts, with the commit the
    /// merge put on main when the forge names it.
    fn request_merged(
        &self,
        _main: &RemoteMain,
        number: u64,
    ) -> Task<Result<Option<MergedRequest>, StateError>> {
        let state = self.request_state(number);
        self.lock.executor().spawn(async move {
            Ok(match state.await? {
                RequestState::Merged { commit } => Some(MergedRequest { commit }),
                RequestState::Open | RequestState::Closed => None,
            })
        })
    }
}
