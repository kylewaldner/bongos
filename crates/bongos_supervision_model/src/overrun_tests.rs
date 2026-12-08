//! Tests of the overrun watcher over synthetic snapshots. Nothing here reads the system clock:
//! every time is an offset from `NOW`, and each pass is given its clock.

use crate::estimate::EstimateSource;
use crate::pass::{Inputs, Line, Thresholds, WatcherState, pass};
use crate::snapshot::*;
use crate::watchers::{Builtin, Target, To};

const NOW: Timestamp = 1_900_000_000_000;
const MIN: i64 = 60_000;
const RUN: &str = "r1234";

/// A debounce of nothing: the second sighting at the same time fires.
fn th() -> Thresholds {
    Thresholds {
        debounce_seconds: 0,
        repeat_minutes: 30,
        stall_enabled: false,
        ..Thresholds::default()
    }
}

/// Two passes at `NOW`, the first of which only sees the condition; the lines of the second.
fn fire(snap: &Snapshot, th: &Thresholds) -> Vec<Line> {
    let mut state = WatcherState::default();
    pass(
        Builtin::Overrun,
        snap,
        &mut state,
        th,
        &Inputs::default(),
        NOW,
    );
    pass(
        Builtin::Overrun,
        snap,
        &mut state,
        th,
        &Inputs::default(),
        NOW,
    )
}

fn keys(lines: &[Line]) -> Vec<&str> {
    lines.iter().map(|line| line.key.as_str()).collect()
}

/// A running node on its first try, which began `started_ago` minutes ago.
fn node(key: &str, started_ago: i64) -> Node {
    Node {
        key: key.into(),
        attempt: Some(1),
        try_started_at: Some(NOW - started_ago * MIN),
        ..Node::default()
    }
}

/// A running run that started `started_ago` minutes ago, with one running node and a passed
/// check, so the limit is the estimate plus margin (150 minutes) with no cold allowance.
fn run(started_ago: i64) -> Run {
    Run {
        id: RUN.into(),
        workflow: "ship".into(),
        lane: "build-1".into(),
        lifecycle: Lifecycle::Running,
        started_at: Some(NOW - started_ago * MIN),
        started_by: "lane".into(),
        checked: true,
        nodes: vec![node("n-12", started_ago)],
        ..Run::default()
    }
}

fn estimate(source: EstimateSource, started_ago: i64) -> EstimateEntry {
    EstimateEntry {
        run: RUN.into(),
        estimate: 100 * MIN,
        margin: 50 * MIN,
        source,
        at: NOW - started_ago * MIN,
    }
}

fn snapshot(run: Run, source: EstimateSource) -> Snapshot {
    let started = run.started_at.map_or(0, |at| (NOW - at) / MIN);
    Snapshot {
        at: NOW,
        live: true,
        estimates: vec![estimate(source, started)],
        runs: vec![run],
        ..Snapshot::default()
    }
}

fn history() -> EstimateSource {
    EstimateSource::History { n: 5 }
}

fn waiting(count: Option<u32>, bound: Option<u32>) -> Option<UncountedWait> {
    Some(UncountedWait {
        reason: "usage".into(),
        count,
        bound,
    })
}

#[test]
fn nothing_before_the_estimate_plus_margin_and_one_line_after_it() {
    let mut before = snapshot(run(149), history());
    before.runs[0].last_event_at = Some(NOW - MIN);
    assert!(fire(&before, &th()).is_empty());

    // The agent speaks, so silence does not also fire.
    let mut after = snapshot(run(151), history());
    after.runs[0].last_event_at = Some(NOW - MIN);
    let lines = fire(&after, &th());
    assert_eq!(keys(&lines), ["overrun:r1234:job"]);
    let line = &lines[0];
    assert_eq!(line.watcher, "overrun");
    assert_eq!(line.target, Target::Run(RUN.into()));
    assert_eq!(line.to, To::Healer);
    assert!(line.text.contains(RUN), "{}", line.text);
    assert!(line.text.contains("estimate 1 h 40 m"), "{}", line.text);
    assert!(line.text.contains("5 earlier jobs"), "{}", line.text);
}

#[test]
fn progress_moves_the_limit_but_never_past_the_cap() {
    // 151 minutes in, but a step landed 30 minutes ago: the limit is 120 minutes away.
    let mut moved = snapshot(run(151), history());
    moved.runs[0].progress_at = Some(NOW - 30 * MIN);
    assert!(fire(&moved, &th()).is_empty());

    // 310 minutes in, progress 10 minutes ago: progress + 150 is 140 minutes away, but the cap
    // (twice 150 minutes from the start) passed 10 minutes ago.
    let mut capped = snapshot(run(310), history());
    capped.runs[0].progress_at = Some(NOW - 10 * MIN);
    capped.runs[0].last_event_at = Some(NOW - MIN);
    assert_eq!(keys(&fire(&capped, &th())), ["overrun:r1234:job"]);

    // Just inside the cap the same progress keeps the run quiet.
    let mut inside = snapshot(run(290), history());
    inside.runs[0].progress_at = Some(NOW - 10 * MIN);
    assert!(fire(&inside, &th()).is_empty());
}

#[test]
fn agent_events_alone_do_not_extend_the_deadline() {
    let mut busy = snapshot(run(151), history());
    busy.runs[0].last_event_at = Some(NOW - MIN);
    assert_eq!(keys(&fire(&busy, &th())), ["overrun:r1234:job"]);
}

#[test]
fn before_a_check_passes_the_limit_is_the_cold_allowance_longer() {
    let mut cold = snapshot(run(155), history());
    cold.runs[0].checked = false;
    cold.runs[0].last_event_at = Some(NOW - MIN);
    assert!(fire(&cold, &th()).is_empty());

    cold.runs[0].started_at = Some(NOW - 161 * MIN);
    cold.estimates[0].at = NOW - 161 * MIN;
    let lines = fire(&cold, &th());
    assert_eq!(keys(&lines), ["overrun:r1234:job"]);
    assert!(lines[0].text.contains("until a check passes"));

    let mut warm = snapshot(run(155), history());
    warm.runs[0].last_event_at = Some(NOW - MIN);
    assert_eq!(keys(&fire(&warm, &th())), ["overrun:r1234:job"]);
}

#[test]
fn silence_past_the_bound_raises_one_line_and_an_event_prevents_it() {
    // No estimate to judge: only the silence test is left. 60 minutes with nothing.
    let silent = snapshot(run(60), EstimateSource::Fallback);
    let lines = fire(&silent, &th());
    assert_eq!(keys(&lines), ["overrun:r1234:n-12"]);
    assert!(lines[0].text.contains("watch.overrun_silence_minutes 45"));
    assert!(lines[0].text.contains("last agent event never"));

    // A subagent's event counts in `last_event_at`.
    let mut heard = silent.clone();
    heard.runs[0].last_event_at = Some(NOW - 5 * MIN);
    assert!(fire(&heard, &th()).is_empty());

    // Progress is as good as an event.
    let mut moved = silent;
    moved.runs[0].progress_at = Some(NOW - 5 * MIN);
    assert!(fire(&moved, &th()).is_empty());

    // 44 minutes is inside the bound.
    assert!(fire(&snapshot(run(44), EstimateSource::Fallback), &th()).is_empty());
}

#[test]
fn silence_names_the_try_that_began_longest_ago() {
    let mut two = snapshot(run(60), EstimateSource::Fallback);
    two.runs[0].nodes = vec![node("late", 50), node("early", 80)];
    assert_eq!(keys(&fire(&two, &th())), ["overrun:r1234:early"]);
}

#[test]
fn silence_is_not_judged_on_a_stale_snapshot_or_near_the_time_limit() {
    let mut stale = snapshot(run(60), EstimateSource::Fallback);
    stale.at = NOW - 16 * MIN;
    assert!(fire(&stale, &th()).is_empty());
    stale.at = NOW - 14 * MIN;
    assert_eq!(fire(&stale, &th()).len(), 1);

    let mut limited = snapshot(run(60), EstimateSource::Fallback);
    limited.runs[0].time_limit_at = Some(NOW + 20 * MIN);
    assert!(fire(&limited, &th()).is_empty());
    limited.runs[0].time_limit_at = Some(NOW + 31 * MIN);
    assert_eq!(fire(&limited, &th()).len(), 1);
}

#[test]
fn a_wait_past_its_bound_alerts_at_once_and_one_without_a_bound_never_does() {
    let with = |count, bound| {
        let mut snap = snapshot(run(10), history());
        snap.runs[0].nodes[0].uncounted_wait = waiting(count, bound);
        // A wait is not a running try: the node waits on usage.
        snap.runs[0].nodes[0].waiting = NodeWaiting::Wait;
        snap
    };
    let lines = fire(&with(Some(14), Some(12)), &th());
    assert_eq!(keys(&lines), ["overrun:r1234:n-12"]);
    assert!(lines[0].text.contains("14"), "{}", lines[0].text);
    assert!(lines[0].text.contains("12"), "{}", lines[0].text);
    assert_eq!(keys(&fire(&with(Some(14), Some(12)), &th())).len(), 1);
    assert!(fire(&with(Some(13), Some(12)), &th()).is_empty());
    assert!(fire(&with(Some(500), None), &th()).is_empty());
    assert!(fire(&with(None, Some(12)), &th()).is_empty());
}

#[test]
fn a_fallback_estimate_leaves_only_the_hard_tests() {
    let mut snap = snapshot(run(1000), EstimateSource::Fallback);
    snap.runs[0].last_event_at = Some(NOW - MIN);
    assert!(fire(&snap, &th()).is_empty());
    snap.runs[0].nodes[0].uncounted_wait = waiting(Some(5), Some(3));
    assert_eq!(keys(&fire(&snap, &th())), ["overrun:r1234:n-12"]);

    let mut none = snapshot(run(1000), history());
    none.estimates.clear();
    none.runs[0].last_event_at = Some(NOW - MIN);
    assert!(fire(&none, &th()).is_empty());
}

#[test]
fn a_stalled_run_is_left_to_the_stall_key() {
    let stalled_node = || Node {
        last_output_at: Some(NOW - 31 * MIN),
        ..node("n-12", 400)
    };
    let mut snap = snapshot(run(400), history());
    snap.runs[0].nodes = vec![stalled_node()];
    let on = Thresholds {
        stall_enabled: true,
        ..th()
    };
    assert!(fire(&snap, &on).is_empty());

    // With the stall watcher off the deadline and the silence speak.
    assert_eq!(
        keys(&fire(&snap, &th())),
        ["overrun:r1234:job", "overrun:r1234:n-12"]
    );

    // A node that is not silent in the stall watcher's sense leaves the run to overrun.
    snap.runs[0].nodes[0].last_output_at = Some(NOW - 5 * MIN);
    assert_eq!(fire(&snap, &on).len(), 2);
}

#[test]
fn a_dismissed_run_raises_no_deadline_line_but_a_hard_test_still_fires() {
    let mut snap = snapshot(run(400), history());
    snap.runs[0].overrun_dismissed = true;
    snap.runs[0].last_event_at = Some(NOW - MIN);
    assert!(fire(&snap, &th()).is_empty());
    snap.runs[0].nodes[0].uncounted_wait = waiting(Some(4), Some(2));
    assert_eq!(keys(&fire(&snap, &th())), ["overrun:r1234:n-12"]);
}

#[test]
fn runs_the_overrun_does_not_judge_are_left_out() {
    let healer = |run: &mut Run| run.started_by = "healer".into();
    let test_mode = |run: &mut Run| run.test_mode = true;
    let failed = |run: &mut Run| run.lifecycle = Lifecycle::Failed;
    let halted = |run: &mut Run| run.lifecycle = Lifecycle::Halted;
    let parked = |run: &mut Run| run.attention = Attention::Prerequisite;
    let cases: [&dyn Fn(&mut Run); 5] = [&healer, &test_mode, &failed, &halted, &parked];
    for case in cases {
        let mut snap = snapshot(run(400), history());
        case(&mut snap.runs[0]);
        snap.runs[0].nodes[0].uncounted_wait = waiting(Some(9), Some(2));
        assert!(fire(&snap, &th()).is_empty());
    }
    // A run waiting on a gate has no running try: no deadline and no silence.
    let mut gate = snapshot(run(400), history());
    gate.runs[0].nodes[0].waiting = NodeWaiting::Gate;
    assert!(fire(&gate, &th()).is_empty());
}

#[test]
fn a_holder_past_its_limit_raises_both_lines_each_naming_the_run() {
    let mut snap = snapshot(run(400), history());
    snap.runs[0].last_event_at = Some(NOW - MIN);
    snap.owners = vec![Owner {
        task: "t1".into(),
        lane: "build-1".into(),
        state: OwnerState::Halted,
        since: NOW - 300 * MIN,
    }];
    snap.area_waits = vec![AreaWait {
        task: "t2".into(),
        tag: "core".into(),
        with: "t1".into(),
        where_: "build-2".into(),
    }];
    let overrun = fire(&snap, &th());
    assert_eq!(keys(&overrun), ["overrun:r1234:job"]);

    let mut state = WatcherState::default();
    let th = th();
    let run_pass = |state: &mut WatcherState| {
        pass(
            Builtin::StuckHolder,
            &snap,
            state,
            &th,
            &Inputs::default(),
            NOW,
        )
    };
    run_pass(&mut state);
    let stuck = run_pass(&mut state);
    assert_eq!(stuck.len(), 1);
    assert_eq!(stuck[0].target, Target::Run(RUN.into()));
    assert_eq!(overrun[0].target, Target::Run(RUN.into()));
    assert!(overrun[0].text.contains(RUN));
}

#[test]
fn snapshots_without_the_run_fields_still_parse() {
    let text = r#"{"schema":"watch-snapshot 1","runs":[{"id":"r","nodes":[{"key":"n"}]}]}"#;
    let snap = Snapshot::from_json(text).expect("an older snapshot parses");
    assert_eq!(snap.runs[0].progress_at, None);
    assert!(!snap.runs[0].overrun_dismissed);
    assert_eq!(snap.runs[0].nodes[0].uncounted_wait, None);
}

/// The one entry of `snap` with `key`.
fn entry(snap: &Snapshot, key: &str) -> crate::overrun::OverrunEntry {
    crate::overrun::entries(snap, &th(), NOW)
        .into_iter()
        .find(|entry| entry.key == key)
        .unwrap_or_else(|| panic!("no entry {key}"))
}

#[test]
fn each_line_reads_back_with_its_test_cause_and_snapshot_values() {
    use crate::overrun::{OverrunTest, job_key, node_key, read_line};

    // A wait past its bound.
    let mut waits = run(10);
    waits.nodes[0].uncounted_wait = waiting(Some(4), Some(2));
    let snap = snapshot(waits, history());
    let line = entry(&snap, &node_key(RUN, "n-12"));
    let read = read_line(RUN, &line.key, &line.text).unwrap();
    assert_eq!(read.node.as_deref(), Some("n-12"));
    assert_eq!(
        read.test,
        OverrunTest::Wait {
            reason: "usage".into()
        }
    );
    assert_eq!(read.test.cause(), "wait: usage");
    assert!(read.test.is_hard());
    assert_eq!(read.values, ["usage taken 4 times"]);

    // Silence, with no estimate.
    let mut silent = run(60);
    silent.last_event_at = Some(NOW - 60 * MIN);
    let snap = snapshot(silent, EstimateSource::Fallback);
    let line = entry(&snap, &node_key(RUN, "n-12"));
    let read = read_line(RUN, &line.key, &line.text).unwrap();
    assert_eq!(read.test, OverrunTest::Silence);
    assert_eq!(read.test.cause(), "silence");
    assert_eq!(
        read.values,
        [
            "nothing for 1 h",
            "last agent event 1 h ago",
            "try started 1 h ago"
        ]
    );

    // The deadline: no node, never a hard test.
    let mut late = run(200);
    late.last_event_at = Some(NOW);
    let snap = snapshot(late, history());
    let line = entry(&snap, &job_key(RUN));
    let read = read_line(RUN, &line.key, &line.text).unwrap();
    assert_eq!(read.node, None);
    assert_eq!(read.test, OverrunTest::Deadline);
    assert!(!read.test.is_hard());
    assert_eq!(
        read.values,
        ["past its limit by 50 m", "started 3 h 20 m ago"]
    );

    // Another run's key is not this run's line.
    assert_eq!(read_line("r9", &line.key, &line.text), None);
}

#[test]
fn evidence_counts_only_when_it_quotes_a_snapshot_value() {
    use crate::overrun::quotes_values;
    let values = vec!["usage taken 4 times".to_string()];
    assert!(quotes_values(
        &["the log shows usage taken 4 times in a row".to_string()],
        &values
    ));
    assert!(!quotes_values(&["prompts/work.md".to_string()], &values));
    assert!(!quotes_values(&["anything".to_string()], &[]));
}

#[test]
fn an_alert_whose_run_succeeded_within_the_cap_scores_false() {
    use crate::overrun::{Score, ScoreInput, score};
    let started = NOW - 300 * MIN;
    let input = |ended: Option<(Timestamp, bool)>, progress: Vec<Timestamp>| ScoreInput {
        started_at: started,
        ended,
        length: Some(150 * MIN),
        extend_factor: 2,
        progress,
        silence_minutes: 45,
    };
    let steady: Vec<Timestamp> = (1..10).map(|n| started + n * 30 * MIN).collect();

    // Succeeded within 2 times L, progress never older than 45 minutes: a false alert.
    assert_eq!(
        score(&input(Some((started + 290 * MIN, true)), steady.clone())),
        Score::False
    );
    // Still running: open.
    assert_eq!(score(&input(None, steady.clone())), Score::Open);
    // Failed: the alert was right.
    assert_eq!(
        score(&input(Some((started + 290 * MIN, false)), steady.clone())),
        Score::True
    );
    // Succeeded, but past the cap.
    assert_eq!(
        score(&input(Some((started + 301 * MIN, true)), steady.clone())),
        Score::True
    );
    // Succeeded within the cap, but progress aged past the silence bound once.
    assert_eq!(
        score(&input(
            Some((started + 290 * MIN, true)),
            vec![started + 30 * MIN, started + 200 * MIN, started + 240 * MIN]
        )),
        Score::True
    );
    // No estimate: nothing shows the alert was false.
    let mut no_estimate = input(Some((started + 100 * MIN, true)), steady);
    no_estimate.length = None;
    assert_eq!(score(&no_estimate), Score::True);
}

/// A hard test with healing and stops on, no row and no stop in the interval.
fn stop_facts(test: &crate::overrun::OverrunTest) -> crate::overrun::StopFacts<'_> {
    crate::overrun::StopFacts {
        test,
        healing_on: true,
        cancel_on: true,
        row: None,
        row_done: false,
        progress_at: None,
        last_stop_at: None,
        interval_ms: MIN,
        now: NOW,
    }
}

#[test]
fn the_stop_rules_decide_from_the_test_the_switches_the_row_and_the_interval() {
    use crate::heal::OverrunStop;
    use crate::overrun::{OverrunTest, StopFacts, StopPlan, plan_stop};
    let wait = OverrunTest::Wait {
        reason: "usage".into(),
    };
    const DEADLINE: OverrunTest = OverrunTest::Deadline;
    assert_eq!(
        plan_stop(&stop_facts(&wait)),
        StopPlan::Stop { uncounted: true }
    );
    assert_eq!(plan_stop(&stop_facts(&DEADLINE)), StopPlan::NotHard);
    assert_eq!(
        plan_stop(&StopFacts {
            cancel_on: false,
            ..stop_facts(&wait)
        }),
        StopPlan::Off
    );
    assert_eq!(
        plan_stop(&StopFacts {
            healing_on: false,
            ..stop_facts(&wait)
        }),
        StopPlan::Off
    );
    assert_eq!(
        plan_stop(&StopFacts {
            last_stop_at: Some(NOW - MIN / 2),
            ..stop_facts(&wait)
        }),
        StopPlan::Interval
    );
    let row = OverrunStop {
        cause: wait.cause(),
        run: RUN.into(),
        at: NOW - 10 * MIN,
        uncounted_used: true,
    };
    // The same cause, carried out, no progress since: the person.
    assert!(matches!(
        plan_stop(&StopFacts {
            row: Some(&row),
            row_done: true,
            ..stop_facts(&wait)
        }),
        StopPlan::Person(_)
    ));
    // Not carried out (a crash after the row): stopped, but counted.
    assert_eq!(
        plan_stop(&StopFacts {
            row: Some(&row),
            ..stop_facts(&wait)
        }),
        StopPlan::Stop { uncounted: false }
    );
    // Progress newer than the row: uncounted again.
    assert_eq!(
        plan_stop(&StopFacts {
            row: Some(&row),
            row_done: true,
            progress_at: Some(NOW - 5 * MIN),
            ..stop_facts(&wait)
        }),
        StopPlan::Stop { uncounted: true }
    );
    // Progress older than the row clears nothing.
    assert!(matches!(
        plan_stop(&StopFacts {
            row: Some(&row),
            row_done: true,
            progress_at: Some(NOW - 20 * MIN),
            ..stop_facts(&wait)
        }),
        StopPlan::Person(_)
    ));
}

#[test]
fn explain_says_which_test_fires_or_why_none_does() {
    use crate::overrun::explain;
    let mut waits = run(10);
    waits.nodes[0].uncounted_wait = waiting(Some(4), Some(2));
    let text = explain(&snapshot(waits, history()), RUN, &th(), NOW);
    assert!(
        text.contains("estimate: 1 h 40 m plus margin 50 m from 5 earlier jobs"),
        "{text}"
    );
    assert!(
        text.contains("uncounted waits: n-12: usage taken 4 times, bound 2"),
        "{text}"
    );
    assert!(
        text.contains("fires: run r1234 node n-12 overran by wait"),
        "{text}"
    );

    let quiet = explain(
        &snapshot(run(10), EstimateSource::Fallback),
        RUN,
        &th(),
        NOW,
    );
    assert!(quiet.contains("no deadline"), "{quiet}");
    assert!(quiet.contains("fires: nothing"), "{quiet}");
    assert!(
        explain(&snapshot(run(10), history()), "r9", &th(), NOW)
            .contains("not in the watch snapshot")
    );
}
