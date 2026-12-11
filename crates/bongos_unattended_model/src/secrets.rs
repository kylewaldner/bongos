//! Secret patterns: the project's `project_repository.secret_patterns` (the list landings and
//! snapshots withhold) plus its `unattended.secret_patterns`. There is no second, built-in list.
//!
//! A pattern is named by its list and its number in that list ("secret pattern 2
//! (project_repository.secret_patterns)"), never by what it matched: no output, log line or
//! error of this crate holds a matched value.

use regex::Regex;
use serde::{Deserialize, Serialize};

/// The list of `project_repository.secret_patterns`.
pub const PROJECT_LIST: &str = "project_repository.secret_patterns";
/// The list of `unattended.secret_patterns`.
pub const UNATTENDED_LIST: &str = "unattended.secret_patterns";

/// The longest text a log line or ledger row keeps, after redaction.
pub const MAX_LOGGED_CHARS: usize = 200;

/// One list of patterns as the settings give it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatternList {
    pub list: String,
    pub patterns: Vec<String>,
}

impl PatternList {
    pub fn new(list: &str, patterns: &[String]) -> Self {
        Self {
            list: list.to_string(),
            patterns: patterns.to_vec(),
        }
    }
}

/// A compiled pattern with its name.
#[derive(Debug, Clone)]
pub struct SecretPattern {
    pub list: String,
    /// Its number in its list, from 1.
    pub number: usize,
    regex: Regex,
}

impl SecretPattern {
    /// "secret pattern <n> (<list>)".
    pub fn name(&self) -> String {
        pattern_name(&self.list, self.number)
    }
}

fn pattern_name(list: &str, number: usize) -> String {
    format!("secret pattern {number} ({list})")
}

/// The compiled patterns of every list, and the names of those that do not compile.
#[derive(Debug, Clone, Default)]
pub struct SecretPatterns {
    patterns: Vec<SecretPattern>,
    invalid: Vec<String>,
}

impl SecretPatterns {
    pub fn compile(lists: &[PatternList]) -> Self {
        let mut compiled = Self::default();
        for list in lists {
            for (index, pattern) in list.patterns.iter().enumerate() {
                let number = index + 1;
                match Regex::new(pattern) {
                    Ok(regex) => compiled.patterns.push(SecretPattern {
                        list: list.list.clone(),
                        number,
                        regex,
                    }),
                    Err(_) => compiled.invalid.push(pattern_name(&list.list, number)),
                }
            }
        }
        compiled
    }

    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty() && self.invalid.is_empty()
    }

    /// The names of the patterns that do not compile ("secret pattern 3 (...)").
    pub fn invalid(&self) -> &[String] {
        &self.invalid
    }

    /// The first pattern that matches some of `text` (a match of no characters holds no value
    /// and does not count).
    pub fn first_hit(&self, text: &str) -> Option<&SecretPattern> {
        self.patterns
            .iter()
            .find(|pattern| pattern.regex.find_iter(text).any(|found| !found.is_empty()))
    }
}

/// `text` with every match of `patterns` replaced by `[redacted: secret pattern <n> (<list>)]`.
/// The matches of all patterns are found in the original text and overlapping ones are joined,
/// so one pattern's replacement never leaves part of another's match in view. When a pattern
/// does not compile nothing of `text` can be shown, and the whole text is withheld.
pub fn redact(text: &str, patterns: &SecretPatterns) -> String {
    if let Some(name) = patterns.invalid.first() {
        return format!("[withheld: {name} does not compile]");
    }
    let mut ranges: Vec<(usize, usize, &SecretPattern)> = Vec::new();
    for pattern in &patterns.patterns {
        for found in pattern
            .regex
            .find_iter(text)
            .filter(|found| !found.is_empty())
        {
            ranges.push((found.start(), found.end(), pattern));
        }
    }
    if ranges.is_empty() {
        return text.to_string();
    }
    ranges.sort_by_key(|(start, end, _)| (*start, std::cmp::Reverse(*end)));
    let mut merged: Vec<(usize, usize, &SecretPattern)> = Vec::new();
    for (start, end, pattern) in ranges {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end, pattern)),
        }
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (start, end, pattern) in merged {
        out.push_str(&text[at..start]);
        out.push_str(&format!("[redacted: {}]", pattern.name()));
        at = end;
    }
    out.push_str(&text[at..]);
    out
}

/// [`redact`], then cut to [`MAX_LOGGED_CHARS`] characters (redacting first, so a cut never
/// leaves part of a secret the pattern no longer matches).
pub fn redact_short(text: &str, patterns: &SecretPatterns) -> String {
    let redacted = redact(text, patterns);
    if redacted.chars().count() <= MAX_LOGGED_CHARS {
        return redacted;
    }
    let mut cut: String = redacted.chars().take(MAX_LOGGED_CHARS).collect();
    cut.push('…');
    cut
}
