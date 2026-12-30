//! The Slack token: which kind it is, refusing the kinds that cannot read or post, and keeping it
//! out of every message. A `SlackToken` has no `Display`, and its `Debug` never shows the token.

use std::fmt;
use std::sync::LazyLock;

use bongos_integration_core::{Secret, SecretKind};
use bongos_redact::Redactor;
use regex::Regex;

/// What every token is replaced with in text that may be shown or logged.
pub const HIDDEN: &str = "slack token (hidden)";

/// Anything shaped like a Slack token (`xox?-…`, `xoxe.…`, `xapp-…`): the prefix, then every
/// ASCII letter, digit and `-` after it.
const TOKEN_PATTERN: &str = r"xapp-[A-Za-z0-9-]*|xox[A-Za-z0-9][-.][A-Za-z0-9-]*";

/// What makes a [`SlackToken`] a Slack token: its marker, its `Debug` text and the shape of
/// other tokens.
#[derive(Clone, Copy, Debug)]
pub struct SlackKey;

impl SecretKind for SlackKey {
    const MARKER: &'static str = HIDDEN;
    const DEBUG: &'static str = HIDDEN;
    const PATTERNS: &'static [&'static str] = &[TOKEN_PATTERN];
    const PATTERNS_AFTER_CONTROL: &'static [&'static str] = &[];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TokenKind {
    /// A user OAuth token (`xoxp-`): reads and posts as the user.
    User,
    /// A bot token (`xoxb-`): reads and posts as the app's bot.
    Bot,
}

/// Why a pasted text is not a usable token. The message never repeats the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TokenError {
    #[error(
        "this is a refresh token; turn off token rotation for the app and paste its user OAuth token"
    )]
    Refresh,
    #[error("an app-level token cannot read or post")]
    AppLevel,
    #[error("not a Slack user or bot token")]
    NotAToken,
}

/// A Slack user or bot token. `Debug` prints [`HIDDEN`].
#[derive(Clone)]
pub struct SlackToken(Secret<SlackKey>);

impl fmt::Debug for SlackToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl PartialEq for SlackToken {
    fn eq(&self, other: &Self) -> bool {
        self.0.expose() == other.0.expose()
    }
}

impl Eq for SlackToken {}

impl SlackToken {
    /// Checks the kind of `text` (trimmed) before any request is made.
    pub fn parse(text: &str) -> Result<Self, TokenError> {
        let text = text.trim();
        token_kind(text)?;
        Secret::new(text).map(Self).ok_or(TokenError::NotAToken)
    }

    pub fn kind(&self) -> TokenKind {
        token_kind(self.0.expose()).expect("checked on parse")
    }

    /// The token itself, for the `Authorization` header and the credential store only.
    pub fn secret(&self) -> &str {
        self.0.expose()
    }

    /// A redactor that replaces this token, and anything else that looks like a Slack token,
    /// with [`HIDDEN`].
    pub fn redactor(&self) -> Redactor {
        self.0.redactor()
    }
}

/// The kind of the token in `text`, or why it is refused.
pub fn token_kind(text: &str) -> Result<TokenKind, TokenError> {
    let body = |prefix: &str| {
        text.strip_prefix(prefix).is_some_and(|rest| {
            !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
    };
    if body("xoxp-") {
        Ok(TokenKind::User)
    } else if body("xoxb-") {
        Ok(TokenKind::Bot)
    } else if text.starts_with("xoxe") {
        Err(TokenError::Refresh)
    } else if text.starts_with("xapp-") {
        Err(TokenError::AppLevel)
    } else {
        Err(TokenError::NotAToken)
    }
}

/// Finds everything shaped like a Slack token, with no particular token in mind.
static SHAPES: LazyLock<Redactor> = LazyLock::new(|| {
    Redactor::new([])
        .with_marker(HIDDEN)
        .with_patterns([Regex::new(TOKEN_PATTERN).expect("the token pattern is a valid regex")])
});

/// Replaces everything in `text` that looks like a Slack token (`xox?-…`, `xoxe.…`, `xapp-…`)
/// with [`HIDDEN`].
pub fn redact(text: &str) -> String {
    SHAPES.redact_str(text).into_owned()
}
