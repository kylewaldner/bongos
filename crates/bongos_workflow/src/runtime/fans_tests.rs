use bongos_workflow_model::Event;
use bongos_workflow_model::FailureReason;
use bongos_workflow_model::record::{EndState, Lifecycle};
use tempfile::TempDir;

use crate::runtime::fake::FakeRunner;
use crate::runtime::{Runtime, RuntimeError};
use crate::runtime_tests::{FAN, cap_events, capped, key, lifecycle, run_id, runtime, spec};

#[test]
fn a_merge_conflict_fails_the_join_and_starts_nothing_after() {
    let temp = TempDir::new().unwrap();
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    runner.merge_conflicts = true;
    let mut runtime = runtime(runner);
    runtime.add(spec(temp.path(), 1, FAN)).unwrap();
    for _ in 0..5 {
        runtime.tick();
    }

    let state = runtime.state(&run_id(1)).unwrap();
    let (end, failure) = state.ended.clone().unwrap();
    assert_eq!(end, EndState::Failed);
    let failure = failure.unwrap();
    assert_eq!(failure.reason, FailureReason::MergeConflict);
    assert_eq!(failure.node, Some(key("gather")));
    // The first conflict stopped the step: no other merge was tried and the join never ran.
    let runner = runtime.runner();
    assert_eq!(runner.merges.len(), 1);
    let started: Vec<&str> = runner
        .started
        .iter()
        .map(|(_, key)| key.node.as_str())
        .collect();
    assert_eq!(started, vec!["split", "a", "b", "c"]);
    // The conflict is recorded as a failed try of the join's key, with no process.
    let finish = state.last_finish(&key("gather")).unwrap();
    assert_eq!(
        finish.failure.as_ref().unwrap().reason,
        FailureReason::MergeConflict
    );
    assert!(finish.had_start);
    assert!(state.running.is_empty());
}

#[test]
fn a_merge_conflict_keeps_the_branches_merged_before_it() {
    let temp = TempDir::new().unwrap();
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    runner.merge_conflicts = true;
    runner.clean_merges = 1;
    let mut runtime = runtime(runner);
    runtime.add(spec(temp.path(), 1, FAN)).unwrap();
    for _ in 0..5 {
        runtime.tick();
    }

    let state = runtime.state(&run_id(1)).unwrap();
    let (end, failure) = state.ended.unwrap();
    assert_eq!(end, EndState::Failed);
    assert_eq!(failure.unwrap().reason, FailureReason::MergeConflict);
    // The first branch was merged into the run branch before the second conflicted, and the log
    // says so; the conflict stopped the third merge.
    let merged: Vec<_> = runtime
        .events(&run_id(1))
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            Event::BranchMerged { join, branch, .. } => Some((join.clone(), branch.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].0, "gather");
    assert_eq!(runtime.runner().merges.len(), 2);
    assert_eq!(merged[0].1, runtime.runner().merges[0].2);
}

/// A fan run with `a`, `b` and `c` all in flight, under `cap`.
fn fan_in_flight(temp: &TempDir, cap: Option<f64>, runner: FakeRunner) -> Runtime<FakeRunner> {
    let mut runtime = Runtime::new(capped(cap), runner);
    runtime.add(spec(temp.path(), 1, FAN)).unwrap();
    runtime.tick();
    runtime.runner_mut().release_all();
    runtime.tick();
    assert_eq!(runtime.runner().in_flight().len(), 3);
    runtime
}

#[test]
fn a_run_crossing_the_cost_cap_halts_naming_the_node_and_stops_its_sibling() {
    let temp = TempDir::new().unwrap();
    let mut runner = FakeRunner::new();
    runner.cost("split", 0.25).cost("a", 1.5);
    let mut runtime = fan_in_flight(&temp, Some(1.0), runner);
    // The branches started with what the cap leaves after the split.
    assert_eq!(runtime.runner().budgets[1..], [Some(0.75); 3]);

    runtime.runner_mut().release_node(&run_id(1), "a");
    runtime.tick();
    let state = runtime.state(&run_id(1)).unwrap();
    assert_eq!(lifecycle(&runtime, 1), Lifecycle::Halted);
    let reached = state.cap_reached.clone().unwrap();
    assert_eq!(reached.key.node, "a");
    assert_eq!(reached.reason(), "cost cap of $1.00 reached at node a");
    assert_eq!(reached.cost_usd, 1.75);
    // The siblings were stopped, and stay recorded as running for a resume.
    assert!(runtime.runner().in_flight().is_empty());
    assert_eq!(runtime.runner().stopped.len(), 2);
    assert_eq!(state.running.len(), 2);
    assert!(runtime.in_flight(&run_id(1)).is_empty());
    assert!(!runtime.tick());
}

#[test]
fn resume_is_refused_over_the_cap_until_it_is_raised_then_the_run_finishes() {
    let temp = TempDir::new().unwrap();
    let mut runner = FakeRunner::new();
    runner.cost("a", 1.5);
    let mut runtime = fan_in_flight(&temp, Some(1.0), runner);
    runtime.runner_mut().release_node(&run_id(1), "a");
    runtime.tick();

    let refused = runtime.resume(&run_id(1)).unwrap_err();
    assert_eq!(
        refused,
        RuntimeError::OverCap {
            run: run_id(1),
            cost: 1.5
        }
    );
    assert_eq!(
        refused.to_string(),
        format!(
            "run {} is over its cost cap: raise workflows.run_max_cost_usd above $1.50 first",
            run_id(1)
        )
    );
    assert_eq!(lifecycle(&runtime, 1), Lifecycle::Halted);

    // Raising it to exactly the cost is still over it.
    runtime.set_limits(capped(Some(1.5)));
    assert!(runtime.resume(&run_id(1)).is_err());

    runtime.set_limits(capped(Some(5.0)));
    let keys = runtime.resume(&run_id(1)).unwrap();
    assert_eq!(keys.len(), 2);
    assert_eq!(runtime.state(&run_id(1)).unwrap().cap_reached, None);
    runtime.runner_mut().auto_finish = true;
    for _ in 0..10 {
        runtime.tick();
    }
    assert_eq!(
        lifecycle(&runtime, 1),
        Lifecycle::Ended(EndState::Succeeded)
    );
}

#[test]
fn two_tries_finishing_in_one_tick_halt_the_run_once() {
    let temp = TempDir::new().unwrap();
    let mut runner = FakeRunner::new();
    runner.cost("a", 0.75).cost("b", 0.75);
    let mut runtime = fan_in_flight(&temp, Some(1.0), runner);
    runtime.runner_mut().release_node(&run_id(1), "a");
    runtime.runner_mut().release_node(&run_id(1), "b");
    runtime.tick();
    let events = cap_events(&runtime);
    assert_eq!(events.len(), 2);
    assert!(matches!(&events[0], Event::CapReached { key, cost_usd, .. }
        if key.node == "b" && *cost_usd == 1.5));
    assert_eq!(events[1], Event::Halted);
    runtime.tick();
    assert_eq!(cap_events(&runtime).len(), 2);
}

#[test]
fn rerun_is_refused_over_the_cap() {
    let temp = TempDir::new().unwrap();
    let mut runner = FakeRunner::new();
    runner.cost("a", 1.5);
    let mut runtime = fan_in_flight(&temp, Some(1.0), runner);
    runtime.runner_mut().release_node(&run_id(1), "a");
    runtime.tick();
    let key = runtime.state(&run_id(1)).unwrap().finished[0].key.clone();
    assert_eq!(
        runtime.rerun(&run_id(1), key).unwrap_err(),
        RuntimeError::OverCap {
            run: run_id(1),
            cost: 1.5
        }
    );
}
