//! The pull request data review mode reads from GitHub and git: the pull request itself, its
//! changed files, its review threads, its checks and its stack, and the verdict of a review.
//! These are also the shapes of the fetch cache, so each one round-trips through serde. Ref
//! names are [`RefName`]s and the pull request is a [`PrKey`], so a cached file that fails their
//! checks does not load.

use serde::{Deserialize, Serialize};

use crate::key::{PrKey, RefName};

/// Where a pull request stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrState {
    Open,
    Closed,
    Merged,
}

/// A pull request's metadata, as one `fetch_pr` reads it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequest {
    pub key: PrKey,
    pub title: String,
    pub state: PrState,
    pub is_draft: bool,
    pub author: String,
    /// The description, as markdown.
    pub body: String,
    /// The branch the pull request merges into (`baseRefName`).
    pub base_ref: RefName,
    /// The pull request's own branch (`headRefName`); on a fork it names a branch of the fork.
    pub head_ref: RefName,
    /// The head commit (`headRefOid`).
    pub head_oid: String,
    /// Whether the head branch lives in another repository (a fork).
    pub is_cross_repository: bool,
    pub labels: Vec<String>,
    pub reviewers: Vec<String>,
    /// Numbers of the issues the pull request closes.
    pub linked_issues: Vec<u64>,
    pub checks: Checks,
}

/// How a file changed, from the status letter of `git diff --raw`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileStatus {
    Added,
    Modified,
    Deleted,
    Renamed,
    Copied,
    TypeChanged,
}

/// One changed file of the pull request's diff.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrFile {
    /// The path at head (for a deleted file, its path at the base).
    pub path: String,
    /// The path at the base, for a renamed or copied file.
    pub old_path: Option<String>,
    pub status: FileStatus,
    /// Lines added; 0 for a binary file.
    pub added: u64,
    /// Lines removed; 0 for a binary file.
    pub removed: u64,
    pub old_oid: String,
    pub new_oid: String,
    pub binary: bool,
}

/// Which side of the diff a line is on, as GitHub names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Side {
    /// The base (removed lines).
    Left,
    /// The head (added and context lines).
    Right,
}

impl Side {
    /// GitHub's word for the side.
    pub fn as_github(self) -> &'static str {
        match self {
            Side::Left => "LEFT",
            Side::Right => "RIGHT",
        }
    }
}

/// Whether a review thread is resolved. Being outdated is separate ([`Thread::outdated`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadState {
    Open,
    Resolved,
}

/// A review thread on a line or a range of lines of one file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Thread {
    /// GitHub's node id, used to reply and to resolve.
    pub id: String,
    pub path: String,
    /// The line in the current diff; `None` when the thread is outdated.
    pub line: Option<u32>,
    /// The first line of a multi-line thread.
    pub start_line: Option<u32>,
    /// The line when the thread was made.
    pub original_line: Option<u32>,
    pub side: Side,
    pub state: ThreadState,
    /// The code the thread was on no longer matches the current head.
    pub outdated: bool,
    /// The diff hunk the thread was made on, to anchor an outdated thread.
    pub diff_hunk: String,
    pub comments: Vec<Comment>,
}

/// One comment of a review thread, or a pull request comment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comment {
    /// GitHub's node id.
    pub id: String,
    pub author: String,
    pub body: String,
    /// When it was made, as GitHub writes it (RFC 3339).
    pub created_at: String,
    pub url: String,
    /// Written by the logged-in user.
    pub by_viewer: bool,
}

/// The checks of the head commit, counted by outcome.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checks {
    pub passed: u32,
    pub failed: u32,
    pub pending: u32,
}

/// The one-word summary of [`Checks`] the badge shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChecksState {
    /// No checks ran.
    None,
    Pending,
    Failed,
    Passed,
}

impl Checks {
    /// Failed when any failed, else pending when any is pending, else passed when any passed.
    pub fn state(&self) -> ChecksState {
        if self.failed > 0 {
            ChecksState::Failed
        } else if self.pending > 0 {
            ChecksState::Pending
        } else if self.passed > 0 {
            ChecksState::Passed
        } else {
            ChecksState::None
        }
    }
}

/// A pull request next to this one in a stack: one whose head is this one's base, or one whose
/// base is this one's head.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackEntry {
    pub key: PrKey,
    pub title: String,
    pub state: PrState,
    pub base_ref: RefName,
    pub head_ref: RefName,
}

/// The verdict of a submitted review.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Verdict {
    Comment,
    Approve,
    RequestChanges,
}

impl Verdict {
    /// The `event` value of GitHub's review submission.
    pub fn as_event(self) -> &'static str {
        match self {
            Verdict::Comment => "COMMENT",
            Verdict::Approve => "APPROVE",
            Verdict::RequestChanges => "REQUEST_CHANGES",
        }
    }
}
