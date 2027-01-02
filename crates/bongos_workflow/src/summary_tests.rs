//! The line of the flaky tests the checks nodes cleared, in the summary of a run. The summary is
//! built from fixed data: no clock, process or disk is read.

use bongos_workflow_model::Layer;
use serde_json::json;

use crate::present::summary::Summary;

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

/// A spread checks node with two branches: the run view shows one line from the branches' last
/// finishes, and a program node's `cleared` field is not read.
#[test]
fn the_run_view_shows_the_tests_the_checks_branches_cleared() {
    use bongos_workflow_model::record::{FinishedNode, NodeKey, RunState, StopOptions};

    let definition = bongos_workflow_model::parse(
        r#"
schema = 1
name = "shards"
start = "split"

[nodes.split]
kind = "program"
run = "true"
output = { items = { type = "list", of = "text" } }
routes = [{ fan_out = { over = "items", to = "suite" } }]

[nodes.suite]
kind = "program"
use = "checks"
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#,
    )
    .unwrap();
    let finish = |key: NodeKey, try_number: u32, result: serde_json::Value| FinishedNode {
        key,
        try_number,
        result: Some(result),
        failure: None,
        cost_usd: 0.0,
        turns: None,
        elapsed_ms: 0,
        session_id: None,
        tokens: None,
        stop: StopOptions::default(),
        had_start: true,
    };
    let first = NodeKey::new("suite", 1).in_branch("split", 0);
    let second = NodeKey::new("suite", 1).in_branch("split", 1);
    let state = RunState {
        finished: vec![
            finish(
                NodeKey::new("split", 1),
                1,
                json!({ "items": ["a", "b"], "cleared": ["not: a checks node"] }),
            ),
            finish(first.clone(), 1, json!({ "verdict": "fail" })),
            finish(
                first,
                2,
                json!({ "verdict": "pass", "cleared": ["suite: billing::retry (shard-1)"] }),
            ),
            finish(
                second,
                1,
                json!({ "verdict": "pass", "cleared": ["suite: ledger::sum (shard-2)"] }),
            ),
        ],
        ..RunState::default()
    };

    assert_eq!(
        crate::present::run_view::cleared_flakes(&definition, &state).as_deref(),
        Some(
            "flaky tests cleared: 2 (suite: billing::retry (shard-1); suite: ledger::sum (shard-2))"
        )
    );
    assert_eq!(
        crate::present::run_view::cleared_flakes(&definition, &RunState::default()),
        None
    );
}
