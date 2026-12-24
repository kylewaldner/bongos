//! The release version pin in the definitions' `project.toml`:
//!
//! ```toml
//! [release]
//! version = "0.4.7"
//! ```
//!
//! The rule is deliberately simple, because the installers read the same key with Python's
//! `tomllib` and apply the same rule: the value must be a string of exactly three dot-separated
//! decimal numbers, `X.Y.Z`. Each part is one or more ASCII digits with no leading zero (`0` alone
//! is fine, `01` is not). A leading `v`, a missing or extra part, a prerelease suffix and a TOML
//! number are all refused. A missing `[release]` table, or one without `version`, means no pin
//! (the latest release); other keys in the table are not this rule's business.

use std::fmt;

use serde::Deserialize;
use toml::Spanned;

use crate::layout::PROJECT_FILE;

/// A valid pinned release version, `X.Y.Z`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleasePin(pub String);

/// Why a `project.toml` holds no valid pin: the file, the 1-based line of the offending value (or
/// of the syntax error), and what is wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinError {
    pub file: String,
    pub line: usize,
    pub message: String,
}

impl fmt::Display for PinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} line {}: {}", self.file, self.line, self.message)
    }
}

impl std::error::Error for PinError {}

#[derive(Deserialize)]
struct Root {
    release: Option<Release>,
}

#[derive(Deserialize)]
struct Release {
    version: Option<Spanned<toml::Value>>,
}

/// The release pin of `text`, the contents of `project.toml`: `Ok(None)` when there is none.
pub fn parse(text: &str) -> Result<Option<ReleasePin>, PinError> {
    let root: Root = toml::from_str(text).map_err(|error| PinError {
        file: PROJECT_FILE.to_string(),
        line: error.span().map_or(1, |span| line_of(text, span.start)),
        message: error.message().to_string(),
    })?;
    let Some(version) = root.release.and_then(|release| release.version) else {
        return Ok(None);
    };
    let line = line_of(text, version.span().start);
    let fail = |message: String| PinError {
        file: PROJECT_FILE.to_string(),
        line,
        message,
    };
    let toml::Value::String(value) = version.into_inner() else {
        return Err(fail(
            "release version must be a string like \"0.4.7\"".to_string(),
        ));
    };
    if is_triple(&value) {
        Ok(Some(ReleasePin(value)))
    } else {
        Err(fail(format!(
            "release version {value:?} must be three dot-separated numbers like \"0.4.7\", \
             without a leading v or leading zeros"
        )))
    }
}

fn is_triple(value: &str) -> bool {
    let parts: Vec<&str> = value.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|part| {
            !part.is_empty()
                && part.bytes().all(|byte| byte.is_ascii_digit())
                && (*part == "0" || !part.starts_with('0'))
        })
}

/// The 1-based line of byte `offset` in `text`.
fn line_of(text: &str, offset: usize) -> usize {
    let end = offset.min(text.len());
    text.as_bytes()[..end]
        .iter()
        .filter(|&&byte| byte == b'\n')
        .count()
        + 1
}
