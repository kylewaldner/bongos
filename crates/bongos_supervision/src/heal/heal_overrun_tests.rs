//! Overrun lines in the heal coordinator: the stop rules, the record, the evidence rule of the
//! triage, the restart on a landed fix, the dismissal and `heal: now`. Fake seams, the fake
//! state store and an injected clock; the heal run is driven by the scripted runner.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bongos_project_repo::LandingEvent;
use bongos_supervision_model::estimate::{
    DISMISSED_PREFIX, EstimateSource, HistoryJob, counts, dismissed_key, dismissed_runs,
};
use bongos_supervision_model::heal::{HealLogRow, LOG_PREFIX, OverrunStop, Trigger, overrun_key};
use bongos_supervision_model::overrun::{self, job_key, node_key};
use bongos_supervision_model::pass::Thresholds;
use bongos_supervision_model::router::AlertRow;
use bongos_supervision_model::snapshot::{
    EstimateEntry, Lifecycle, Node, Run, Snapshot, Timestamp, UncountedWait,
};
use bongos_supervision_model::watchers::To;
use bongos_workflow::RunStatus;
use bongos_workflow_model::{FailureClass, FailureReason, NodeKey, StopOptions, same_failure_key};

use crate::heal::heal_coordinator::Outcome;
use crate::heal::heal_coordinator_tests::{Fixture, INTERVAL_MS, NOW, PROJECT, alert, facts};
use crate::heal::heal_hub::HealHub;
use crate::heal::heal_landing::HealEnd;
use crate::heal::heal_landing_tests::{HEAL_RUN, ended, event, shipping, told};
use crate::heal::heal_rerun::RerunCommit;
use crate::heal::heal_rerun_tests::{LANDED, LANE, job_commit, lane_record, reruns};
use crate::heal::heal_seams::RunFacts;
use crate::heal::heal_starter::pass_limits;
use crate::heal::heal_store::{HEAL_NAMESPACE, HealStore, json_of};
use crate::heal::heal_triage::TriageOutcome;
use crate::router::router_seams::HealAlertSink;
use crate::router::router_store::SUPERVISION_NAMESPACE;

const MIN: i64 = 60_000;
const NODE: &str = "work#1";
const WAIT_VALUE: &str = "build taken 4 times";

fn wait_text(run: &str, node: &str) -> String {
    format!(
        "run {run} node {node} overran by wait: {WAIT_VALUE}; limit bound 2 plus \
         watch.overrun_wait_extra 2 (the wait states the bound)"
    )
}

fn silence_text(run: &str, node: &str) -> String {
    format!(
        "run {run} node {node} overran by silence: nothing for 50 m; limit \
         watch.overrun_silence_minutes 45; last agent event 50 m ago, last progress never, try \
         started 1 h ago"
    )
}

fn deadline_text(run: &str) -> String {
    format!(
        "run {run} is past its limit by 10 m: started 3 h ago, last progress none, checked \
         false; limit is estimate 1 h plus margin 30 m from 5 earlier jobs, counted from the last \
         progress and capped at 2 times that from the start"
    )
}

fn line(seq: u64, run: &str, key: String, text: String) -> AlertRow {
    let mut row = alert(seq, overrun::WATCHER, &key, run, To::Healer);
    row.line.text = text;
    row
}

fn wait_line(seq: u64, run: &str) -> AlertRow {
    line(seq, run, node_key(run, NODE), wait_text(run, NODE))
}

fn silence_line(seq: u64, run: &str, node: &str) -> AlertRow {
    line(seq, run, node_key(run, node), silence_text(run, node))
}

fn deadline_line(seq: u64, run: &str) -> AlertRow {
    line(seq, run, job_key(run), deadline_text(run))
}

/// A live run of `workflow` working on task `t-<run>`.
fn live(workflow: &str, job: &str, run: &str) -> RunFacts {
    RunFacts {
        task: Some(format!("t-{run}")),
        status: Some(RunStatus::Running),
        ..facts(workflow, job)
    }
}

/// A fixture with `heal.overrun_cancel` on and live run `r1` of `build`.
fn cancelling() -> Fixture {
    let fixture = Fixture::new();
    *fixture.bounds.overrun_cancel.lock().unwrap() = true;
    fixture.run("r1", live("build", "job1", "r1"));
    fixture
}

fn at(fixture: &Fixture, time: Timestamp) {
    *fixture.now.lock().unwrap() = time;
}

fn stops(fixture: &Fixture) -> Vec<(String, String, StopOptions, bool)> {
    fixture.overrun_stops.calls.lock().unwrap().clone()
}

fn log(fixture: &Fixture) -> Vec<HealLogRow> {
    let mut rows: Vec<(u64, HealLogRow)> = fixture
        .store
        .scan(HEAL_NAMESPACE, LOG_PREFIX)
        .unwrap()
        .into_iter()
        .map(|(key, value)| {
            (
                key.rsplit('/').next().unwrap().parse().unwrap(),
                HealLogRow::from_json(json_of(&value).unwrap()).unwrap(),
            )
        })
        .collect();
    rows.sort_by_key(|(n, _)| *n);
    rows.into_iter().map(|(_, row)| row).collect()
}

fn actions(fixture: &Fixture) -> Vec<String> {
    log(fixture).into_iter().map(|row| row.action).collect()
}

fn stop_row(fixture: &Fixture, id: &str) -> Option<OverrunStop> {
    OverrunStop::from_json(&fixture.store.json(HEAL_NAMESPACE, &overrun_key(id))?).ok()
}

const UNCOUNTED: StopOptions = StopOptions {
    uncounted: true,
    hold_retry: false,
};
const COUNTED: StopOptions = StopOptions {
    uncounted: false,
    hold_retry: false,
};

#[test]
fn a_wait_overrun_with_overrun_cancel_on_stops_the_try_once_uncounted() {
    let fixture = cancelling();

    let outcome = fixture.offer(&wait_line(1, "r1"));

    // The line is still a healer trigger: the heal starts and counts once.
    let heal_id = fixture.started(outcome);
    let heal = fixture.coordinator.active_heal("build").unwrap().unwrap();
    assert_eq!(heal.heal_id, heal_id);
    assert_eq!(heal.key, node_key("r1", NODE));
    assert_eq!(
        heal.overrun_line.as_deref(),
        Some(wait_text("r1", NODE).as_str())
    );
    assert_eq!(fixture.store.count("job1"), Some(1));
    // One stop, uncounted, asked for after its row was written.
    assert_eq!(
        stops(&fixture),
        [("r1".to_string(), NODE.to_string(), UNCOUNTED, true)]
    );
    assert_eq!(
        stop_row(&fixture, "t-r1"),
        Some(OverrunStop {
            cause: "wait: build".into(),
            run: "r1".into(),
            at: NOW,
            uncounted_used: true,
        })
    );
    // The line and the stop are log rows that count no heal.
    let rows = log(&fixture);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].action, "overrun: line (wait: build)");
    assert_eq!(
        rows[1].action,
        "overrun: stopped work#1 (uncounted; wait: build)"
    );
    assert!(rows.iter().all(HealLogRow::is_overrun_record));
}

#[test]
fn with_overrun_cancel_off_or_healing_off_nothing_stops() {
    // Off by default: the line is recorded and healed, and nothing is stopped.
    let fixture = Fixture::new();
    fixture.run("r1", live("build", "job1", "r1"));
    fixture.started(fixture.offer(&wait_line(1, "r1")));
    assert!(stops(&fixture).is_empty());
    assert!(stop_row(&fixture, "t-r1").is_none());
    assert_eq!(actions(&fixture), ["overrun: line (wait: build)"]);

    // On, with healing off for the run: shown, recorded, never stopped.
    let fixture = cancelling();
    fixture.coordinator.toggle_run("r1").unwrap();
    assert_eq!(fixture.offer(&wait_line(1, "r1")), Outcome::Ignored);
    assert!(stops(&fixture).is_empty());
    assert_eq!(actions(&fixture), ["overrun: line (wait: build)"]);

    // On, with healing on: a passed deadline alone stops nothing.
    let fixture = cancelling();
    fixture.started(fixture.offer(&deadline_line(1, "r1")));
    assert!(stops(&fixture).is_empty());
    assert_eq!(actions(&fixture), ["overrun: line (deadline)"]);
}

#[test]
fn a_second_stop_on_the_same_cause_goes_to_the_person() {
    let fixture = cancelling();
    fixture.started(fixture.offer(&wait_line(1, "r1")));
    assert_eq!(stops(&fixture).len(), 1);

    // The same wait again, past the interval and with no progress: the person, no stop.
    at(&fixture, NOW + 2 * MIN);
    assert_eq!(fixture.offer(&wait_line(2, "r1")), Outcome::Person);
    assert_eq!(stops(&fixture).len(), 1);
    let notices = fixture.recorder.inbox.lock().unwrap().clone();
    assert_eq!(notices.len(), 1);
    assert!(
        notices[0].body.contains("second overrun stop"),
        "{notices:?}"
    );
    assert!(
        actions(&fixture)
            .last()
            .unwrap()
            .starts_with("person: a second overrun stop on the same cause (wait: build)")
    );

    // Another cause before progress is a stop, but no longer an uncounted one.
    at(&fixture, NOW + 4 * MIN);
    fixture.offer(&silence_line(3, "r1", "test#1"));
    assert_eq!(
        stops(&fixture)[1],
        ("r1".to_string(), "test#1".to_string(), COUNTED, true)
    );

    // Progress newer than the stop clears the uncounted stop: the same wait stops again,
    // uncounted.
    fixture.run(
        "r1",
        RunFacts {
            progress_at: Some(NOW + 5 * MIN),
            ..live("build", "job1", "r1")
        },
    );
    at(&fixture, NOW + 7 * MIN);
    fixture.offer(&wait_line(4, "r1"));
    assert_eq!(
        stops(&fixture)[2],
        ("r1".to_string(), NODE.to_string(), UNCOUNTED, true)
    );
}

#[test]
fn two_firing_runs_get_one_stop_in_one_interval() {
    let fixture = cancelling();
    fixture.run("r2", live("deploy", "job2", "r2"));

    fixture.started(fixture.offer(&wait_line(1, "r1")));
    at(&fixture, NOW + 10_000);
    fixture.started(fixture.offer(&wait_line(2, "r2")));
    assert_eq!(stops(&fixture).len(), 1, "one stop in one interval");
    assert_eq!(stops(&fixture)[0].0, "r1");

    // The next interval: r2's line stops its try.
    at(&fixture, NOW + INTERVAL_MS + 1);
    fixture.offer(&wait_line(3, "r2"));
    assert_eq!(stops(&fixture).len(), 2);
    assert_eq!(
        stops(&fixture)[1],
        ("r2".to_string(), NODE.to_string(), UNCOUNTED, true)
    );
}

#[test]
fn a_restart_between_the_stop_row_and_the_stop_never_gives_a_second_uncounted_stop() {
    // The writer wrote the row and died before stopping the try: no log row records the stop.
    let fixture = cancelling();
    let row = OverrunStop {
        cause: "wait: build".into(),
        run: "r1".into(),
        at: NOW - 5 * MIN,
        uncounted_used: true,
    };
    fixture
        .store
        .commit(&[crate::heal::heal_store::HealOp::put_heal(
            overrun_key("t-r1"),
            row.to_json(),
        )])
        .unwrap();

    // The test fires again on the restarted writer: the try is stopped, counted.
    fixture.started(fixture.offer(&wait_line(1, "r1")));
    assert_eq!(
        stops(&fixture),
        [("r1".to_string(), NODE.to_string(), COUNTED, true)]
    );

    // That stop is recorded, so it is never repeated: the next firing goes to the person.
    at(&fixture, NOW + 2 * MIN);
    assert_eq!(fixture.offer(&wait_line(2, "r1")), Outcome::Person);
    assert_eq!(stops(&fixture).len(), 1);
}

#[test]
fn a_refused_stop_stops_nothing_and_is_recorded_as_refused() {
    let fixture = cancelling();
    *fixture.overrun_stops.refuse.lock().unwrap() = Some("run r1 has ended".into());

    fixture.started(fixture.offer(&wait_line(1, "r1")));

    assert_eq!(
        actions(&fixture),
        [
            "overrun: line (wait: build)",
            "overrun: stop refused: run r1 has ended"
        ]
    );
}

fn triage_text(evidence: &str, layer: &str) -> String {
    format!(
        "```json\n{{\"cause\": \"the prompt asks for the same build again\", \"evidence\": \
         [\"{evidence}\"], \"layer\": \"{layer}\", \"action\": \"edit\", \"suspicions\": []}}\n```"
    )
}

#[test]
fn a_triage_quoting_no_snapshot_value_ends_refused() {
    let fixture = Fixture::new();
    fixture.run("r1", live("build", "job1", "r1"));
    let heal_id = fixture.started(fixture.offer(&wait_line(1, "r1")));

    let outcome = fixture
        .coordinator
        .triage_done(
            &heal_id,
            HEAL_RUN,
            &triage_text("prompts/work.md", "prompt"),
        )
        .unwrap()
        .unwrap();

    let TriageOutcome::Refused { reason } = outcome else {
        panic!("expected a refusal, got {outcome:?}");
    };
    assert!(reason.contains("snapshot values"), "{reason}");
    assert!(
        told(&fixture)
            .iter()
            .any(|line| line.starts_with("cancel heal-run-1"))
    );
    assert!(fixture.coordinator.active_heal("build").unwrap().is_none());
}

#[test]
fn an_overrun_triage_quoting_a_value_in_another_layer_goes_to_the_person_and_edits_nothing() {
    let fixture = Fixture::new();
    fixture.run("r1", live("build", "job1", "r1"));
    let heal_id = fixture.started(fixture.offer(&wait_line(1, "r1")));

    let outcome = fixture
        .coordinator
        .triage_done(
            &heal_id,
            HEAL_RUN,
            &triage_text(&format!("the stream shows {WAIT_VALUE}"), "task"),
        )
        .unwrap()
        .unwrap();

    assert!(
        matches!(outcome, TriageOutcome::Person { .. }),
        "{outcome:?}"
    );
    // Nothing was retried or revised on the live run.
    assert!(
        told(&fixture)
            .iter()
            .all(|line| !line.starts_with("retry") && !line.starts_with("revise"))
    );

    // A definition layer with a quoted value goes on to fix.
    let fixture = Fixture::new();
    fixture.run("r1", live("build", "job1", "r1"));
    let heal_id = fixture.started(fixture.offer(&wait_line(1, "r1")));
    assert_eq!(
        fixture.coordinator.triage_done(
            &heal_id,
            HEAL_RUN,
            &triage_text(&format!("the stream shows {WAIT_VALUE}"), "prompt"),
        ),
        Ok(Some(TriageOutcome::Fixing))
    );
}

/// An overrun heal of live lane job `r1` (pinned to `c0`, which lacks the fix) whose fix is
/// requested to land; stops are on and the first stop of its task is used.
fn overrun_fix_requested() -> (Fixture, String) {
    let fixture = cancelling();
    *fixture.bounds.rerun.lock().unwrap() = true;
    *fixture.roll.master.lock().unwrap() = Some(LANDED.into());
    fixture.roll.lacking.lock().unwrap().push("c0".into());
    *fixture.landing.store.lock().unwrap() = Some(fixture.store.clone());
    *fixture.landing.files.lock().unwrap() = vec!["workflows/build/work.md".into()];
    fixture.run(
        "r1",
        RunFacts {
            lane: Some(LANE.into()),
            definition_commit: Some("c0".into()),
            ..live("build", "job1", "r1")
        },
    );
    fixture.store.put_lane(&lane_record("r1", "c0"));
    let heal_id = fixture.started(fixture.offer(&wait_line(1, "r1")));
    assert_eq!(
        fixture.coordinator.triage_done(
            &heal_id,
            HEAL_RUN,
            &triage_text(&format!("the stream shows {WAIT_VALUE}"), "prompt"),
        ),
        Ok(Some(TriageOutcome::Fixing))
    );
    let (state, _) = shipping(false);
    assert!(matches!(
        ended(&fixture, &heal_id, state, pass_limits(2, 2, None)),
        HealEnd::Requested { .. }
    ));
    at(&fixture, NOW + 30 * MIN);
    (fixture, heal_id)
}

#[test]
fn a_landed_fix_the_pin_lacks_stops_and_reruns_on_the_new_commit_only_while_the_test_fires() {
    // The test still fires: the try is stopped (holding the node's retry) and rerun on the fix.
    let (fixture, heal_id) = overrun_fix_requested();
    *fixture.firing.0.lock().unwrap() = true;

    let end = event(
        &fixture,
        LandingEvent::Landed {
            commit: LANDED.into(),
        },
    );

    assert_eq!(
        end,
        HealEnd::Rerunning {
            commit: LANDED.into()
        }
    );
    let restart = stops(&fixture).last().cloned().unwrap();
    assert_eq!(
        restart,
        (
            "r1".to_string(),
            NODE.to_string(),
            StopOptions {
                uncounted: false,
                hold_retry: true,
            },
            true
        )
    );
    let key = same_failure_key(
        FailureReason::Overrun,
        FailureClass::Task,
        Some(&NODE.parse::<NodeKey>().unwrap()),
    );
    assert_eq!(
        reruns(&fixture),
        [format!("retry_fresh_at r1 {key} {LANDED}")]
    );
    assert_eq!(job_commit(&fixture).as_deref(), Some(LANDED));
    // The heal verifies the rerun.
    let active = fixture.coordinator.active_heal("build").unwrap().unwrap();
    assert_eq!(active.heal_id, heal_id);
    assert_eq!(active.rerun.unwrap().commit, LANDED);
    assert_eq!(
        fixture.coordinator.run_succeeded("r1").unwrap(),
        Some(HealEnd::Healed {
            commit: LANDED.into()
        })
    );

    // The test no longer fires: nothing is stopped or rerun, and the heal ends "landed".
    let (fixture, _) = overrun_fix_requested();
    let before = stops(&fixture).len();
    let end = event(
        &fixture,
        LandingEvent::Landed {
            commit: LANDED.into(),
        },
    );
    assert_eq!(
        end,
        HealEnd::Landed {
            commit: LANDED.into()
        }
    );
    assert_eq!(stops(&fixture).len(), before);
    assert!(reruns(&fixture).is_empty());
    assert_eq!(job_commit(&fixture).as_deref(), Some("c0"));
    assert!(log(&fixture).iter().any(|row| row.outcome == "landed"));
}

#[test]
fn a_landed_fix_the_pin_already_has_restarts_nothing() {
    let (fixture, _) = overrun_fix_requested();
    *fixture.firing.0.lock().unwrap() = true;
    fixture.roll.lacking.lock().unwrap().clear();

    let end = event(
        &fixture,
        LandingEvent::Landed {
            commit: LANDED.into(),
        },
    );

    assert_eq!(
        end,
        HealEnd::Landed {
            commit: LANDED.into()
        }
    );
    assert!(reruns(&fixture).is_empty());
}

#[test]
fn a_dismissed_run_raises_no_deadline_line_and_enters_the_history_only_if_it_succeeds() {
    let fixture = Fixture::new();
    fixture.run("r1", live("build", "job1", "r1"));
    assert!(fixture.coordinator.dismiss_overrun("r1", "").is_err());

    fixture.coordinator.dismiss_overrun("r1", "ada").unwrap();

    assert!(
        fixture
            .store
            .get(SUPERVISION_NAMESPACE, &dismissed_key("r1"))
            .is_some()
    );
    let rows = log(&fixture);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].action, "overrun: dismissed by ada");
    assert!(rows[0].is_overrun_record());
    assert_eq!(fixture.store.count("job1"), None);

    // The snapshot the writer fills from the rows: the run raises no deadline line, and a wait
    // past its bound still fires.
    let keys = fixture
        .store
        .scan(SUPERVISION_NAMESPACE, DISMISSED_PREFIX)
        .unwrap();
    let dismissed = dismissed_runs(keys.iter().map(|(key, _)| key.as_str()));
    let snapshot = |overrun_dismissed: bool| Snapshot {
        at: NOW,
        runs: vec![Run {
            id: "r1".into(),
            lifecycle: Lifecycle::Running,
            started_at: Some(NOW - 5 * 60 * MIN),
            checked: true,
            last_event_at: Some(NOW),
            overrun_dismissed,
            nodes: vec![Node {
                key: NODE.into(),
                attempt: Some(1),
                try_started_at: Some(NOW - MIN),
                uncounted_wait: Some(UncountedWait {
                    reason: "build".into(),
                    count: Some(4),
                    bound: Some(2),
                }),
                ..Node::default()
            }],
            ..Run::default()
        }],
        estimates: vec![EstimateEntry {
            run: "r1".into(),
            estimate: 60 * MIN,
            margin: 30 * MIN,
            source: EstimateSource::History { n: 5 },
            at: NOW - 5 * 60 * MIN,
        }],
        ..Snapshot::default()
    };
    let th = Thresholds {
        stall_enabled: false,
        ..Thresholds::default()
    };
    let keys_of = |snap: &Snapshot| -> Vec<String> {
        overrun::entries(snap, &th, NOW)
            .into_iter()
            .map(|entry| entry.key)
            .collect()
    };
    assert_eq!(
        keys_of(&snapshot(false)),
        [node_key("r1", NODE), job_key("r1")]
    );
    assert_eq!(
        keys_of(&snapshot(dismissed.contains("r1"))),
        [node_key("r1", NODE)]
    );

    // The estimate's history counts the dismissed run only when it succeeded.
    let job = |succeeded: bool| HistoryJob {
        run: "r1".into(),
        workflow: "build".into(),
        lane_kind: None,
        started: NOW - 5 * 60 * MIN,
        ended: Some(NOW),
        succeeded,
        test_mode: false,
    };
    assert!(!counts(&job(false), &dismissed));
    assert!(counts(&job(true), &dismissed));
}

#[test]
fn heal_now_starts_the_overrun_heal_at_once_on_a_run_with_a_live_line() {
    let fixture = Fixture::new();
    *fixture.bounds.overrun_cancel.lock().unwrap() = true;
    // The run has no failure, only live overrun lines; `heal: now` stops nothing.
    let mut facts = live("build", "job1", "r1");
    facts.failure_key = None;
    fixture.run("r1", facts);
    fixture.store.put_alert(&deadline_line(1, "r1"));
    fixture.store.put_alert(&wait_line(2, "r1"));
    *fixture.firing.0.lock().unwrap() = true;

    let heal_id = fixture.started(fixture.coordinator.heal_now("r1").unwrap());

    let heal = fixture.coordinator.active_heal("build").unwrap().unwrap();
    assert_eq!(heal.heal_id, heal_id);
    assert_eq!(heal.trigger, Trigger::Now);
    assert_eq!(heal.key, node_key("r1", NODE));
    assert_eq!(
        heal.overrun_line.as_deref(),
        Some(wait_text("r1", NODE).as_str())
    );
    assert!(stops(&fixture).is_empty());
    // Counted only if its fix lands.
    assert_eq!(fixture.store.count("job1"), None);

    // A run that ended has no live line.
    let fixture = Fixture::new();
    fixture.run(
        "r2",
        RunFacts {
            status: Some(RunStatus::Succeeded),
            ..live("build", "job2", "r2")
        },
    );
    fixture.store.put_alert(&wait_line(1, "r2"));
    assert!(fixture.coordinator.heal_now("r2").is_err());
}

#[test]
fn heal_now_starts_on_no_line_that_stopped_firing() {
    let fixture = Fixture::new();
    let mut facts = live("build", "job1", "r1");
    facts.failure_key = None;
    fixture.run("r1", facts);
    fixture.store.put_alert(&wait_line(1, "r1"));
    // The alert row is still there, but its test no longer fires.
    *fixture.firing.0.lock().unwrap() = false;

    assert!(fixture.coordinator.heal_now("r1").is_err());
    assert!(fixture.coordinator.active_heal("build").unwrap().is_none());
}

#[test]
fn the_project_layer_turns_overrun_cancel_on_for_status() {
    use bongos_supervision_model::bounds::{HealLimits, ProjectHeal};
    let on = ProjectHeal {
        limits: HealLimits {
            overrun_cancel: Some(true),
            ..HealLimits::default()
        },
        ..ProjectHeal::default()
    };
    let off = ProjectHeal {
        limits: HealLimits {
            overrun_cancel: Some(false),
            ..HealLimits::default()
        },
        ..ProjectHeal::default()
    };

    assert!(crate::heal::heal_overrun::effective_overrun_cancel(
        &on, false
    ));
    assert!(!crate::heal::heal_overrun::effective_overrun_cancel(
        &off, true
    ));
    assert!(crate::heal::heal_overrun::effective_overrun_cancel(
        &ProjectHeal::default(),
        true
    ));
    assert!(!crate::heal::heal_overrun::effective_overrun_cancel(
        &ProjectHeal::default(),
        false
    ));
}

#[test]
fn the_brief_of_an_overrun_heal_carries_the_lines_snapshot_values() {
    let fixture = Fixture::new();
    fixture.run("r1", live("build", "job1", "r1"));
    fixture.started(fixture.offer(&silence_line(1, "r1", NODE)));
    let heal = fixture.coordinator.active_heal("build").unwrap().unwrap();

    let brief = crate::heal::heal_overrun::overrun_brief(&heal).unwrap();

    assert_eq!(brief.text, silence_text("r1", NODE));
    assert_eq!(
        brief.values,
        [
            "nothing for 50 m",
            "last agent event 50 m ago",
            "try started 1 h ago"
        ]
    );
    let text =
        bongos_supervision_model::brief::build(bongos_supervision_model::brief::BriefInput {
            overrun: Some(brief),
            ..Default::default()
        });
    assert!(text.contains("## Overrun") && text.contains("- nothing for 50 m"));
}

#[test]
fn a_refused_rerun_commit_or_job_commit_leaves_the_try_running() {
    // The roll answers that the lane may not take a commit now: nothing is stopped or rerun.
    let (fixture, _) = overrun_fix_requested();
    *fixture.firing.0.lock().unwrap() = true;
    *fixture.roll.answer.lock().unwrap() =
        Some(RerunCommit::Wait("the lane may not take it yet".into()));
    let before = stops(&fixture).len();
    let row = stop_row(&fixture, "t-r1");
    let end = event(
        &fixture,
        LandingEvent::Landed {
            commit: LANDED.into(),
        },
    );
    assert_eq!(
        end,
        HealEnd::Landed {
            commit: LANDED.into()
        }
    );
    assert_eq!(stops(&fixture).len(), before, "the try keeps running");
    assert!(reruns(&fixture).is_empty());
    assert_eq!(job_commit(&fixture).as_deref(), Some("c0"));
    assert_eq!(stop_row(&fixture, "t-r1"), row);

    // The lanes' record refuses the job commit (the lane runs another run's job): the stop row
    // and the roll row of the same transaction are not written, and nothing is stopped.
    let (fixture, _) = overrun_fix_requested();
    *fixture.firing.0.lock().unwrap() = true;
    fixture.store.put_lane(&lane_record("r-other", "c0"));
    let before = stops(&fixture).len();
    let row = stop_row(&fixture, "t-r1");
    let end = event(
        &fixture,
        LandingEvent::Landed {
            commit: LANDED.into(),
        },
    );
    assert_eq!(
        end,
        HealEnd::Landed {
            commit: LANDED.into()
        }
    );
    assert_eq!(stops(&fixture).len(), before, "the try keeps running");
    assert!(reruns(&fixture).is_empty());
    assert_eq!(stop_row(&fixture, "t-r1"), row);
    assert_eq!(
        fixture.store.lane(LANE).and_then(|lane| lane.job),
        lane_record("r-other", "c0").job
    );
    assert!(log(&fixture).iter().any(|row| row.outcome == "landed"));
}

#[test]
fn only_the_writers_coordinator_stops_a_try_during_a_handover() {
    let fixture = cancelling();
    let row = wait_line(1, "r1");
    fixture.store.put_alert(&row);

    // The old writer drains: its hub drops its coordinator and makes none while released.
    let old = HealHub::new();
    old.attach(Arc::new(fixture.another_coordinator()));
    let made = Arc::new(AtomicUsize::new(0));
    let counted = made.clone();
    old.set_factory(Arc::new(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        None
    }));
    old.release(PROJECT);
    HealAlertSink::alert(old.as_ref(), PROJECT, &row);
    assert!(
        stops(&fixture).is_empty(),
        "the draining writer stops nothing"
    );
    assert!(old.coordinator(PROJECT).is_none());
    assert_eq!(made.load(Ordering::SeqCst), 0, "no coordinator is made");

    // The new writer's coordinator stops the try, once.
    let new = HealHub::new();
    new.attach(Arc::new(fixture.another_coordinator()));
    HealAlertSink::alert(new.as_ref(), PROJECT, &row);
    let stopped = stops(&fixture);
    assert_eq!(stopped.len(), 1, "{stopped:?}");
    assert_eq!((stopped[0].0.as_str(), stopped[0].1.as_str()), ("r1", NODE));
    HealAlertSink::alert(old.as_ref(), PROJECT, &row);
    assert_eq!(stops(&fixture).len(), 1);

    // A take-back makes the old process's coordinators again.
    old.resume(PROJECT);
    assert!(old.coordinator(PROJECT).is_none());
    assert_eq!(made.load(Ordering::SeqCst), 1);
}
