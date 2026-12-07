//! Pull request references and ref names.
//!
//! A [`PrKey`] is made only by [`parse_pr_ref`] (or by deserializing, which applies the same
//! checks), so its owner, repository and number are always safe to put in a URL, a path or a
//! process argument. A [`RefName`] is a branch name that passed git's `check-ref-format` rules
//! plus a few stricter ones; only `RefName` text may be placed in a refspec.

use std::fmt;

use serde::{Deserialize, Serialize};

/// The two forms [`parse_pr_ref`] accepts, as shown to the user when a reference is refused.
pub const ACCEPTED_FORMS: &str =
    "https://github.com/<owner>/<repo>/pull/<number> or <owner>/<repo>#<number>";

/// The longest owner name GitHub allows.
const OWNER_MAX: usize = 39;
/// The longest repository name GitHub allows.
const REPO_MAX: usize = 100;
/// The longest ref name accepted, in bytes.
const REF_MAX: usize = 255;

/// Why a pull request reference was refused. The input is never echoed back, since it may be
/// long or hold control characters.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PrRefError {
    #[error("Enter a pull request: {ACCEPTED_FORMS}")]
    Empty,
    #[error("Review mode supports github.com pull requests: {ACCEPTED_FORMS}")]
    UnsupportedHost,
    #[error("Not a pull request reference; use {ACCEPTED_FORMS}")]
    Malformed,
    #[error("The owner name is not valid; use {ACCEPTED_FORMS}")]
    InvalidOwner,
    #[error("The repository name is not valid; use {ACCEPTED_FORMS}")]
    InvalidRepo,
    #[error("The pull request number is not valid; use {ACCEPTED_FORMS}")]
    InvalidNumber,
}

/// A pull request on github.com: `<owner>/<repo>#<number>`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "RawPrKey")]
pub struct PrKey {
    owner: String,
    repo: String,
    number: u64,
}

#[derive(Deserialize)]
struct RawPrKey {
    owner: String,
    repo: String,
    number: u64,
}

impl TryFrom<RawPrKey> for PrKey {
    type Error = PrRefError;

    fn try_from(raw: RawPrKey) -> Result<Self, Self::Error> {
        PrKey::from_parts(&raw.owner, &raw.repo, raw.number)
    }
}

impl PrKey {
    pub(crate) fn from_parts(owner: &str, repo: &str, number: u64) -> Result<Self, PrRefError> {
        if !valid_owner(owner) {
            return Err(PrRefError::InvalidOwner);
        }
        if !valid_repo(repo) {
            return Err(PrRefError::InvalidRepo);
        }
        if number == 0 {
            return Err(PrRefError::InvalidNumber);
        }
        Ok(Self {
            owner: owner.to_string(),
            repo: repo.to_string(),
            number,
        })
    }

    pub fn owner(&self) -> &str {
        &self.owner
    }

    pub fn repo(&self) -> &str {
        &self.repo
    }

    pub fn number(&self) -> u64 {
        self.number
    }

    /// The canonical web address, rebuilt from the key alone.
    pub fn url(&self) -> String {
        format!(
            "https://github.com/{}/{}/pull/{}",
            self.owner, self.repo, self.number
        )
    }
}

impl fmt::Display for PrKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}#{}", self.owner, self.repo, self.number)
    }
}

/// Parses `https://github.com/<owner>/<repo>/pull/<n>` (optionally followed by a path, a query or
/// a fragment, such as `/files` or `#discussion_r1`) or `<owner>/<repo>#<n>`. Surrounding
/// whitespace is ignored; whitespace, control characters or non-ASCII text anywhere else refuse
/// the input. Only `https` on the host `github.com` (any case, no port, no user info) is
/// accepted. Never panics.
pub fn parse_pr_ref(input: &str) -> Result<PrKey, PrRefError> {
    let text = input.trim();
    if text.is_empty() {
        return Err(PrRefError::Empty);
    }
    if !text.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(PrRefError::Malformed);
    }
    if let Some((scheme, rest)) = text.split_once("://") {
        if !scheme.eq_ignore_ascii_case("https") {
            return Err(PrRefError::UnsupportedHost);
        }
        return parse_url_rest(rest);
    }
    parse_short(text)
}

/// The part of a URL after `https://`.
fn parse_url_rest(rest: &str) -> Result<PrKey, PrRefError> {
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(authority_end);
    if !authority.eq_ignore_ascii_case("github.com") {
        return Err(PrRefError::UnsupportedHost);
    }
    let path = path.strip_prefix('/').ok_or(PrRefError::Malformed)?;
    let (owner, path) = path.split_once('/').ok_or(PrRefError::Malformed)?;
    let (repo, path) = path.split_once('/').ok_or(PrRefError::Malformed)?;
    let path = path.strip_prefix("pull/").ok_or(PrRefError::Malformed)?;
    let number_end = path.find(['/', '?', '#']).unwrap_or(path.len());
    let (number, _trailing) = path.split_at(number_end);
    PrKey::from_parts(owner, repo, parse_number(number)?)
}

/// `<owner>/<repo>#<n>`.
fn parse_short(text: &str) -> Result<PrKey, PrRefError> {
    let (name, number) = text.split_once('#').ok_or(PrRefError::Malformed)?;
    let (owner, repo) = name.split_once('/').ok_or(PrRefError::Malformed)?;
    if repo.contains('/') {
        return Err(PrRefError::InvalidRepo);
    }
    PrKey::from_parts(owner, repo, parse_number(number)?)
}

/// Plain decimal digits without a leading zero or sign, above 0 and within `u64`.
fn parse_number(text: &str) -> Result<u64, PrRefError> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) || text.starts_with('0') {
        return Err(PrRefError::InvalidNumber);
    }
    match text.parse::<u64>() {
        Ok(number) if number > 0 => Ok(number),
        _ => Err(PrRefError::InvalidNumber),
    }
}

/// `[A-Za-z0-9-]{1,39}`, not starting with `-`.
fn valid_owner(owner: &str) -> bool {
    (1..=OWNER_MAX).contains(&owner.len())
        && !owner.starts_with('-')
        && owner
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// `[A-Za-z0-9._-]{1,100}`, not starting with `-` and holding no `..` (so never `.` or `..`).
fn valid_repo(repo: &str) -> bool {
    (1..=REPO_MAX).contains(&repo.len())
        && !repo.starts_with('-')
        && repo != "."
        && !repo.contains("..")
        && repo
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

/// Why a ref name was refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RefNameError {
    #[error("the ref name is empty")]
    Empty,
    #[error("the ref name is longer than {REF_MAX} bytes")]
    TooLong,
    #[error("the ref name starts with '-'")]
    LeadingDash,
    #[error("the ref name holds a character git does not allow")]
    BadCharacter,
    #[error("the ref name holds a sequence git does not allow")]
    BadSequence,
    #[error("the ref name has an empty or invalid path component")]
    BadComponent,
}

/// A branch name (such as GitHub's `baseRefName`) that passed git's `check-ref-format` rules: no
/// leading `-`, no `..`, `@{`, `//`, control characters, spaces or `~^:?*[\`, no component
/// starting with `.` or ending in `.lock`, no leading or trailing `/`, no trailing `.`, and not
/// `@`. Only `RefName` text may be placed in a refspec.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RefName(String);

impl RefName {
    pub fn new(name: impl Into<String>) -> Result<Self, RefNameError> {
        let name = name.into();
        check_ref_name(&name)?;
        Ok(Self(name))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn check_ref_name(name: &str) -> Result<(), RefNameError> {
    if name.is_empty() {
        return Err(RefNameError::Empty);
    }
    if name.len() > REF_MAX {
        return Err(RefNameError::TooLong);
    }
    if name.starts_with('-') {
        return Err(RefNameError::LeadingDash);
    }
    if name.chars().any(|c| {
        c.is_control() || c.is_whitespace() || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
    }) {
        return Err(RefNameError::BadCharacter);
    }
    if name.contains("..") || name.contains("@{") || name == "@" || name.ends_with('.') {
        return Err(RefNameError::BadSequence);
    }
    if name
        .split('/')
        .any(|part| part.is_empty() || part.starts_with('.') || part.ends_with(".lock"))
    {
        return Err(RefNameError::BadComponent);
    }
    Ok(())
}

impl TryFrom<String> for RefName {
    type Error = RefNameError;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        Self::new(name)
    }
}

impl From<RefName> for String {
    fn from(name: RefName) -> Self {
        name.0
    }
}

impl AsRef<str> for RefName {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RefName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
