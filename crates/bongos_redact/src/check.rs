//! The harness that runs the shared cases and generated properties against a redactor. A failure
//! names the case and the index of the offending string, never the string, since it may be a
//! secret.

use std::fmt;

use proptest::prelude::*;
use proptest::sample::Index;
use proptest::string::string_regex;
use proptest::test_runner::{Config, RngSeed, TestCaseError, TestRunner};

use crate::SecretValue;
use crate::cases::{CASES, Case, Kind};

/// Asserts that no `hidden` string of `case` survives in `output` and that every `kept` one does.
pub fn assert_hidden(case: &Case, output: &str) {
    let name = case.name;
    if let Some(i) = case
        .hidden
        .iter()
        .position(|hidden| output.contains(hidden))
    {
        panic!("case {name}: hidden string #{i} survived");
    }
    if let Some(i) = case.kept.iter().position(|kept| !output.contains(kept)) {
        panic!("case {name}: kept string #{i} is missing");
    }
}

/// Runs `redact` over every case of `kind` and checks its output with [`assert_hidden`]. A case
/// that gives no values and no patterns (the first use, nothing configured) must come back
/// unchanged.
pub fn run_table(kind: Kind, redact: impl Fn(&Case) -> String) {
    let mut ran = 0;
    for case in CASES.iter().filter(|case| case.kind == kind) {
        let output = redact(case);
        let nothing_given = case.values.is_empty() && case.patterns.is_empty();
        if kind != Kind::Heuristics && nothing_given && output != case.text {
            panic!("case {}: the text changed with nothing to hide", case.name);
        }
        assert_hidden(case, &output);
        ran += 1;
    }
    assert!(ran > 0, "no case of kind {kind:?}");
}

/// A generated text and what it holds. Its `Debug` shows only counts, so a failing property never
/// prints a generated secret.
#[derive(Clone)]
pub struct Embedded {
    /// The secret values a redactor is given (empty for patterns and heuristics).
    pub values: Vec<SecretValue>,
    pub text: String,
    /// What must not survive.
    pub hidden: Vec<SecretValue>,
    /// Filler words that must stay.
    pub kept: Vec<String>,
}

impl fmt::Debug for Embedded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Embedded {{ {} values, {} hidden, {} kept, {} chars }}",
            self.values.len(),
            self.hidden.len(),
            self.kept.len(),
            self.text.chars().count()
        )
    }
}

impl Embedded {
    /// Checks `output` as [`assert_hidden`] does, as a property failure.
    pub fn check(&self, output: &str) -> Result<(), TestCaseError> {
        if let Some(i) = self.hidden.iter().position(|v| output.contains(v.expose())) {
            return Err(TestCaseError::fail(format!("hidden string #{i} survived")));
        }
        if let Some(i) = self.kept.iter().position(|kept| !output.contains(kept)) {
            return Err(TestCaseError::fail(format!("kept string #{i} is missing")));
        }
        Ok(())
    }
}

/// Filler words: lowercase ASCII, none of them a secret name, prefix or `bearer`.
const FILLER: &[&str] = &[
    "the", "build", "ran", "on", "main", "and", "passed", "lane", "note", "for", "with", "x",
];

/// Characters of a generated secret value: no lowercase ASCII and no space, so a value never
/// stands in filler text or in a redactor's replacement (`<secret>`, `[hidden]`).
const SECRET_CHARS: &[char] = &[
    'A', 'K', 'Q', 'Z', 'G', 'H', '0', '3', '7', '9', '"', '\\', '\'', '-', '_', 'é', 'ж', '日',
];

fn secret_chars(len: std::ops::Range<usize>) -> impl Strategy<Value = Vec<char>> {
    prop::collection::vec(prop::sample::select(SECRET_CHARS), len)
}

/// Embeds `secrets` in filler, each joined to its neighbors by one of `joins`.
fn embed(secrets: Vec<String>, joins: &'static [&'static str]) -> impl Strategy<Value = Embedded> {
    let count = secrets.len();
    (
        prop::collection::vec(
            prop::collection::vec(prop::sample::select(FILLER), 0..3),
            count + 1,
        ),
        prop::collection::vec(prop::sample::select(joins), count * 2),
    )
        .prop_map(move |(words, glue)| {
            let mut text = String::new();
            for (at, chunk) in words.iter().enumerate() {
                text.push_str(&chunk.join(" "));
                if let Some(secret) = secrets.get(at) {
                    text.push_str(glue[at * 2]);
                    text.push_str(secret);
                    text.push_str(glue[at * 2 + 1]);
                }
            }
            Embedded {
                values: Vec::new(),
                text,
                hidden: secrets.iter().map(SecretValue::new).collect(),
                kept: words.concat().into_iter().map(str::to_string).collect(),
            }
        })
}

/// Secret values (ASCII and not, with quotes and backslashes; sometimes an overlapping or prefix
/// pair cut from one string) embedded in filler, the values in [`Embedded::values`].
pub fn embedded_values() -> impl Strategy<Value = Embedded> {
    // (values, what stands in the text): each value on its own.
    let single = prop::collection::vec(secret_chars(3..12), 1..4).prop_map(|values| {
        let values: Vec<String> = values.into_iter().map(String::from_iter).collect();
        (values.clone(), values)
    });
    // A head and a tail of one string that overlap (or one a prefix of the other), the string
    // standing once, whole.
    let pair = (secret_chars(6..14), any::<Index>(), any::<Index>()).prop_map(|(chars, a, b)| {
        let half = chars.len() / 2;
        let start = a.index(half);
        let end = half + 1 + b.index(chars.len() - half);
        let values = vec![
            String::from_iter(&chars[..end]),
            String::from_iter(&chars[start..]),
        ];
        (values, vec![String::from_iter(&chars)])
    });
    prop_oneof![single, pair].prop_flat_map(|(values, shown)| {
        embed(shown, &[" ", "", "\n"]).prop_map(move |mut embedded| {
            embedded.values = values.iter().map(SecretValue::new).collect();
            embedded.hidden = embedded.values.clone();
            embedded
        })
    })
}

/// The patterns [`embedded_matches`] makes matches of.
pub const PROPERTY_PATTERNS: &[&str] = &["SECRET-[0-9]{6}", "tok_[a-z]{8}", "ключ-[а-я]{4}"];

/// Matches of [`PROPERTY_PATTERNS`] embedded in filler, the matches in [`Embedded::hidden`].
pub fn embedded_matches() -> impl Strategy<Value = Embedded> {
    let one = prop::sample::select(PROPERTY_PATTERNS).prop_flat_map(|pattern| {
        string_regex(pattern).unwrap_or_else(|_| panic!("pattern {pattern} is a regex"))
    });
    prop::collection::vec(one, 1..4).prop_flat_map(|matches| embed(matches, &[" ", ""]))
}

/// Token-shaped secrets (a known prefix and a run, `Bearer` and a token, a secret assignment, a
/// long hex run) in filler; the secret part of each in [`Embedded::hidden`].
pub fn heuristic_tokens() -> impl Strategy<Value = Embedded> {
    const PREFIXES: &[&str] = &["ghp_", "github_pat_", "glpat-", "sk-", "xoxb-"];
    const NAMES: &[&str] = &["TOKEN", "api_key", "--password", "SECRET"];
    let run = || string_regex("[A-Z0-9]{6,20}").expect("a regex");
    let prefixed = (prop::sample::select(PREFIXES), run())
        .prop_map(|(prefix, run)| (format!("{prefix}{run}"), run));
    let bearer = run().prop_map(|token| (format!("Bearer {token}"), token));
    let assigned = (prop::sample::select(NAMES), run())
        .prop_map(|(name, value)| (format!("{name}={value}"), value));
    let long = string_regex("[0-9A-F]{32,40}")
        .expect("a regex")
        .prop_map(|hex| (hex.clone(), hex));
    let token = prop_oneof![prefixed, bearer, assigned, long];
    prop::collection::vec(token, 1..3).prop_flat_map(|tokens| {
        let hidden: Vec<SecretValue> = tokens
            .iter()
            .map(|(_, secret)| SecretValue::new(secret))
            .collect();
        let shown = tokens.into_iter().map(|(word, _)| word).collect();
        embed(shown, &[" "]).prop_map(move |mut embedded| {
            embedded.hidden = hidden.clone();
            // A notification is cut to one short line, so filler may be cut away.
            embedded.kept.clear();
            embedded
        })
    })
}

fn run_property(strategy: impl Strategy<Value = Embedded>, test: impl Fn(&Embedded) -> String) {
    let mut runner = TestRunner::new(Config {
        cases: 64,
        rng_seed: RngSeed::Fixed(127),
        failure_persistence: None,
        ..Config::default()
    });
    if let Err(error) = runner.run(&strategy, |embedded| embedded.check(&test(&embedded))) {
        // The error's own Debug would print only counts, but its reason is ours: keep to it.
        let reason = match error {
            proptest::test_runner::TestError::Fail(reason, _) => reason.to_string(),
            proptest::test_runner::TestError::Abort(reason) => reason.to_string(),
        };
        panic!("property failed: {reason}");
    }
}

/// Runs a values redactor (`redact(values, text)`) over [`embedded_values`].
pub fn check_values(redact: impl Fn(&[SecretValue], &str) -> String) {
    run_property(embedded_values(), |embedded| {
        redact(&embedded.values, &embedded.text)
    });
}

/// Runs a patterns redactor (`redact(patterns, text)`) over [`embedded_matches`].
pub fn check_patterns(redact: impl Fn(&[&str], &str) -> String) {
    run_property(embedded_matches(), |embedded| {
        redact(PROPERTY_PATTERNS, &embedded.text)
    });
}

/// Runs a heuristic redactor (`redact(text)`) over [`heuristic_tokens`].
pub fn check_heuristics(redact: impl Fn(&str) -> String) {
    run_property(heuristic_tokens(), |embedded| redact(&embedded.text));
}
