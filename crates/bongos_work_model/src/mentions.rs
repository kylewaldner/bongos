//! Finding mentions of tasks in free text.
//!
//! Given a piece of text and a list of tasks described by plain strings (an id, an optional
//! display path, an optional slug path and an optional goal), `find` returns the places where the
//! text refers to a task. A task can be named by its full id, by the first eight characters of
//! its id, by its display path (the goals of its ancestors and itself joined with " / "), by its
//! slug path (the slugs joined with "/"), or by its goal when the goal has at least three words.
//!
//! Matching ignores case and works on word boundaries: a match never starts or ends inside a run
//! of letters or digits. Runs of whitespace match any run of whitespace, and whitespace around a
//! "/" in a path is optional. The module is pure: it works on strings only and knows nothing
//! about the task tree.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;

/// The strings by which one task can be mentioned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionTarget {
    pub id: String,
    /// Goals from the top down joined with " / "; used only with two or more segments.
    pub display_path: Option<String>,
    /// Slugs from the top down joined with "/"; used only with two or more segments.
    pub slug_path: Option<String>,
    /// The task's goal; used only when it has at least three words.
    pub goal: Option<String>,
}

impl MentionTarget {
    pub fn new(
        id: &str,
        display_path: Option<&str>,
        slug_path: Option<&str>,
        goal: Option<&str>,
    ) -> Self {
        Self {
            id: id.to_string(),
            display_path: display_path.map(str::to_string),
            slug_path: slug_path.map(str::to_string),
            goal: goal.map(str::to_string),
        }
    }
}

/// Which of a target's names matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchKind {
    Id,
    IdPrefix,
    DisplayPath,
    SlugPath,
    Goal,
}

/// One mention: the target's id, the byte range in the original text, and what matched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mention {
    pub target: String,
    pub span: Range<usize>,
    pub matched: MatchKind,
}

const ID_PREFIX_CHARS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tok {
    Ch(char),
    /// One or more whitespace characters.
    WsPlus,
    /// Zero or more whitespace characters.
    WsStar,
}

fn fold(c: char) -> char {
    let mut lower = c.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(one), None) => one,
        _ => c,
    }
}

fn push_words(tokens: &mut Vec<Tok>, segment: &str) {
    for (index, word) in segment.split_whitespace().enumerate() {
        if index > 0 {
            tokens.push(Tok::WsPlus);
        }
        tokens.extend(word.chars().map(|c| Tok::Ch(fold(c))));
    }
}

fn literal_pattern(text: &str) -> Vec<Tok> {
    text.chars().map(|c| Tok::Ch(fold(c))).collect()
}

fn goal_pattern(goal: &str) -> Option<Vec<Tok>> {
    if goal.split_whitespace().count() < 3 {
        return None;
    }
    let mut tokens = Vec::new();
    push_words(&mut tokens, goal);
    Some(tokens)
}

fn path_pattern(path: &str) -> Option<Vec<Tok>> {
    let segments: Vec<&str> = path
        .split('/')
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .collect();
    if segments.len() < 2 {
        return None;
    }
    let mut tokens = Vec::new();
    for (index, segment) in segments.iter().enumerate() {
        if index > 0 {
            tokens.extend([Tok::WsStar, Tok::Ch('/'), Tok::WsStar]);
        }
        push_words(&mut tokens, segment);
    }
    Some(tokens)
}

/// Matches `pattern` against `text` starting at index `start`; returns the end index.
fn match_at(text: &[char], start: usize, pattern: &[Tok]) -> Option<usize> {
    let mut at = start;
    for token in pattern {
        match token {
            Tok::Ch(expected) => {
                if text.get(at) != Some(expected) {
                    return None;
                }
                at += 1;
            }
            Tok::WsPlus | Tok::WsStar => {
                let begin = at;
                while text.get(at).is_some_and(|c| c.is_whitespace()) {
                    at += 1;
                }
                if *token == Tok::WsPlus && at == begin {
                    return None;
                }
            }
        }
    }
    Some(at)
}

/// The patterns of a list of targets, built once and reused for many texts. Each pattern is
/// indexed by its leading run of literal characters, so a text position is checked only against
/// the patterns that can start there.
#[derive(Debug, Clone)]
pub struct Matcher {
    ids: Vec<String>,
    /// For each pattern: its target's index in `ids`, its kind and its tokens. Patterns of one
    /// target are consecutive, in the order they are tried.
    patterns: Vec<(usize, MatchKind, Vec<Tok>)>,
    /// Patterns by their leading literal characters.
    by_lead: HashMap<Vec<char>, Vec<usize>>,
    /// The distinct lengths of the keys of `by_lead`, ascending.
    lead_lengths: Vec<usize>,
    /// Patterns with no leading literal character, tried at every position.
    unkeyed: Vec<usize>,
}

impl Matcher {
    pub fn new(targets: &[MentionTarget]) -> Self {
        let mut patterns: Vec<(usize, MatchKind, Vec<Tok>)> = Vec::new();
        for (order, target) in targets.iter().enumerate() {
            if !target.id.trim().is_empty() {
                patterns.push((order, MatchKind::Id, literal_pattern(target.id.trim())));
                let id_chars: Vec<char> = target.id.trim().chars().collect();
                if id_chars.len() >= ID_PREFIX_CHARS {
                    let prefix: String = id_chars[..ID_PREFIX_CHARS].iter().collect();
                    patterns.push((order, MatchKind::IdPrefix, literal_pattern(&prefix)));
                }
            }
            if let Some(tokens) = target.display_path.as_deref().and_then(path_pattern) {
                patterns.push((order, MatchKind::DisplayPath, tokens));
            }
            if let Some(tokens) = target.slug_path.as_deref().and_then(path_pattern) {
                patterns.push((order, MatchKind::SlugPath, tokens));
            }
            if let Some(tokens) = target.goal.as_deref().and_then(goal_pattern) {
                patterns.push((order, MatchKind::Goal, tokens));
            }
        }
        let mut by_lead: HashMap<Vec<char>, Vec<usize>> = HashMap::new();
        let mut unkeyed = Vec::new();
        for (index, (_, _, tokens)) in patterns.iter().enumerate() {
            let lead: Vec<char> = tokens
                .iter()
                .map_while(|token| match token {
                    Tok::Ch(c) => Some(*c),
                    Tok::WsPlus | Tok::WsStar => None,
                })
                .collect();
            if lead.is_empty() {
                unkeyed.push(index);
            } else {
                by_lead.entry(lead).or_default().push(index);
            }
        }
        let lead_lengths: Vec<usize> = by_lead
            .keys()
            .map(Vec::len)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        Self {
            ids: targets.iter().map(|target| target.id.clone()).collect(),
            patterns,
            by_lead,
            lead_lengths,
            unkeyed,
        }
    }

    /// Finds every mention of any target in `text`, sorted by span start. For one target,
    /// mentions that overlap keep only the longest; a target mentioned at separate places appears
    /// once per place.
    pub fn find(&self, text: &str) -> Vec<Mention> {
        let positions: Vec<(usize, char)> = text.char_indices().collect();
        let folded: Vec<char> = positions.iter().map(|(_, c)| fold(*c)).collect();
        let byte_at = |index: usize| positions.get(index).map_or(text.len(), |(byte, _)| *byte);

        // Per target: (start, pattern index, end, kind) of every match.
        let mut candidates: BTreeMap<usize, Vec<(usize, usize, usize, MatchKind)>> =
            BTreeMap::new();
        let mut tried: Vec<usize> = Vec::new();
        for start in 0..folded.len() {
            if start > 0 && positions[start - 1].1.is_alphanumeric() {
                continue;
            }
            tried.clear();
            tried.extend_from_slice(&self.unkeyed);
            for &length in &self.lead_lengths {
                let Some(lead) = folded.get(start..start + length) else {
                    break;
                };
                if let Some(indices) = self.by_lead.get(lead) {
                    tried.extend_from_slice(indices);
                }
            }
            for &index in &tried {
                let (order, kind, pattern) = &self.patterns[index];
                if let Some(end) = match_at(&folded, start, pattern)
                    && end > start
                    && !positions.get(end).is_some_and(|(_, c)| c.is_alphanumeric())
                {
                    candidates
                        .entry(*order)
                        .or_default()
                        .push((start, index, end, *kind));
                }
            }
        }

        let mut found: Vec<(usize, Mention)> = Vec::new();
        for (order, mut matches) in candidates {
            // The order the patterns were tried in: by start, then the target's pattern order.
            matches.sort_by_key(|(start, index, _, _)| (*start, *index));
            let mut matches: Vec<(usize, usize, MatchKind)> = matches
                .into_iter()
                .map(|(start, _, end, kind)| (start, end, kind))
                .collect();
            // Longest first, so a shorter overlapping match of the same target is dropped.
            matches.sort_by_key(|(start, end, _)| (std::cmp::Reverse(end - start), *start));
            let mut kept: Vec<(usize, usize, MatchKind)> = Vec::new();
            for candidate in matches {
                if kept
                    .iter()
                    .all(|(start, end, _)| candidate.1 <= *start || candidate.0 >= *end)
                {
                    kept.push(candidate);
                }
            }
            for (start, end, kind) in kept {
                found.push((
                    order,
                    Mention {
                        target: self.ids[order].clone(),
                        span: byte_at(start)..byte_at(end),
                        matched: kind,
                    },
                ));
            }
        }

        found.sort_by_key(|(order, mention)| (mention.span.start, *order, mention.span.end));
        found.into_iter().map(|(_, mention)| mention).collect()
    }
}

/// Finds every mention of any target in `text`, sorted by span start. For one target, mentions
/// that overlap keep only the longest; a target mentioned at separate places appears once per
/// place. To search many texts for the same targets, build a [`Matcher`] once instead.
pub fn find(text: &str, targets: &[MentionTarget]) -> Vec<Mention> {
    Matcher::new(targets).find(text)
}
