//! Turning a failed `gh` run into a [`ForgeError`].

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
    let lower = stderr.to_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| lower.contains(n));
    if exit.is_none() {
        return ForgeError::Offline;
    }
    if has(&[
        "api rate limit exceeded",
        "secondary rate limit",
        "rate limit exceeded",
        "http 429",
        "abuse detection",
    ]) {
        return ForgeError::RateLimited {
            resets_at: reset_time(&lower),
        };
    }
    if has(&[
        "http 401",
        "bad credentials",
        "authentication required",
        "gh auth login",
    ]) {
        return ForgeError::Denied;
    }
    if has(&["http 403", "resource not accessible by integration"]) {
        return ForgeError::Forbidden;
    }
    // `gh issue create` refusing an assignee says "could not assign user: 'x' not found"; that
    // is no missing resource, so it stays `Other` with its text.
    if has(&["could not assign user"]) {
        return ForgeError::Other(stderr.trim().to_string());
    }
    if has(&["http 404", "not found", "could not resolve to a"]) {
        return ForgeError::NotFound;
    }
    if has(&[
        "http 500",
        "http 502",
        "http 503",
        "http 504",
        "bad gateway",
        "service unavailable",
        "gateway time-out",
    ]) {
        return ForgeError::Offline;
    }
    if has(&[
        "error connecting to",
        "dial tcp",
        "no such host",
        "i/o timeout",
        "timeout",
        "timed out",
        "could not resolve host",
        "connection refused",
        "network is unreachable",
    ]) {
        return ForgeError::Offline;
    }
    ForgeError::Other(stderr.trim().to_string())
}

fn reset_time(lower: &str) -> Option<u64> {
    for marker in ["x-ratelimit-reset:", "reset at", "resets at"] {
        if let Some(index) = lower.find(marker) {
            let rest = lower[index + marker.len()..].trim_start();
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            if let Ok(value) = digits.parse() {
                return Some(value);
            }
        }
    }
    None
}
