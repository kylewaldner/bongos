//! The ledger's first-try pass rate and mean cost per tier and step kind, on synthetic rows.

use bongos_workflow_model::StepKind;
use serde_json::json;

use crate::history::try_stats;
use crate::ledger::{JobRow, StepRow};

fn job(run: &str, workflow: &str) -> JobRow {
    serde_json::from_value(json!({
        "run": run,
        "workflow": workflow,
        "subject": "project:p",
        "started": "2026-12-01T10:00:00Z",
        "outcome": "succeeded",
    }))
    .unwrap()
}

fn step(
    run: &str,
    node: &str,
    try_number: u32,
    tier: Option<&str>,
    outcome: &str,
    cost: f64,
) -> StepRow {
    let mut row = json!({
        "run": run,
        "key": format!("{node}#1"),
        "try": try_number,
        "node": node,
        "kind": "agent",
        "cost_usd": cost,
        "outcome": outcome,
    });
    if let Some(tier) = tier {
        row["tier"] = json!(tier);
    }
    serde_json::from_value(row).unwrap()
}

fn nodes() -> Vec<(String, StepKind)> {
    vec![
        ("write".to_string(), StepKind::EditCode),
        ("fix".to_string(), StepKind::EditCode),
        ("look".to_string(), StepKind::Review),
    ]
}

// The history counts only first tries that passed or failed (a retry is not a first try, a wait is
// no verdict), per tier and the step kind of the workflow's nodes; the cost is the mean of every
// agent try. Steps that are no agent, have no tier or belong to another workflow are left out.
#[test]
fn history_is_the_first_try_pass_rate_and_mean_cost_per_tier_and_step_kind() {
    let jobs = [job("r1", "ship"), job("r2", "ship"), job("r3", "other")];
    let mut program = step("r1", "write", 1, Some("light"), "failed", 9.0);
    program.kind = crate::ledger::StepKind::Program;
    let steps = [
        step("r1", "write", 1, Some("light"), "succeeded", 1.0),
        step("r2", "write", 1, Some("light"), "failed", 3.0),
        // The retry of a failed first try: a try, but no first try.
        step("r2", "write", 2, Some("light"), "succeeded", 2.0),
        // Another node of the same step kind folds into the same figure.
        step("r1", "fix", 1, Some("light"), "succeeded", 2.0),
        step("r1", "write", 1, Some("heavy"), "succeeded", 10.0),
        // A first try that waited is no verdict.
        step("r2", "look", 1, Some("light"), "waiting", 0.5),
        step("r1", "look", 1, Some("light"), "succeeded", 0.5),
        program,
        step("r1", "write", 1, None, "failed", 4.0),
        step("r3", "write", 1, Some("light"), "failed", 7.0),
        step("r9", "write", 1, Some("light"), "failed", 7.0),
    ];
    let history = try_stats(&jobs, &steps).history("ship", &nodes());

    // light, edit_code: first tries 3 (write r1 ok, write r2 failed, fix r1 ok), 2 passed.
    let rate = history.pass_rate("light", "edit_code").unwrap();
    assert!((rate - 2.0 / 3.0).abs() < 1e-9, "{rate}");
    // light, edit_code: four tries cost 1 + 3 + 2 + 2.
    let cost = history.mean_cost("light", "edit_code").unwrap();
    assert!((cost - 2.0).abs() < 1e-9, "{cost}");
    assert_eq!(history.pass_rate("heavy", "edit_code"), Some(1.0));
    assert_eq!(history.mean_cost("heavy", "edit_code"), Some(10.0));
    // Only the review that did not wait counts as a first try; both cost something.
    assert_eq!(history.pass_rate("light", "review"), Some(1.0));
    assert_eq!(history.mean_cost("light", "review"), Some(0.5));
    // No tries of this tier and kind.
    assert_eq!(history.pass_rate("heavy", "review"), None);
    assert_eq!(history.pass_rate("light", "triage"), None);
}

#[test]
fn history_of_a_workflow_with_no_tries_is_empty() {
    let stats = try_stats(&[job("r1", "ship")], &[]);
    assert!(stats.is_empty());
    assert_eq!(stats.history("ship", &nodes()), Default::default());
}
