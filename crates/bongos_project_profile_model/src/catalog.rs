//! Suggesting a profile for a machine: pure ordering, never a choice (opening a project sets no
//! pointer).

use crate::format::Expects;

/// The facts of this machine a profile's expectations are compared with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Machine {
    pub host: String,
    pub os: String,
    pub drive_labels: Vec<String>,
}

/// How well a profile's expectations match, ordered best last in the derived `Ord`: a host-name
/// match counts before an OS match, which counts before the number of drive labels present.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct MatchScore {
    pub host: bool,
    pub os: bool,
    pub drive_labels: usize,
}

/// Every profile `(slug, expects)` with its score, best first, ties by slug.
pub fn suggest(profiles: &[(&str, &Expects)], machine: &Machine) -> Vec<(String, MatchScore)> {
    let mut scored: Vec<(String, MatchScore)> = profiles
        .iter()
        .map(|(slug, expects)| {
            let score = MatchScore {
                host: expects
                    .host
                    .as_deref()
                    .is_some_and(|pattern| glob_matches(pattern, &machine.host)),
                os: expects
                    .os
                    .as_deref()
                    .is_some_and(|os| os.eq_ignore_ascii_case(&machine.os)),
                drive_labels: expects
                    .drive_labels
                    .iter()
                    .filter(|label| machine.drive_labels.contains(label))
                    .count(),
            };
            ((*slug).to_string(), score)
        })
        .collect();
    scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored
}

/// A `*` (any run) and `?` (one character) pattern, case-insensitive.
pub fn glob_matches(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.to_lowercase().chars().collect();
    let text: Vec<char> = text.to_lowercase().chars().collect();
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, t));
            p += 1;
        } else if let Some((star_p, star_t)) = star {
            p = star_p + 1;
            t = star_t + 1;
            star = Some((star_p, star_t + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}
