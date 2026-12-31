//! Turning a failed `gh` run into a [`ForgeError`].

use bongos_git::gh::{self, GhClass};
use thiserror::Error;

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum ForgeError {
    /// `resets_at` is a unix time in seconds, present only when the text carried an absolute one.
    #[error("rate limited")]
    RateLimited { resets_at: Option<u64> },
    #[error("access denied")]
    Denied,
    #[error("not found")]
    NotFound,
    #[error("offline")]
    Offline,
    #[error("{0}")]
    Other(String),
    /// The forge implementation does not offer this call.
    #[error("unsupported")]
    Unsupported,
    /// HTTP 403: the credentials are known but may not do this.
    #[error("forbidden")]
    Forbidden,
}

/// Classifies a finished `gh` process from its exit code and stderr.
///
/// `exit == None` means the process did not exit normally (killed, or timed out), which is
/// `Offline`. Rate-limit text wins over the HTTP status. HTTP 401 is `Denied`; HTTP 403 is `Forbidden`. The reset time is read only as an
/// absolute unix time from `x-ratelimit-reset: <secs>` or `reset at <secs>` (case-insensitive);
/// relative hints such as "try again in 60 seconds" give `resets_at: None`.
pub fn classify(exit: Option<i32>, stderr: &str) -> ForgeError {
    if exit.is_none() {
        return ForgeError::Offline;
    }
    let failure = gh::classify(exit, stderr);
    if failure.has(GhClass::RateLimited) {
        ForgeError::RateLimited {
            resets_at: failure.resets_at(),
        }
    } else if failure.has(GhClass::LoggedOut) {
        ForgeError::Denied
    } else if failure.has(GhClass::Forbidden) {
        ForgeError::Forbidden
    } else if failure.has(GhClass::AssignRefused) {
        // `gh issue create` refusing an assignee says "could not assign user: 'x' not found";
        // that is no missing resource, so it stays `Other` with its text.
        ForgeError::Other(stderr.trim().to_string())
    } else if failure.has(GhClass::NotFound) {
        ForgeError::NotFound
    } else if failure.has(GhClass::ServerError) || failure.has(GhClass::Offline) {
        // A transient server error (5xx) is retried like an unreachable GitHub.
        ForgeError::Offline
    } else {
        ForgeError::Other(stderr.trim().to_string())
    }
}
