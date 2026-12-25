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
            finished("broken", 2, failed.clone()),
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
