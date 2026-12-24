//! Pure rules for note names: what a name may contain, how an arbitrary string becomes a safe
//! file or folder component, and how default names are chosen.

use std::fmt;

/// The longest note name, in bytes.
const MAX_NAME_BYTES: usize = 200;

/// The fallback component when nothing usable is left.
const FALLBACK: &str = "project";

/// Why a note name was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameError {
    Empty,
    TooLong,
    ForbiddenCharacter(char),
    LeadingDot,
    Reserved,
}

impl fmt::Display for NameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NameError::Empty => write!(f, "The name is empty"),
            NameError::TooLong => write!(f, "The name is longer than {MAX_NAME_BYTES} bytes"),
            NameError::ForbiddenCharacter(c) => {
                write!(f, "The name cannot contain {}", c.escape_debug())
            }
            NameError::LeadingDot => write!(f, "The name cannot start with a dot"),
            NameError::Reserved => write!(f, "The name is reserved"),
        }
    }
}

impl std::error::Error for NameError {}

fn is_forbidden(c: char) -> bool {
    c.is_control() || matches!(c, '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*')
}

/// Checks that `name` can be used as a note name.
pub fn validate_note_name(name: &str) -> Result<(), NameError> {
    if name.trim().is_empty() {
        return Err(NameError::Empty);
    }
    if name.len() > MAX_NAME_BYTES {
        return Err(NameError::TooLong);
    }
    if let Some(c) = name.chars().find(|c| is_forbidden(*c)) {
        return Err(NameError::ForbiddenCharacter(c));
    }
    if name == "." || name == ".." {
        return Err(NameError::Reserved);
    }
    if name.starts_with('.') {
        return Err(NameError::LeadingDot);
    }
    Ok(())
}

/// Forbidden characters replaced by `-` and leading dots stripped; may be empty.
fn sanitize(name: &str) -> String {
    let replaced: String = name
        .chars()
        .map(|c| if is_forbidden(c) { '-' } else { c })
        .collect();
    replaced.trim_start_matches('.').to_string()
}

/// Turns any string into a safe file or folder component, falling back to `project`.
pub fn safe_component(name: &str) -> String {
    let sanitized = sanitize(name);
    if sanitized.trim().is_empty() {
        FALLBACK.to_string()
    } else {
        sanitized
    }
}

/// Whether two names are the same, ignoring case.
pub fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// The lowest free `<prefix>-<n>`, counting from 1.
pub fn next_numbered<S: AsRef<str>>(prefix: &str, taken: &[S]) -> String {
    (1u64..)
        .map(|n| format!("{prefix}-{n}"))
        .find(|candidate| !taken.iter().any(|t| same_name(t.as_ref(), candidate)))
        .expect("an unbounded range always yields a free name")
}

/// A suggested note name for a buffer name, or `None` for the plain scratch buffers.
pub fn default_from_buffer_name(buffer_name: &str) -> Option<String> {
    let inner = match buffer_name
        .strip_prefix('*')
        .and_then(|rest| rest.strip_suffix('*'))
    {
        Some(inner) => {
            if inner == "scratch" {
                return None;
            }
            if let Some(digits) = inner.strip_prefix("scratch-") {
                if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
                    return None;
                }
            }
            inner
        }
        None => buffer_name,
    };
    let sanitized = sanitize(inner.trim_matches('*'));
    if sanitized.trim().is_empty() || sanitized.chars().all(|c| c == '-') {
        return None;
    }
    Some(sanitized)
}
