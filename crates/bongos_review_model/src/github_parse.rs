//! Readers for what `gh` prints: the GraphQL answers to [`PR_QUERY`], [`THREADS_QUERY`] and the
//! thread mutations, the REST pulls list of a stack read, and the address of a new comment.
//!
//! Every reader returns a [`ParseError`] naming the [`Operation`] when GitHub's answer does not
//! have the expected shape: a missing or renamed field, a value of the wrong type, an enum value
//! not known here, a ref name git would refuse, or a GraphQL `errors` array. None of them panics
//! or fills in a default for a field that is missing; only the values GitHub documents as
//! nullable are read as absent (a deleted user's `author` becomes [`GHOST`], an outdated
//! thread's `line` becomes `None`). Error text names fields, never their values, so it never
//! holds a comment body.
//!
//! Text read from GitHub is data: bodies, paths and ref names come out exactly as GitHub sent
//! them, and the builders in [`crate::github`] keep them out of `gh`'s options.
//!
//! [`PR_QUERY`]: crate::github::PR_QUERY
//! [`THREADS_QUERY`]: crate::github::THREADS_QUERY

use std::fmt;

use serde_json::Value;

use crate::github::GhError;
use crate::key::{PrKey, RefName, RefNameError};
use crate::types::{Checks, Comment, PrState, PullRequest, Side, StackEntry, Thread, ThreadState};

/// The login GitHub shows for a deleted account, used when an `author` is null.
pub const GHOST: &str = "ghost";

/// The longest GraphQL error `type` kept in a [`ParseCause::GraphQl`], in bytes. The free-text
/// `message` is never kept, because it can carry attacker-controlled text.
pub const GRAPHQL_MESSAGE_MAX: usize = 200;

/// One of the reads and writes of [`crate::github::GitHub`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Operation {
    AuthStatus,
    FetchPr,
    FetchThreads,
    FetchStack,
    Reply,
    SetResolved,
    NewThread,
    PrComment,
    SubmitReview,
}

impl Operation {
    /// Every operation, in the order of the trait.
    pub const ALL: [Operation; 9] = [
        Operation::AuthStatus,
        Operation::FetchPr,
        Operation::FetchThreads,
        Operation::FetchStack,
        Operation::Reply,
        Operation::SetResolved,
        Operation::NewThread,
        Operation::PrComment,
        Operation::SubmitReview,
    ];

    /// The trait method's name.
    pub fn name(self) -> &'static str {
        match self {
            Operation::AuthStatus => "auth_status",
            Operation::FetchPr => "fetch_pr",
            Operation::FetchThreads => "fetch_threads",
            Operation::FetchStack => "fetch_stack",
            Operation::Reply => "reply",
            Operation::SetResolved => "set_resolved",
            Operation::NewThread => "new_thread",
            Operation::PrComment => "pr_comment",
            Operation::SubmitReview => "submit_review",
        }
    }

    /// Whether the operation changes something on GitHub.
    pub fn is_write(self) -> bool {
        matches!(
            self,
            Operation::Reply
                | Operation::SetResolved
                | Operation::NewThread
                | Operation::PrComment
                | Operation::SubmitReview
        )
    }
}

impl fmt::Display for Operation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Why an answer from GitHub could not be read. Fields are named by their dotted path from the
/// document (or from the list item, for fields inside a list); values are never included.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ParseCause {
    #[error("the answer is empty")]
    Empty,
    #[error("the answer is not valid JSON (line {line}, column {column})")]
    NotJson { line: usize, column: usize },
    #[error("the field `{0}` is missing")]
    Missing(String),
    #[error("the field `{0}` has an unexpected type or value")]
    Unexpected(String),
    #[error("the field `{field}` is not a valid ref name: {error}")]
    BadRef { field: String, error: RefNameError },
    #[error("GitHub returned an error: {0}")]
    GraphQl(String),
    #[error("the last page says more pages follow")]
    Truncated,
}

/// An answer from GitHub that could not be read, and the operation it answered.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("Could not read GitHub's answer to {operation}: {cause}")]
pub struct ParseError {
    pub operation: Operation,
    pub cause: ParseCause,
}

impl From<ParseError> for GhError {
    fn from(error: ParseError) -> Self {
        GhError::Other(error.to_string())
    }
}

/// A review thread after a resolve or unresolve mutation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedThread {
    pub id: String,
    pub resolved: bool,
}

/// Reads the answer to [`PR_QUERY`](crate::github::PR_QUERY) for `key`.
///
/// Labels, review requests and check contexts are read with `first: 100` and closing issues
/// with `first: 50`, so a pull request with more sees only the first ones: [`Checks`] then
/// counts at most 100 checks, and `labels` holds at most 100 names. A requested reviewer that is
/// neither a user nor a team (null, or an object with neither `login` nor `name`) is skipped.
/// A null `statusCheckRollup`, or no commit, means no checks.
pub fn parse_pr(key: PrKey, json: &str) -> Result<PullRequest, ParseError> {
    let reader = Reader(Operation::FetchPr);
    let data = reader.graphql_data(json)?;
    let pr = reader.get(&data, "repository.pullRequest")?;
    if !pr.is_object() {
        return Err(reader.unexpected("repository.pullRequest"));
    }

    let state = match reader.str(pr, "state")? {
        "OPEN" => PrState::Open,
        "CLOSED" => PrState::Closed,
        "MERGED" => PrState::Merged,
        _ => return Err(reader.unexpected("state")),
    };

    let labels = reader
        .array(pr, "labels.nodes")?
        .iter()
        .map(|label| reader.str(label, "name").map(str::to_string))
        .collect::<Result<Vec<_>, _>>()?;

    let mut reviewers = Vec::new();
    for request in reader.array(pr, "reviewRequests.nodes")? {
        let reviewer = reader.get(request, "requestedReviewer")?;
        if reviewer.is_null() {
            continue;
        }
        let Some(fields) = reviewer.as_object() else {
            return Err(reader.unexpected("requestedReviewer"));
        };
        let name = match (fields.get("login"), fields.get("name")) {
            (Some(login), _) => login.as_str(),
            (None, Some(name)) => name.as_str(),
            (None, None) => continue,
        };
        let Some(name) = name else {
            return Err(reader.unexpected("requestedReviewer"));
        };
        reviewers.push(name.to_string());
    }

    let linked_issues = reader
        .array(pr, "closingIssuesReferences.nodes")?
        .iter()
        .map(|issue| reader.u64(issue, "number"))
        .collect::<Result<Vec<_>, _>>()?;

    let mut checks = Checks::default();
    if let Some(commit) = reader.array(pr, "commits.nodes")?.last() {
        let rollup = reader.get(commit, "commit.statusCheckRollup")?;
        if !rollup.is_null() {
            for context in reader.array(rollup, "contexts.nodes")? {
                match reader.check(context)? {
                    Outcome::Passed => checks.passed += 1,
                    Outcome::Failed => checks.failed += 1,
                    Outcome::Pending => checks.pending += 1,
                }
            }
        }
    }

    Ok(PullRequest {
        key,
        title: reader.str(pr, "title")?.to_string(),
        state,
        is_draft: reader.bool(pr, "isDraft")?,
        author: reader.author(pr)?,
        body: reader.str(pr, "body")?.to_string(),
        base_ref: reader.ref_name(pr, "baseRefName")?,
        head_ref: reader.ref_name(pr, "headRefName")?,
        head_oid: reader.str(pr, "headRefOid")?.to_string(),
        is_cross_repository: reader.bool(pr, "isCrossRepository")?,
        labels,
        reviewers,
        linked_issues,
        checks,
    })
}

/// Reads the output of [`fetch_threads_request`](crate::github::fetch_threads_request): `gh api
/// graphql --paginate` without `--slurp` prints one JSON document per page, one after another,
/// and the threads of the pages are joined in order. The last page must say no page follows.
///
/// Each thread's comments are read with `first: 100`, so a thread with more than 100 comments
/// holds only its first 100; the list is not known to be complete. A thread's `diff_hunk` is
/// its first comment's (empty for a thread without comments).
pub fn parse_threads(stream: &str) -> Result<Vec<Thread>, ParseError> {
    let reader = Reader(Operation::FetchThreads);
    if stream.trim().is_empty() {
        return Err(reader.error(ParseCause::Empty));
    }
    let mut threads = Vec::new();
    let mut has_next_page = false;
    for page in serde_json::Deserializer::from_str(stream).into_iter::<Value>() {
        let page = page.map_err(|error| reader.not_json(&error))?;
        let data = reader.graphql_value(&page)?;
        let review_threads = reader.get(data, "repository.pullRequest.reviewThreads")?;
        has_next_page = reader.bool(review_threads, "pageInfo.hasNextPage")?;
        for node in reader.array(review_threads, "nodes")? {
            threads.push(reader.thread(node)?);
        }
    }
    if has_next_page {
        return Err(reader.error(ParseCause::Truncated));
    }
    Ok(threads)
}

/// Reads one REST pulls list (one of [`fetch_stack_requests`](crate::github::fetch_stack_requests)).
/// The key comes from `base.repo` and `number`; a closed entry with a `merged_at` is merged. Only
/// `head.ref` is read from the head, so an entry whose head is a fork, or whose fork was deleted
/// (`head.repo` null), still reads. The request asks for 100 per page and reads one page, so at
/// most 100 entries are seen.
pub fn parse_stack(json: &str) -> Result<Vec<StackEntry>, ParseError> {
    let reader = Reader(Operation::FetchStack);
    let document = reader.document(json)?;
    let Some(pulls) = document.as_array() else {
        return Err(reader.unexpected("(list)"));
    };
    pulls
        .iter()
        .map(|pull| {
            let owner = reader.str(pull, "base.repo.owner.login")?;
            let repo = reader.str(pull, "base.repo.name")?;
            let number = reader.u64(pull, "number")?;
            let key = PrKey::from_parts(owner, repo, number)
                .map_err(|_| reader.unexpected("base.repo"))?;
            let merged = !reader.get(pull, "merged_at")?.is_null();
            let state = match (reader.str(pull, "state")?, merged) {
                (_, true) => PrState::Merged,
                ("open", false) => PrState::Open,
                ("closed", false) => PrState::Closed,
                _ => return Err(reader.unexpected("state")),
            };
            Ok(StackEntry {
                key,
                title: reader.str(pull, "title")?.to_string(),
                state,
                base_ref: reader.ref_name(pull, "base.ref")?,
                head_ref: reader.ref_name(pull, "head.ref")?,
            })
        })
        .collect()
}

/// Reads the answer to [`REPLY_MUTATION`](crate::github::REPLY_MUTATION): the new comment.
pub fn parse_reply(json: &str) -> Result<Comment, ParseError> {
    let reader = Reader(Operation::Reply);
    let data = reader.graphql_data(json)?;
    let comment = reader.get(&data, "addPullRequestReviewThreadReply.comment")?;
    reader.comment(comment)
}

/// Reads the REST answer to a new review thread or a pull request comment (`operation` is
/// [`Operation::NewThread`] or [`Operation::PrComment`]): the new comment's `html_url`.
pub fn parse_comment_url(operation: Operation, json: &str) -> Result<String, ParseError> {
    let reader = Reader(operation);
    let document = reader.document(json)?;
    let url = reader.str(&document, "html_url")?;
    if url.is_empty() {
        return Err(reader.unexpected("html_url"));
    }
    Ok(url.to_string())
}

/// Reads the answer to [`RESOLVE_MUTATION`](crate::github::RESOLVE_MUTATION) (`resolved` true)
/// or [`UNRESOLVE_MUTATION`](crate::github::UNRESOLVE_MUTATION) (`resolved` false): the thread's
/// id and whether it is now resolved.
pub fn parse_set_resolved(json: &str, resolved: bool) -> Result<ResolvedThread, ParseError> {
    let reader = Reader(Operation::SetResolved);
    let data = reader.graphql_data(json)?;
    let path = if resolved {
        "resolveReviewThread.thread"
    } else {
        "unresolveReviewThread.thread"
    };
    let thread = reader.get(&data, path)?;
    Ok(ResolvedThread {
        id: reader.str(thread, "id")?.to_string(),
        resolved: reader.bool(thread, "isResolved")?,
    })
}

/// Checks any GraphQL answer for `operation` and returns its `data`: an answer with a non-empty
/// `errors` array, or without a non-null `data`, is an error.
pub fn graphql_data(operation: Operation, json: &str) -> Result<Value, ParseError> {
    Reader(operation).graphql_data(json)
}

enum Outcome {
    Passed,
    Failed,
    Pending,
}

/// Field access that names the operation in every error.
struct Reader(Operation);

impl Reader {
    fn error(&self, cause: ParseCause) -> ParseError {
        ParseError {
            operation: self.0,
            cause,
        }
    }

    fn missing(&self, path: &str) -> ParseError {
        self.error(ParseCause::Missing(path.to_string()))
    }

    fn unexpected(&self, path: &str) -> ParseError {
        self.error(ParseCause::Unexpected(path.to_string()))
    }

    fn not_json(&self, error: &serde_json::Error) -> ParseError {
        self.error(ParseCause::NotJson {
            line: error.line(),
            column: error.column(),
        })
    }

    fn document(&self, json: &str) -> Result<Value, ParseError> {
        if json.trim().is_empty() {
            return Err(self.error(ParseCause::Empty));
        }
        serde_json::from_str(json).map_err(|error| self.not_json(&error))
    }

    /// The `data` of a GraphQL answer, checked by [`Reader::graphql_value`].
    fn graphql_data(&self, json: &str) -> Result<Value, ParseError> {
        let mut document = self.document(json)?;
        self.graphql_value(&document)?;
        Ok(document
            .get_mut("data")
            .map(Value::take)
            .unwrap_or_default())
    }

    fn graphql_value<'a>(&self, document: &'a Value) -> Result<&'a Value, ParseError> {
        if !document.is_object() {
            return Err(self.unexpected("(document)"));
        }
        if let Some(errors) = document.get("errors") {
            let Some(errors) = errors.as_array() else {
                return Err(self.unexpected("errors"));
            };
            if let Some(first) = errors.first() {
                let text = first
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("unspecified error");
                let more = match errors.len() {
                    1 => String::new(),
                    count => format!(" (and {} more)", count - 1),
                };
                return Err(self.error(ParseCause::GraphQl(format!(
                    "{}{more}",
                    short(text, GRAPHQL_MESSAGE_MAX)
                ))));
            }
        }
        match document.get("data") {
            None => Err(self.missing("data")),
            Some(Value::Null) => Err(self.unexpected("data")),
            Some(data) => Ok(data),
        }
    }

    fn get<'a>(&self, value: &'a Value, path: &str) -> Result<&'a Value, ParseError> {
        let mut current = value;
        for name in path.split('.') {
            current = current
                .as_object()
                .and_then(|fields| fields.get(name))
                .ok_or_else(|| self.missing(path))?;
        }
        Ok(current)
    }

    fn str<'a>(&self, value: &'a Value, path: &str) -> Result<&'a str, ParseError> {
        self.get(value, path)?
            .as_str()
            .ok_or_else(|| self.unexpected(path))
    }

    fn bool(&self, value: &Value, path: &str) -> Result<bool, ParseError> {
        self.get(value, path)?
            .as_bool()
            .ok_or_else(|| self.unexpected(path))
    }

    fn u64(&self, value: &Value, path: &str) -> Result<u64, ParseError> {
        self.get(value, path)?
            .as_u64()
            .ok_or_else(|| self.unexpected(path))
    }

    /// A line number that may be null.
    fn line(&self, value: &Value, path: &str) -> Result<Option<u32>, ParseError> {
        let field = self.get(value, path)?;
        if field.is_null() {
            return Ok(None);
        }
        field
            .as_u64()
            .and_then(|line| u32::try_from(line).ok())
            .map(Some)
            .ok_or_else(|| self.unexpected(path))
    }

    fn array<'a>(&self, value: &'a Value, path: &str) -> Result<&'a Vec<Value>, ParseError> {
        self.get(value, path)?
            .as_array()
            .ok_or_else(|| self.unexpected(path))
    }

    fn ref_name(&self, value: &Value, path: &str) -> Result<RefName, ParseError> {
        RefName::new(self.str(value, path)?).map_err(|error| {
            self.error(ParseCause::BadRef {
                field: path.to_string(),
                error,
            })
        })
    }

    /// `author { login }`, where a null author is a deleted account.
    fn author(&self, value: &Value) -> Result<String, ParseError> {
        let author = self.get(value, "author")?;
        if author.is_null() {
            return Ok(GHOST.to_string());
        }
        Ok(self.str(author, "login")?.to_string())
    }

    fn check(&self, context: &Value) -> Result<Outcome, ParseError> {
        match self.str(context, "__typename")? {
            "CheckRun" => match self.str(context, "status")? {
                "COMPLETED" => match self.str(context, "conclusion")? {
                    "SUCCESS" | "NEUTRAL" | "SKIPPED" => Ok(Outcome::Passed),
                    "FAILURE" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED"
                    | "STARTUP_FAILURE" => Ok(Outcome::Failed),
                    // A stale check run waits to be run again.
                    "STALE" => Ok(Outcome::Pending),
                    _ => Err(self.unexpected("conclusion")),
                },
                "REQUESTED" | "QUEUED" | "IN_PROGRESS" | "WAITING" | "PENDING" => {
                    Ok(Outcome::Pending)
                }
                _ => Err(self.unexpected("status")),
            },
            "StatusContext" => match self.str(context, "state")? {
                "SUCCESS" => Ok(Outcome::Passed),
                "FAILURE" | "ERROR" => Ok(Outcome::Failed),
                "PENDING" | "EXPECTED" => Ok(Outcome::Pending),
                _ => Err(self.unexpected("state")),
            },
            _ => Err(self.unexpected("__typename")),
        }
    }

    fn thread(&self, node: &Value) -> Result<Thread, ParseError> {
        let side = match self.str(node, "diffSide")? {
            "LEFT" => Side::Left,
            "RIGHT" => Side::Right,
            _ => return Err(self.unexpected("diffSide")),
        };
        let state = if self.bool(node, "isResolved")? {
            ThreadState::Resolved
        } else {
            ThreadState::Open
        };
        let nodes = self.array(node, "comments.nodes")?;
        let diff_hunk = match nodes.first() {
            Some(first) => self.str(first, "diffHunk")?.to_string(),
            None => String::new(),
        };
        let comments = nodes
            .iter()
            .map(|comment| self.comment(comment))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Thread {
            id: self.str(node, "id")?.to_string(),
            path: self.str(node, "path")?.to_string(),
            line: self.line(node, "line")?,
            start_line: self.line(node, "startLine")?,
            original_line: self.line(node, "originalLine")?,
            side,
            state,
            outdated: self.bool(node, "isOutdated")?,
            diff_hunk,
            comments,
        })
    }

    fn comment(&self, node: &Value) -> Result<Comment, ParseError> {
        Ok(Comment {
            id: self.str(node, "id")?.to_string(),
            author: self.author(node)?,
            body: self.str(node, "body")?.to_string(),
            created_at: self.str(node, "createdAt")?.to_string(),
            url: self.str(node, "url")?.to_string(),
            by_viewer: self.bool(node, "viewerDidAuthor")?,
        })
    }
}

/// The first `max` bytes of `text` without control or invisible formatting characters (such as
/// bidirectional overrides), cut at a character boundary.
fn short(text: &str, max: usize) -> String {
    let mut kept = String::new();
    let hidden = |character: &char| {
        character.is_control()
            || matches!(
                *character,
                '\u{200B}'..='\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2066}'..='\u{2069}'
                    | '\u{FEFF}'
            )
    };
    for character in text.chars().filter(|character| !hidden(character)) {
        if kept.len() + character.len_utf8() > max {
            kept.push('…');
            break;
        }
        kept.push(character);
    }
    kept
}
