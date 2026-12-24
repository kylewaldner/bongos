//! The line of the flaky tests the checks nodes cleared, in the summary of a run. The summary is
//! built from fixed data: no clock, process or disk is read.

use bongos_workflow_model::Layer;
use serde_json::json;

use crate::summary::Summary;

fn summary() -> Summary {
    Summary {
        workflow: "ship".to_string(),
        layer: Layer::Profile,
        description: None,
        start: "verify".to_string(),
        nodes: Vec::new(),
        ends: Vec::new(),
        inputs: Vec::new(),
        notes: Vec::new(),
        choices: Vec::new(),
    }
}

#[test]
fn the_summary_lists_the_two_tests_cleared_across_two_branches_on_one_line() {
    let first = json!({
        "verdict": "pass",
        "summary": "1 of 1 checks passed",
        "cleared": ["suite: billing::retry (shard-1)"],
    });
    let second = json!({
        "verdict": "pass",
        "summary": "1 of 1 checks passed",
        "cleared": ["shard: billing::retry (shard-2)"],
    });
    // A branch that cleared nothing has no list.
    let none = json!({ "verdict": "pass", "summary": "1 of 1 checks passed" });

    let text = summary()
        .with_cleared_flakes([&first, &none, &second])
        .text();

    let lines: Vec<&str> = text
        .lines()
        .filter(|line| line.starts_with("flaky tests cleared"))
        .collect();
    assert_eq!(
        lines,
        [
            "flaky tests cleared: 2 (suite: billing::retry (shard-1); shard: billing::retry (shard-2))"
        ]
    );
}

#[test]
fn a_test_cleared_in_two_branches_counts_once() {
    let output = json!({ "cleared": ["suite: billing::retry (shard-1)"] });

    let summary = summary().with_cleared_flakes([&output, &output]);

    assert_eq!(
        summary.notes,
        ["flaky tests cleared: 1 (suite: billing::retry (shard-1))"]
    );
}

#[test]
fn the_summary_has_no_such_line_when_nothing_was_cleared() {
    let passed = json!({ "verdict": "pass", "summary": "1 of 1 checks passed" });
    let empty = json!({ "verdict": "pass", "cleared": [] });

    let text = summary().with_cleared_flakes([&passed, &empty]).text();

    assert!(!text.contains("flaky"), "{text}");
    assert!(summary().with_cleared_flakes([]).notes.is_empty());
}
