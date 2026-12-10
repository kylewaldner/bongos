//! The token language of a profile's paths and values: `{home}`, `{project}`, `{profile}`,
//! `{host}`, `{lane}`, `{lane_index}`, `{drive.<name>}`, `{loc.<name>}` and `{value.<name>}`.
//! `{repo}`, `{slug}` and `{loc.lanes.<kind>.*.<dir>}` are left in place for a later resolver.
//! There are no expressions. A path from a token is never canonicalized here.

use std::collections::BTreeMap;
use std::fmt;

/// What a token may name where it is used.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TokenScope {
    pub home: String,
    /// The first 12 hex digits of the project id.
    pub project: String,
    /// The profile's slug.
    pub profile: String,
    pub host: String,
    /// Set inside a lane binding only.
    pub lane: Option<String>,
    pub lane_index: Option<u32>,
    /// Drive name to mount path.
    pub drives: BTreeMap<String, String>,
    /// Location name to its path text, not yet expanded.
    pub locations: BTreeMap<String, String>,
    /// Value name to its text.
    pub values: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenError {
    /// `{` with no closing `}`.
    Unterminated(String),
    Unknown(String),
    /// A known token used where it has no meaning, such as `{lane}` outside a lane binding.
    OutOfScope(String),
    UnknownDrive(String),
    UnknownLocation(String),
    UnknownValue(String),
    /// The locations named, in order, ending where the cycle closes.
    Cycle(Vec<String>),
}

impl fmt::Display for TokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unterminated(text) => write!(f, "token `{text}` has no closing brace"),
            Self::Unknown(name) => write!(f, "unknown token `{{{name}}}`"),
            Self::OutOfScope(name) => {
                write!(f, "token `{{{name}}}` is not available here")
            }
            Self::UnknownDrive(name) => write!(f, "`{{drive.{name}}}` names no drive"),
            Self::UnknownLocation(name) => write!(f, "`{{loc.{name}}}` names no location"),
            Self::UnknownValue(name) => write!(f, "`{{value.{name}}}` names no value"),
            Self::Cycle(names) => write!(f, "locations form a cycle: {}", names.join(" -> ")),
        }
    }
}

impl std::error::Error for TokenError {}

/// Expands every token of `text`.
pub fn expand(text: &str, scope: &TokenScope) -> Result<String, TokenError> {
    expand_in(text, scope, &mut Vec::new())
}

fn expand_in(
    text: &str,
    scope: &TokenScope,
    stack: &mut Vec<String>,
) -> Result<String, TokenError> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            return Err(TokenError::Unterminated(rest[open..].to_string()));
        };
        let name = &after[..close];
        match resolve(name, scope, stack)? {
            Some(value) => out.push_str(&value),
            None => {
                out.push('{');
                out.push_str(name);
                out.push('}');
            }
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// `None` leaves the token in place.
fn resolve(
    name: &str,
    scope: &TokenScope,
    stack: &mut Vec<String>,
) -> Result<Option<String>, TokenError> {
    match name {
        "home" => Ok(Some(scope.home.clone())),
        "project" => Ok(Some(scope.project.clone())),
        "profile" => Ok(Some(scope.profile.clone())),
        "host" => Ok(Some(scope.host.clone())),
        "repo" | "slug" => Ok(None),
        "lane" => scope
            .lane
            .clone()
            .map(Some)
            .ok_or_else(|| TokenError::OutOfScope(name.to_string())),
        "lane_index" => scope
            .lane_index
            .map(|index| Some(index.to_string()))
            .ok_or_else(|| TokenError::OutOfScope(name.to_string())),
        _ => {
            if let Some(drive) = name.strip_prefix("drive.") {
                scope
                    .drives
                    .get(drive)
                    .cloned()
                    .map(Some)
                    .ok_or_else(|| TokenError::UnknownDrive(drive.to_string()))
            } else if let Some(location) = name.strip_prefix("loc.") {
                if location.starts_with("lanes.") && location.contains(".*.") {
                    return Ok(None);
                }
                let text = scope
                    .locations
                    .get(location)
                    .ok_or_else(|| TokenError::UnknownLocation(location.to_string()))?;
                if let Some(position) = stack.iter().position(|seen| seen == location) {
                    let mut cycle = stack[position..].to_vec();
                    cycle.push(location.to_string());
                    return Err(TokenError::Cycle(cycle));
                }
                stack.push(location.to_string());
                let expanded = expand_in(text, scope, stack);
                stack.pop();
                expanded.map(Some)
            } else if let Some(value) = name.strip_prefix("value.") {
                scope
                    .values
                    .get(value)
                    .cloned()
                    .map(Some)
                    .ok_or_else(|| TokenError::UnknownValue(value.to_string()))
            } else {
                Err(TokenError::Unknown(name.to_string()))
            }
        }
    }
}
