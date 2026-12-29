use std::collections::BTreeSet;

use crate::cases::{CASES, Kind};
use crate::check::{assert_hidden, check_heuristics, check_patterns, check_values, run_table};

#[test]
fn the_case_table_is_well_formed() {
    let mut names = BTreeSet::new();
    for case in CASES {
        let name = case.name;
        assert!(names.insert(name), "case {name} is named twice");
        assert!(
            !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                && !name.starts_with('-')
                && !name.ends_with('-')
                && !name.contains("--"),
            "case {name} is not kebab-case"
        );
        assert!(
            !case.hidden.is_empty() || !case.kept.is_empty(),
            "case {name} checks nothing"
        );
        // An empty string would always survive; a hidden string the text does not hold
        // checks nothing.
        for (i, hidden) in case.hidden.iter().enumerate() {
            assert!(
                !hidden.is_empty() && case.text.contains(hidden),
                "case {name}: hidden string #{i} is not in its text"
            );
        }
        assert!(case.kept.iter().all(|kept| !kept.is_empty()), "case {name}");
        match case.kind {
            Kind::Values => assert!(case.patterns.is_empty(), "case {name}"),
            Kind::Patterns => assert!(case.values.is_empty(), "case {name}"),
            Kind::Heuristics => {
                assert!(
                    case.values.is_empty() && case.patterns.is_empty(),
                    "case {name}"
                )
            }
        }
        if case.kind != Kind::Heuristics {
            // Ordinary text the redactor is given stays as written.
            for (i, kept) in case.kept.iter().enumerate() {
                assert!(
                    case.text.contains(kept),
                    "case {name}: kept string #{i} is not in its text"
                );
            }
            if case.values.is_empty() && case.patterns.is_empty() {
                assert!(
                    case.hidden.is_empty(),
                    "case {name} hides with nothing given"
                );
            }
        }
    }
    for kind in [Kind::Values, Kind::Patterns, Kind::Heuristics] {
        assert!(CASES.iter().any(|case| case.kind == kind), "{kind:?}");
    }
}

#[test]
fn the_harness_names_the_case_and_index_never_the_value() {
    let case = CASES
        .iter()
        .find(|case| case.name == "scrub-plan-tokens")
        .unwrap();
    let survived = std::panic::catch_unwind(|| assert_hidden(case, case.text)).unwrap_err();
    let message = survived.downcast_ref::<String>().unwrap();
    assert_eq!(message, "case scrub-plan-tokens: hidden string #0 survived");
    let missing = std::panic::catch_unwind(|| assert_hidden(case, "")).unwrap_err();
    let message = missing.downcast_ref::<String>().unwrap();
    assert_eq!(message, "case scrub-plan-tokens: kept string #0 is missing");
    // A redactor that changes the text of a case with nothing to hide fails.
    let changed = std::panic::catch_unwind(|| run_table(Kind::Values, |_| String::new()));
    assert!(changed.is_err());
    // A redactor that hides nothing fails every property, naming only the index.
    let failures = [
        std::panic::catch_unwind(|| check_values(|_, text| text.to_string())),
        std::panic::catch_unwind(|| check_patterns(|_, text| text.to_string())),
        std::panic::catch_unwind(|| check_heuristics(str::to_string)),
    ];
    for failure in failures {
        let failure = failure.unwrap_err();
        let message = failure.downcast_ref::<String>().unwrap();
        assert!(
            message.starts_with("property failed: hidden string #"),
            "{message}"
        );
    }
}
