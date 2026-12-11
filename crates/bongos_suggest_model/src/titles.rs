//! Title ranking and the gray completion text shown after the caret.

use std::collections::HashSet;

use crate::types::TitleCandidate;

/// Where a title candidate came from; earlier kinds rank first on ties.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TitleKind {
    /// A code symbol name.
    Symbol,
    /// A file name.
    File,
    /// An existing box title.
    Title,
}

/// A candidate that survived ranking, with its kind.
#[derive(Clone, Debug, PartialEq)]
pub struct RankedTitle {
    /// The candidate.
    pub candidate: TitleCandidate,
    /// Where it came from.
    pub kind: TitleKind,
}

fn chars_eq_ignore_case(a: char, b: char) -> bool {
    a == b || a.to_lowercase().eq(b.to_lowercase())
}

fn starts_with_ignore_case(title: &str, prefix: &str) -> bool {
    let mut title_chars = title.chars();
    prefix.chars().all(|p| {
        title_chars
            .next()
            .is_some_and(|t| chars_eq_ignore_case(t, p))
    })
}

/// Ranks candidates for a typed prefix: case-sensitive prefix matches first, then shorter titles,
/// then symbol before file before title, then alphabetical. Candidates that do not match the
/// prefix even ignoring case are dropped, and identical titles keep only their best kind.
pub fn rank_titles(prefix: &str, candidates: Vec<(TitleKind, TitleCandidate)>) -> Vec<RankedTitle> {
    let mut keyed: Vec<(bool, usize, TitleKind, RankedTitle)> = candidates
        .into_iter()
        .filter(|(_, c)| starts_with_ignore_case(&c.title, prefix))
        .map(|(kind, candidate)| {
            let exact_case = candidate.title.starts_with(prefix);
            let len = candidate.title.chars().count();
            (!exact_case, len, kind, RankedTitle { candidate, kind })
        })
        .collect();
    keyed.sort_by(|a, b| {
        (a.0, a.1, a.2, &a.3.candidate.title).cmp(&(b.0, b.1, b.2, &b.3.candidate.title))
    });
    let mut seen = HashSet::new();
    keyed
        .into_iter()
        .map(|(_, _, _, ranked)| ranked)
        .filter(|ranked| seen.insert(ranked.candidate.title.clone()))
        .collect()
}

/// The text to show gray after the caret: what `title` has beyond `prefix`. `None` when the title
/// does not start with the prefix (ignoring case) or has nothing beyond it.
pub fn completion_suffix(prefix: &str, title: &str) -> Option<String> {
    if !starts_with_ignore_case(title, prefix) {
        return None;
    }
    let remainder: String = title.chars().skip(prefix.chars().count()).collect();
    (!remainder.is_empty()).then_some(remainder)
}

/// The suffix of the top ranked candidate that has one. An empty prefix gives `None`.
pub fn best_completion(
    prefix: &str,
    candidates: Vec<(TitleKind, TitleCandidate)>,
) -> Option<String> {
    if prefix.is_empty() {
        return None;
    }
    rank_titles(prefix, candidates)
        .into_iter()
        .find_map(|ranked| completion_suffix(prefix, &ranked.candidate.title))
}

#[cfg(test)]
#[path = "titles_tests.rs"]
mod tests;
