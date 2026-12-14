//! The landing of a change by pull request (`landing = "pull-request"`).
//!
//! [`PullRequestLanding`] runs the same landing as [`LockLanding`] (the shared lock, the fetch of
//! the remote main, the rebase and every check), but ends by pushing the change's branch (never
//! the main) and opening a pull request for it through [`PullRequests`]. The change ends as "sent
//! as pull request #N" and stays requested. The pull request is merged by someone else, and a
//! later refresh that finds the change's commit on the remote main marks the change landed (the
//! project's `mark_requests_landed`). A merge that rewrites the commit (a squash merge on the
//! forge) does not put the sent commit on the main, so such a change is not marked landed.
//!
//! Under a hosted job, `landing = "pull-request"` needs a personal-access token or an App
//! credential: a push made with the job's `GITHUB_TOKEN` starts no workflow runs, so the checks
//! the request waits for would never run.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bongos_project_repo::{
    FetchedMain, RemoteLanding, RemoteLock, RemoteMain, RequestToSend, SentRequest, StateError,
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

    /// Whether the remote main holds `commit`.
    fn on_main(&self, commit: &str) -> BoxFuture<'static, Result<bool, StateError>>;
}

/// The pull requests of the repository in `directory`, through the `gh` command line. Every
/// command is an argument array run without a shell, and each value is joined to its flag
/// (`--title=...`), so user text is never read as a flag of its own.
pub struct GhPullRequests {
    directory: PathBuf,
}

impl GhPullRequests {
    pub fn new(directory: PathBuf) -> Self {
        GhPullRequests { directory }
    }

    fn run(&self, args: Vec<String>) -> BoxFuture<'static, Result<String, StateError>> {
        let directory = self.directory.clone();
        Box::pin(async move {
            let output = util::command::new_command("gh")
                .current_dir(directory)
                .args(args)
                .stdin(util::command::Stdio::null())
                .kill_on_drop(true)
                .output()
                .await
                .map_err(|error| StateError::RemoteUnreachable(format!("running gh: {error}")))?;
            if output.status.success() {
                Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
            } else {
                Err(StateError::Denied(
                    String::from_utf8_lossy(&output.stderr).trim().to_string(),
                ))
            }
        })
    }
}

/// The arguments of `gh pr create` for `request`.
pub fn create_arguments(request: &NewPullRequest) -> Vec<String> {
    vec![
        "pr".to_string(),
        "create".to_string(),
        format!("--base={}", request.base),
        format!("--head={}", request.head),
        format!("--title={}", request.title),
        format!("--body={}", request.body),
    ]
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
        if let Err(error) = plain(&request.head).and(plain(&request.base)) {
            return Box::pin(futures::future::ready(Err(error)));
        }
        let output = self.run(create_arguments(&request));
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
        let output = self.run(
            [
                "pr",
                "list",
                "--state=open",
                "--json=number",
                "--jq=.[0].number",
            ]
            .map(str::to_string)
            .into_iter()
            .chain([format!("--head={branch}")])
            .collect(),
        );
        Box::pin(async move { Ok(output.await?.parse().ok()) })
    }

    fn on_main(&self, commit: &str) -> BoxFuture<'static, Result<bool, StateError>> {
        if let Err(error) = plain(commit) {
            return Box::pin(futures::future::ready(Err(error)));
        }
        let output = self.run(vec![
            "api".to_string(),
            format!("repos/{{owner}}/{{repo}}/compare/{BASE_BRANCH}...{commit}"),
            "--jq=.status".to_string(),
        ]);
        Box::pin(async move { Ok(matches!(output.await?.as_str(), "behind" | "identical")) })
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

    /// Pushes the branch, then reuses the pull request open for it or opens one.
    fn send_request(
        &self,
        _main: &RemoteMain,
        request: RequestToSend,
    ) -> Task<Result<SentRequest, StateError>> {
        let lock = self.lock.clone();
        let requests = self.requests.clone();
        self.lock.executor().spawn(async move {
            lock.push_branch(&request.branch, &request.commit).await?;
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

    fn on_main(&self, _main: &RemoteMain, commit: &str) -> Task<Result<bool, StateError>> {
        let requests = self.requests.clone();
        let commit = commit.to_string();
        self.lock
            .executor()
            .spawn(async move { requests.on_main(&commit).await })
    }
}
