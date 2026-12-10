use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::json;

use crate::ledger::{DispatcherEvent, DispatcherRow, JobRow, LaneStateRow, WaitRow};
use crate::throughput::{GapReason, Window, report};

fn at(minute: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap() + Duration::minutes(minute)
}

fn text(minute: i64) -> String {
    at(minute).to_rfc3339()
}

fn job(run: &str, lane: &str, ended: i64, kind: &str, tier: &str, cost: f64) -> JobRow {
    serde_json::from_value(json!({
        "run": run,
        "lane": lane,
        "workflow": "ship",
        "subject": "task:t",
        "started": text(ended - 10),
        "ended": text(ended),
        "outcome": "succeeded",
        "work_kind": kind,
        "tier_max": tier,
        "cost_usd": cost,
    }))
    .unwrap()
}

fn lane_row(lane: &str, minute: i64, state: &str, reason: Option<&str>) -> LaneStateRow {
    LaneStateRow {
        lane: lane.to_string(),
        at: text(minute),
        state: state.to_string(),
        reason: reason.map(str::to_string),
    }
}

fn wait(run: &str, reason: &str, since: i64, until: i64) -> WaitRow {
    serde_json::from_value(json!({
        "run": run, "n": 1, "kind": "environment", "reason": reason, "class": "environment",
        "action": "wait", "since": text(since), "until": text(until), "probes": 0, "cleanup_tries": 0,
    }))
    .unwrap()
}

fn window() -> Window {
    Window {
        start: at(0),
        end: at(120),
    }
}

#[test]
fn items_per_hour_are_counted_per_lane_and_in_total() {
    let jobs = vec![
        job("r1", "a-1", 30, "x", "light", 1.0),
        job("r2", "a-1", 60, "x", "light", 1.0),
        job("r3", "b-1", 90, "x", "heavy", 4.0),
        job("old", "b-1", -30, "x", "light", 1.0),
    ];
    let report = report(&jobs, &[], &[], window(), &[]);
    assert_eq!(report.finished, 3);
    assert_eq!(report.per_hour, 1.5);
    let a = report.lanes.iter().find(|lane| lane.lane == "a-1").unwrap();
    assert_eq!((a.finished, a.per_hour), (2, 1.0));
    let b = report.lanes.iter().find(|lane| lane.lane == "b-1").unwrap();
    assert_eq!((b.finished, b.per_hour), (1, 0.5));
    assert!(
        report
            .routing
            .iter()
            .any(|line| line.contains("Consider routing"))
    );
}

#[test]
fn a_test_mode_run_is_absent_from_the_throughput_report() {
    let mut test_job = job("t1", "a-1", 45, "x", "light", 1.0);
    test_job.test_mode = true;
    let jobs = vec![job("r1", "a-1", 30, "x", "light", 1.0), test_job];
    let report = report(&jobs, &[], &[], window(), &[]);
    assert_eq!(report.finished, 1);
    let a = report.lanes.iter().find(|lane| lane.lane == "a-1").unwrap();
    assert_eq!(a.finished, 1);
}

#[test]
fn only_the_listed_work_kinds_count() {
    let jobs = vec![
        job("r1", "a-1", 30, "docs", "light", 1.0),
        job("r2", "a-1", 60, "code", "light", 1.0),
    ];
    let kinds = vec!["code".to_string()];
    assert_eq!(report(&jobs, &[], &[], window(), &kinds).finished, 1);
    assert_eq!(report(&jobs, &[], &[], window(), &[]).finished, 2);
}

#[test]
fn idle_gaps_carry_their_reasons() {
    let rows = vec![
        lane_row("a-1", 0, "running", None),
        lane_row("a-1", 20, "waiting", Some("waits on T-4")),
        lane_row("a-1", 40, "running", None),
        lane_row("a-1", 60, "halted", None),
        lane_row("a-1", 70, "stopped", None),
    ];
    let jobs = vec![job("r1", "a-1", 50, "x", "light", 1.0)];
    let waits = vec![
        wait("r1", "usage limit reached", 42, 50),
        wait("r1", "pool unavailable", 51, 55),
    ];
    let report = report(&jobs, &rows, &waits, window(), &[]);
    let lane = &report.lanes[0];
    let reasons: Vec<GapReason> = lane.gaps.iter().map(|gap| gap.reason.clone()).collect();
    assert_eq!(
        reasons,
        vec![
            GapReason::Picker("waits on T-4".to_string()),
            GapReason::UsageLimit,
            GapReason::Pool,
            GapReason::Halt,
            GapReason::Stopped,
        ]
    );
    assert_eq!(lane.gaps[0].minutes, 20.0);
    assert_eq!(lane.gaps[4].minutes, 50.0);
    assert!(report.render().contains("usage limit"));
}

#[test]
fn the_default_window_starts_at_the_last_dispatcher_start() {
    let rows = vec![
        DispatcherRow {
            at: text(10),
            event: DispatcherEvent::Started,
            table_commit: String::new(),
        },
        DispatcherRow {
            at: text(50),
            event: DispatcherEvent::Ended,
            table_commit: String::new(),
        },
        DispatcherRow {
            at: text(70),
            event: DispatcherEvent::Started,
            table_commit: String::new(),
        },
    ];
    assert_eq!(Window::since_last_start(&rows, at(130)).start, at(70));
    assert_eq!(
        Window::since_last_start(&[], at(130)).start,
        at(130) - Duration::hours(24)
    );
}
