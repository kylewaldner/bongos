use bongos_checks_model::flaky::{FlakyOutcome, TestOutcome, TestVerdict};

use crate::output_view::view_text;
use crate::test_support::record;

fn test(key: &str, verdict: TestVerdict) -> TestOutcome {
    TestOutcome {
        check: "tests".into(),
        key: key.into(),
        signature: "sig".into(),
        verdict,
    }
}

#[test]
fn the_evidence_view_lists_every_flaky_outcome_with_its_rerun_records() {
    let mut rec = record("t1", "tree1", "tests", "1");
    rec.flaky = Some(FlakyOutcome {
        pin_commit: "c1".into(),
        tests: vec![
            test(
                "t::a",
                TestVerdict::Known {
                    reruns: vec!["r1".into(), "r2".into()],
                },
            ),
            test(
                "t::b",
                TestVerdict::FirstTime {
                    tip: vec!["r3".into()],
                    base: vec!["r4".into()],
                },
            ),
            test("t::c", TestVerdict::Regression { rerun: "r5".into() }),
        ],
        skipped: None,
    });
    let text = view_text(&rec, Some("log\n"));
    let block = text.split("Flaky tests").nth(1).expect("a flaky block");
    assert!(block.starts_with(" (3)\n"), "{text}");
    assert!(
        block.contains("t::a: known, rerun and passed: r1, r2"),
        "{text}"
    );
    assert!(
        block.contains("t::b: first time: tip r3, base r4"),
        "{text}"
    );
    assert!(
        block.contains("t::c: regression, rerun r5 failed"),
        "{text}"
    );
}

#[test]
fn a_record_with_no_flaky_outcome_has_no_flaky_block() {
    let rec = record("t1", "tree1", "tests", "1");
    assert!(!view_text(&rec, Some("log\n")).contains("Flaky"));
}
