//! Plain data types shared by every [`crate::Forge`] implementation.

use std::fmt;

use serde::{Deserialize, Serialize};

/// An access token for one call. Its `Debug` output never shows the value.
#[derive(Clone, PartialEq, Eq)]
pub struct Token(String);

impl Token {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The raw value; only the code that builds a child process environment should call this.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Per-call options. The token applies to this call only.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CallOptions {
    pub token: Option<Token>,
}

impl CallOptions {
    pub fn with_token(token: Token) -> Self {
        Self { token: Some(token) }
    }
}

/// A repository slug, `owner/name`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RepoRef(String);

impl RepoRef {
    /// Accepts exactly `owner/name` with no empty part, no whitespace and no leading dash.
    pub fn parse(slug: &str) -> Option<Self> {
        let (owner, name) = slug.split_once('/')?;
        let part_ok = |part: &str| {
            !part.is_empty()
                && !part.starts_with('-')
                && !part.contains('/')
                && !part.chars().any(char::is_whitespace)
        };
        (part_ok(owner) && part_ok(name)).then(|| Self(slug.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RepoRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PrState {
    Open,
    Merged,
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrRequest {
    pub title: String,
    pub body: String,
    pub head: String,
    pub base: String,
    pub draft: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrInfo {
    pub number: u64,
    pub url: String,
    pub state: PrState,
    pub head_branch: String,
    /// The branch the pull request is into; empty when the forge did not say.
    #[serde(default)]
    pub base_branch: String,
    /// The commit a merged pull request made on its base branch; `None` until it is merged.
    #[serde(default)]
    pub merge_commit: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkflowState {
    Enabled,
    Disabled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowInfo {
    pub id: u64,
    pub path: String,
    pub state: WorkflowState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunInfo {
    pub id: u64,
    /// `queued`, `in_progress`, `completed`, ...
    pub status: String,
    /// `success`, `failure`, `cancelled`, ... once completed.
    pub conclusion: Option<String>,
    pub attempt: u32,
    /// The workflow file, such as `.github/workflows/lane.yml`.
    pub workflow: String,
    pub url: String,
    /// The provider's timestamp text, for example `2026-12-17T10:00:00Z`.
    pub created_at: String,
    /// The run's name as listed (a generated lane workflow names it `bongos <kind>-<slot>`).
    #[serde(default)]
    pub name: String,
}

/// One job of a workflow run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobInfo {
    /// The job's name as the run shows it.
    pub name: String,
    /// `queued`, `in_progress`, `completed`, ...
    pub status: String,
    /// `success`, `failure`, `cancelled`, `timed_out`, ... once completed.
    pub conclusion: Option<String>,
    pub url: String,
    /// The provider's timestamp text of the job's start; `None` before it started.
    pub started_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoInfo {
    pub default_branch: String,
    /// `public`, `private` or `internal`.
    pub visibility: String,
    pub private: bool,
    pub allow_merge_commit: bool,
    pub allow_squash_merge: bool,
    pub allow_rebase_merge: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileContent {
    pub text: String,
    pub sha: String,
}

/// One file of a repository tree: its path from the root and its git blob sha.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeBlob {
    pub path: String,
    pub sha: String,
}

/// The error of a tree the provider answered only in part: a key computed from it would miss
/// files, so it is a failure, never a shorter tree.
pub fn truncated_tree_error(repo: &RepoRef, git_ref: &str) -> crate::ForgeError {
    crate::ForgeError::Other(format!(
        "the tree of {repo} at {git_ref} is truncated: the provider listed only part of it"
    ))
}

/// Where a secret lives.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SecretScope {
    Repository,
    Environment(String),
}

/// An environment as read; `exists` is false when the provider answered 404.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvironmentInfo {
    pub exists: bool,
    /// The wait timer in minutes; `None` when the environment has no timer or does not exist.
    pub wait_timer: Option<u32>,
}

/// One rule that applies to a branch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchRule {
    /// The rule type, such as `pull_request` or `required_status_checks`.
    pub kind: String,
    /// The ruleset the rule comes from, when the provider says.
    pub ruleset_id: Option<u64>,
}

/// The repository's Actions permissions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionsPermissions {
    pub enabled: bool,
    /// `all`, `local_only` or `selected`.
    pub allowed_actions: Option<String>,
}

/// The actions a repository allows when `allowed_actions` is `selected`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectedActions {
    pub github_owned_allowed: bool,
    pub verified_allowed: bool,
    pub patterns_allowed: Vec<String>,
}

/// One GitHub Actions cache entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheEntry {
    pub id: u64,
    pub key: String,
    /// The git ref the cache was saved for, such as `refs/heads/main`.
    pub git_ref: String,
    pub size_in_bytes: u64,
    /// The provider's timestamp text, for example `2026-12-17T10:00:00Z`.
    pub created_at: String,
    /// The provider's timestamp text of the last use.
    pub last_accessed_at: String,
}

/// How much of the repository's Actions cache quota is in use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheUsage {
    pub active_caches_count: u64,
    pub active_caches_size_in_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum IssueState {
    Open,
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueInfo {
    pub number: u64,
    pub url: String,
    pub title: String,
    pub body: String,
    pub state: IssueState,
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
    /// The provider's timestamp text, for example `2026-12-17T10:00:00Z`.
    pub created_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueRequest {
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
}

/// What a write probe found: whether the call's token can write the repository's contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteAccess {
    /// The host accepted the request, or refused only its content: the token can write.
    Allowed,
    /// The host refused the token (403 or 404): it lacks the permission.
    Missing,
    /// Any other answer: nothing is known about the token.
    Unknown,
}

/// What a token can do on one repository, as a probe found it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenScope {
    /// Issues can be read and written.
    pub issues: bool,
    pub contents_write: bool,
    pub secrets_read: bool,
    pub administration: bool,
    /// The scopes a classic token lists (`repo`, `gist`, ...); empty for a fine-grained token.
    pub classic_scopes: Vec<String>,
    /// Some probe answer was not understood; the scope then counts as broader (fail closed).
    pub unknown: bool,
}

/// The classic scopes that only read who the token's user is. Every other classic scope reaches
/// repositories, gists, packages or organizations, and counts as broader.
pub const HARMLESS_CLASSIC_SCOPES: &[&str] = &["read:user", "user:email"];

impl TokenScope {
    /// The token can do more than manage issues, or the probe could not tell. A classic scope
    /// counts as broader unless it is in [`HARMLESS_CLASSIC_SCOPES`].
    pub fn broader(&self) -> bool {
        self.contents_write
            || self.secrets_read
            || self.administration
            || self.unknown
            || self
                .classic_scopes
                .iter()
                .any(|scope| !HARMLESS_CLASSIC_SCOPES.contains(&scope.as_str()))
    }

    /// Issues are readable and writable on the repository.
    pub fn usable(&self) -> bool {
        self.issues
    }
}
