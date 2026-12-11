//! The contract between review mode and GitHub, and the `gh` command lines that carry it out.
//!
//! [`GitHub`] is the set of reads and writes review mode makes. The real implementation runs the
//! GitHub CLI with the [`GhRequest`]s the builders here produce; tests use a fake. The builders
//! are pure and keep three rules, so no text read from GitHub or typed by the user can become a
//! `gh` option or make `gh` read a local file:
//!
//! - A comment body goes only to standard input, read by `-F body=@-`; it never appears in the
//!   arguments, so a body starting with `--` or `@` reaches GitHub unchanged.
//! - `-F` (which reads `@file` values and converts numbers) carries only `body=@-` and integers
//!   formatted here. Every other value, such as a ref, a path, a commit, a thread id or a GraphQL
//!   query, goes by `-f key=value`, which `gh` sends as raw text.
//! - REST query values are percent-encoded into the endpoint, and an endpoint holds only the
//!   [`PrKey`]'s checked fields, fixed text and those encoded values.
//!
//! [`classify`] turns a failed `gh` run into a [`GhError`].

use futures::future::BoxFuture;

use crate::key::{PrKey, RefName};
use crate::types::{Comment, PullRequest, Side, StackEntry, Thread, Verdict};

/// The only host review mode talks to.
pub const GH_HOST: &str = "github.com";

/// What to do when the GitHub CLI is not installed.
pub const FIX_MISSING: &str = "Install the GitHub CLI, then run `gh auth login`";
/// What to do when the GitHub CLI is not logged in.
pub const FIX_LOGGED_OUT: &str = "Run `gh auth login`";
/// What review mode does while GitHub cannot be reached.
pub const FIX_OFFLINE: &str = "GitHub is unreachable; showing the cached copy";

/// The longest `gh` error text kept in [`GhError::Other`], in bytes.
pub const ERROR_TEXT_MAX: usize = 500;

/// One run of the GitHub CLI: the arguments after the program name, and the text to write to
/// its standard input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GhRequest {
    pub args: Vec<String>,
    pub stdin: Option<String>,
}

/// A new review thread on a line, or on a range of lines ending at `line`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewThread {
    /// The commit the line belongs to.
    pub commit: String,
    pub path: String,
    pub line: u32,
    pub side: Side,
    /// The first line of a multi-line thread, on the same side.
    pub start_line: Option<u32>,
    pub body: String,
}

/// Whether the GitHub CLI can be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GhStatus {
    Ready,
    /// Not installed.
    Missing,
    /// Installed but not logged in.
    LoggedOut,
    /// GitHub cannot be reached.
    Offline,
}

impl GhStatus {
    /// What the user can do about the status; `None` when the CLI is ready.
    pub fn fix_text(&self) -> Option<&'static str> {
        match self {
            GhStatus::Ready => None,
            GhStatus::Missing => Some(FIX_MISSING),
            GhStatus::LoggedOut => Some(FIX_LOGGED_OUT),
            GhStatus::Offline => Some(FIX_OFFLINE),
        }
    }
}

/// Why a GitHub request failed. The text of [`GhError::Other`] is the CLI's trimmed, shortened
/// error output; it never holds a comment body.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GhError {
    #[error("The GitHub CLI is not installed. {FIX_MISSING}")]
    Missing,
    #[error("The GitHub CLI is not logged in. {FIX_LOGGED_OUT}")]
    LoggedOut,
    #[error("GitHub is unreachable")]
    Offline,
    #[error("Not found on GitHub, or no access to it")]
    NotFound,
    #[error("The GitHub CLI failed: {0}")]
    Other(String),
}

impl GhError {
    /// The CLI status the error shows, for the errors that are about the CLI rather than the
    /// request.
    pub fn status(&self) -> Option<GhStatus> {
        match self {
            GhError::Missing => Some(GhStatus::Missing),
            GhError::LoggedOut => Some(GhStatus::LoggedOut),
            GhError::Offline => Some(GhStatus::Offline),
            GhError::NotFound | GhError::Other(_) => None,
        }
    }
}

/// The reads and writes review mode makes on GitHub. Every method takes owned arguments and
/// returns a future that owns them, so a caller can hand it to an executor.
pub trait GitHub: Send + Sync {
    /// Succeeds when the CLI is installed, logged in and GitHub answers.
    fn auth_status(&self) -> BoxFuture<'static, Result<(), GhError>>;
    fn fetch_pr(&self, key: PrKey) -> BoxFuture<'static, Result<PullRequest, GhError>>;
    fn fetch_threads(&self, key: PrKey) -> BoxFuture<'static, Result<Vec<Thread>, GhError>>;
    /// The pull requests whose head is `base_ref` and those whose base is `head_ref`.
    fn fetch_stack(
        &self,
        key: PrKey,
        base_ref: RefName,
        head_ref: RefName,
    ) -> BoxFuture<'static, Result<Vec<StackEntry>, GhError>>;
    /// Adds a reply to the thread `thread_id` and returns the new comment.
    fn reply(
        &self,
        thread_id: String,
        body: String,
    ) -> BoxFuture<'static, Result<Comment, GhError>>;
    fn set_resolved(
        &self,
        thread_id: String,
        resolved: bool,
    ) -> BoxFuture<'static, Result<(), GhError>>;
    /// Starts a review thread and returns the address of its first comment.
    fn new_thread(
        &self,
        key: PrKey,
        thread: NewThread,
    ) -> BoxFuture<'static, Result<String, GhError>>;
    /// Comments on the pull request's conversation and returns the comment's address.
    fn pr_comment(&self, key: PrKey, body: String) -> BoxFuture<'static, Result<String, GhError>>;
    /// Submits a review of the pull request on `commit` and returns the review's address.
    fn submit_review(
        &self,
        key: PrKey,
        commit: String,
        verdict: Verdict,
        body: String,
    ) -> BoxFuture<'static, Result<String, GhError>>;
}

/// Turns a failed `gh` run into an error, from its exit code (`None` when a signal stopped it)
/// and its error output. Never panics.
pub fn classify(exit: Option<i32>, stderr: &str) -> GhError {
    let text = stderr.trim();
    let lower = text.to_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|needle| lower.contains(needle));

    if exit == Some(127)
        && (text.is_empty()
            || has(&[
                "executable file not found",
                "command not found",
                "no such file or directory",
            ]))
    {
        return GhError::Missing;
    }
    if has(&[
        "gh auth login",
        "not logged in",
        "authentication required",
        "bad credentials",
        "http 401",
    ]) {
        return GhError::LoggedOut;
    }
    if has(&[
        "could not resolve host",
        "dial tcp",
        "timeout",
        "timed out",
        "connection refused",
        "network is unreachable",
        "no route to host",
        "tls handshake",
        "connection reset",
        "temporary failure in name resolution",
        "error connecting to",
    ]) {
        return GhError::Offline;
    }
    if has(&["http 404", "not found", "could not resolve to a"]) {
        return GhError::NotFound;
    }
    if text.is_empty() {
        return GhError::Other(match exit {
            Some(code) => format!("exited with status {code}"),
            None => "stopped by a signal".to_string(),
        });
    }
    GhError::Other(truncate(text, ERROR_TEXT_MAX))
}

/// Turns a failure to start `gh` into an error.
pub fn classify_spawn_error(kind: std::io::ErrorKind) -> GhError {
    match kind {
        std::io::ErrorKind::NotFound => GhError::Missing,
        other => GhError::Other(format!("could not start: {other}")),
    }
}

/// The first `max` bytes of `text`, cut at a character boundary, with `…` when cut.
fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// Percent-encodes every byte except the unreserved `A-Za-z0-9-._~`, for a REST query value.
pub fn percent_encode_query_value(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// Reads a pull request's metadata.
pub const PR_QUERY: &str = "query($owner: String!, $name: String!, $number: Int!) { \
repository(owner: $owner, name: $name) { pullRequest(number: $number) { \
title state isDraft author { login } body baseRefName headRefName headRefOid isCrossRepository \
labels(first: 100) { nodes { name } } \
reviewRequests(first: 100) { nodes { requestedReviewer { ... on User { login } ... on Team { name } } } } \
closingIssuesReferences(first: 50) { nodes { number } } \
commits(last: 1) { nodes { commit { statusCheckRollup { contexts(first: 100) { nodes { \
__typename ... on CheckRun { status conclusion } ... on StatusContext { state } } } } } } } \
} } }";

/// Reads a pull request's review threads, a page at a time (`gh api --paginate` fills
/// `$endCursor` from `pageInfo`).
pub const THREADS_QUERY: &str = "query($owner: String!, $name: String!, $number: Int!, $endCursor: String) { \
repository(owner: $owner, name: $name) { pullRequest(number: $number) { \
reviewThreads(first: 100, after: $endCursor) { pageInfo { hasNextPage endCursor } nodes { \
id isResolved isOutdated path line startLine originalLine diffSide \
comments(first: 100) { nodes { id author { login } body createdAt url viewerDidAuthor diffHunk } } \
} } } } }";

/// Replies to a review thread.
pub const REPLY_MUTATION: &str = "mutation($threadId: ID!, $body: String!) { \
addPullRequestReviewThreadReply(input: { pullRequestReviewThreadId: $threadId, body: $body }) { \
comment { id author { login } body createdAt url viewerDidAuthor } } }";

/// Resolves a review thread.
pub const RESOLVE_MUTATION: &str = "mutation($threadId: ID!) { \
resolveReviewThread(input: { threadId: $threadId }) { thread { id isResolved } } }";

/// Reopens a resolved review thread.
pub const UNRESOLVE_MUTATION: &str = "mutation($threadId: ID!) { \
unresolveReviewThread(input: { threadId: $threadId }) { thread { id isResolved } } }";

/// Collects arguments in the only forms the builders use.
struct Args(Vec<String>);

impl Args {
    fn new(first: &[&str]) -> Self {
        Self(first.iter().map(|arg| arg.to_string()).collect())
    }

    fn flag(mut self, flag: &str) -> Self {
        self.0.push(flag.to_string());
        self
    }

    fn endpoint(mut self, endpoint: String) -> Self {
        self.0.push(endpoint);
        self
    }

    fn post(self) -> Self {
        self.flag("-X").flag("POST")
    }

    /// A raw text field: `gh` sends the value as it is and never reads a file for it.
    fn raw(mut self, key: &str, value: &str) -> Self {
        self.0.push("-f".to_string());
        self.0.push(format!("{key}={value}"));
        self
    }

    /// An integer field.
    fn int(mut self, key: &str, value: u64) -> Self {
        self.0.push("-F".to_string());
        self.0.push(format!("{key}={value}"));
        self
    }

    /// The `body` field, read from standard input.
    fn body_from_stdin(mut self) -> Self {
        self.0.push("-F".to_string());
        self.0.push("body=@-".to_string());
        self
    }

    fn request(self, stdin: Option<String>) -> GhRequest {
        GhRequest {
            args: self.0,
            stdin,
        }
    }
}

fn graphql(query: &str) -> Args {
    Args::new(&["api", "graphql"]).raw("query", query)
}

fn pull_variables(args: Args, key: &PrKey) -> Args {
    args.raw("owner", key.owner())
        .raw("name", key.repo())
        .int("number", key.number())
}

fn repo_path(key: &PrKey) -> String {
    format!("repos/{}/{}", key.owner(), key.repo())
}

/// `gh auth status` for github.com.
pub fn auth_status_request() -> GhRequest {
    Args::new(&["auth", "status", "--hostname", GH_HOST]).request(None)
}

/// Reads a pull request's metadata ([`PR_QUERY`]).
pub fn fetch_pr_request(key: &PrKey) -> GhRequest {
    pull_variables(graphql(PR_QUERY), key).request(None)
}

/// Reads every review thread of a pull request ([`THREADS_QUERY`]), following pages.
pub fn fetch_threads_request(key: &PrKey) -> GhRequest {
    pull_variables(graphql(THREADS_QUERY).flag("--paginate"), key).request(None)
}

/// Two REST reads: the pull requests whose head is `base` (in the same repository), then those
/// whose base is `head`.
pub fn fetch_stack_requests(key: &PrKey, base: &RefName, head: &RefName) -> [GhRequest; 2] {
    let pulls = format!("{}/pulls", repo_path(key));
    let below = percent_encode_query_value(&format!("{}:{}", key.owner(), base.as_str()));
    let above = percent_encode_query_value(head.as_str());
    [
        Args::new(&["api"])
            .endpoint(format!("{pulls}?head={below}&state=all&per_page=100"))
            .request(None),
        Args::new(&["api"])
            .endpoint(format!("{pulls}?base={above}&state=all&per_page=100"))
            .request(None),
    ]
}

/// Replies to a review thread ([`REPLY_MUTATION`]).
pub fn reply_request(thread_id: &str, body: &str) -> GhRequest {
    graphql(REPLY_MUTATION)
        .raw("threadId", thread_id)
        .body_from_stdin()
        .request(Some(body.to_string()))
}

/// Resolves or reopens a review thread.
pub fn set_resolved_request(thread_id: &str, resolved: bool) -> GhRequest {
    let mutation = if resolved {
        RESOLVE_MUTATION
    } else {
        UNRESOLVE_MUTATION
    };
    graphql(mutation).raw("threadId", thread_id).request(None)
}

/// Starts a review thread on a line or a range of lines.
pub fn new_thread_request(key: &PrKey, thread: &NewThread) -> GhRequest {
    let mut args = Args::new(&["api"])
        .post()
        .endpoint(format!(
            "{}/pulls/{}/comments",
            repo_path(key),
            key.number()
        ))
        .raw("commit_id", &thread.commit)
        .raw("path", &thread.path)
        .int("line", u64::from(thread.line))
        .raw("side", thread.side.as_github());
    if let Some(start_line) = thread.start_line {
        args = args
            .int("start_line", u64::from(start_line))
            .raw("start_side", thread.side.as_github());
    }
    args.body_from_stdin().request(Some(thread.body.clone()))
}

/// Comments on the pull request's conversation.
pub fn pr_comment_request(key: &PrKey, body: &str) -> GhRequest {
    Args::new(&["api"])
        .post()
        .endpoint(format!(
            "{}/issues/{}/comments",
            repo_path(key),
            key.number()
        ))
        .body_from_stdin()
        .request(Some(body.to_string()))
}

/// Submits a review with a verdict and a summary, on `commit`.
pub fn submit_review_request(key: &PrKey, commit: &str, verdict: Verdict, body: &str) -> GhRequest {
    Args::new(&["api"])
        .post()
        .endpoint(format!("{}/pulls/{}/reviews", repo_path(key), key.number()))
        .raw("event", verdict.as_event())
        .raw("commit_id", commit)
        .body_from_stdin()
        .request(Some(body.to_string()))
}
