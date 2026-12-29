use std::borrow::Cow;

use crate::cases::{CASES, Kind};
use crate::check::{assert_hidden, check_heuristics};
use crate::{Redactor, SecretValue};

fn heuristic() -> Redactor {
    Redactor::default()
        .with_marker("[hidden]")
        .with_heuristics()
}

#[test]
fn heuristics_run_assignments_before_tokens() {
    // Tokens first would hide `Bearer a` and leave an unclosed quote that eats ` x`.
    let out = heuristic().redact_str("TOKEN=\"p Bearer q\" x");
    assert_eq!(out, "TOKEN=[hidden] x");
}

#[test]
fn heuristics_run_after_values() {
    let redactor = Redactor::new([SecretValue::new("hunter2")])
        .with_marker("[hidden]")
        .with_heuristics();
    let out = redactor.redact_str("pw hunter2 and API_KEY=zzz and ghp_abc");
    assert_eq!(out, "pw [hidden] and API_KEY=[hidden] and [hidden]");
}

#[test]
fn heuristics_pass_the_shared_table() {
    // The rows about invisible and control characters belong to the notification's character
    // stripping, which runs before the heuristics; the rest are the heuristics' own.
    let own = |name: &str| {
        !["invisible", "ignorables", "control"]
            .iter()
            .any(|k| name.contains(k))
    };
    let mut ran = 0;
    for case in CASES
        .iter()
        .filter(|case| case.kind == Kind::Heuristics && own(case.name))
    {
        assert_hidden(case, &heuristic().redact_str(case.text));
        ran += 1;
    }
    assert!(ran > 20);
    check_heuristics(|text| heuristic().redact_str(text).into_owned());
}

#[test]
fn heuristics_borrow_only_text_they_leave_alone() {
    let redactor = heuristic();
    assert!(matches!(
        redactor.redact_str("build finished ok"),
        Cow::Borrowed(_)
    ));
    assert!(matches!(
        redactor.redact_str("build\tfinished ok"),
        Cow::Owned(_)
    ));
    assert_eq!(
        redactor.redact_str("build\tfinished ok"),
        "build finished ok"
    );
}
