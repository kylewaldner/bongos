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

/// Where a secret lives.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SecretScope {
    Repository,
    Environment(String),
}
