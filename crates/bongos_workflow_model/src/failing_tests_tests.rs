use serde_json::json;

use crate::failing_tests;
use crate::record::{FinishedNode, NodeKey, RunState};

fn finished(node: &str, try_number: u32, result: serde_json::Value) -> FinishedNode {
    FinishedNode {
        key: NodeKey::new(node, 1),
        try_number,
        result: Some(result),
        failure: None,
        cost_usd: 0.0,
        turns: None,
        elapsed_ms: 0,
        session_id: None,
        tokens: None,
        stop: Default::default(),
        had_start: true,
    }
}

#[test]
fn only_keys_whose_last_try_failed_are_collected() {
    let failed = json!({
        "verdict": "fail",
        "failing_tests": ["tests: t::a", "tests: t::b"],
        "failing_tests_more": 3,
    });
    let state = RunState {
        finished: vec![
            // Failed, then passed on retry: nothing.
            finished("retried", 1, failed.clone()),
            finished("retried", 2, json!({ "verdict": "pass" })),
            // Failed on its last try.
            finished("broken", 1, json!({ "verdict": "pass" })),
            finished("broken", 2, failed),
            // Another key naming the same test, and more left out.
            finished(
                "other",
                1,
                json!({
                    "verdict": "fail",
                    "failing_tests": ["tests: t::b", "tests: t::c"],
                    "failing_tests_more": 2,
                }),
            ),
            finished("clean", 1, json!({ "verdict": "pass" })),
        ],
        ..RunState::default()
    };
    assert_eq!(
        failing_tests::of(&state),
        ["tests: t::a", "tests: t::b", "tests: t::c", "and 5 more"]
    );
    assert!(failing_tests::of(&RunState::default()).is_empty());
}

fn finished_at(
    node: &str,
    branch: Vec<(String, u32)>,
    pass: u32,
    try_number: u32,
    result: serde_json::Value,
) -> FinishedNode {
    let mut done = finished(node, try_number, result);
    done.key = NodeKey {
        node: node.to_string(),
        branch,
        pass,
    };
    done
}

fn failed_with(test: &str) -> serde_json::Value {
    json!({ "verdict": "fail", "failing_tests": [test] })
}

#[test]
fn a_check_that_passed_in_a_later_pass_lists_nothing() {
    let state = RunState {
        finished: vec![
            finished_at("check", vec![], 1, 1, failed_with("tests: t::a")),
            finished_at("check", vec![], 2, 1, json!({ "verdict": "pass" })),
        ],
        ..RunState::default()
    };
    assert!(failing_tests::of(&state).is_empty());
}

#[test]
fn a_spread_branch_that_passed_in_a_later_pass_lists_nothing() {
    let branch = vec![("shard".to_string(), 0)];
    let state = RunState {
        finished: vec![
            finished_at("check", branch.clone(), 1, 1, failed_with("tests: t::a")),
            finished_at("check", branch, 2, 1, json!({ "verdict": "pass" })),
        ],
        ..RunState::default()
    };
    assert!(failing_tests::of(&state).is_empty());
}

#[test]
fn only_the_newest_pass_of_a_check_is_listed() {
    let state = RunState {
        finished: vec![
            finished_at("check", vec![], 1, 1, failed_with("tests: t::a")),
            finished_at("check", vec![], 2, 1, failed_with("tests: t::b")),
        ],
        ..RunState::default()
    };
    assert_eq!(failing_tests::of(&state), ["tests: t::b"]);
}

#[test]
fn a_check_that_failed_and_never_ran_again_is_still_listed() {
    let state = RunState {
        finished: vec![
            finished_at("check", vec![], 1, 1, failed_with("tests: t::a")),
            finished_at("other", vec![], 2, 1, json!({ "verdict": "pass" })),
        ],
        ..RunState::default()
    };
    assert_eq!(failing_tests::of(&state), ["tests: t::a"]);
}
