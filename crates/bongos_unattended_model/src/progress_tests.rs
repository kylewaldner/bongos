use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::json;

use crate::decisions::{Decision, DecisionStatus};
use crate::ledger::{JobRow, LaneStateRow};
use crate::progress::{MAX_LINES, SummaryInput, WORKFLOW, cut, since, summary};
use crate::waiting::{WaitingKind, WaitingRow};

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 2, 12, 0, 0).unwrap()
}

fn job(
    run: &str,
    workflow: &str,
    hours_ago: i64,
    outcome: &str,
    failure: Option<(&str, &str)>,
) -> JobRow {
    let mut value = json!({
        "run": run, "workflow": workflow, "subject": "task:t", "goal": format!("goal of {run}"),
        "started": (now() - Duration::hours(hours_ago)).to_rfc3339(), "outcome": outcome,
        "cost_usd": 1.5,
    });
    if let Some((class, key)) = failure {
        value["failure"] = json!({"class": class, "reason": "r", "key": key, "detail": "d"});
    }
    serde_json::from_value(value).unwrap()
}

fn input_of<'a>(
    jobs: &'a [JobRow],
    waiting: &'a [WaitingRow],
    decisions: &'a [Decision],
    lanes: &'a [LaneStateRow],
    start: DateTime<Utc>,
) -> SummaryInput<'a> {
    SummaryInput {
        jobs,
        waiting,
        decisions,
        lanes,
        extra: &[],
        since: start,
        now: now(),
    }
}

#[test]
fn the_summary_counts_jobs_in_the_window_and_groups_failures_by_class_and_key() {
    let jobs = vec![
        job("r1", "ship", 1, "succeeded", None),
        job("r2", "ship", 2, "failed", Some(("definition", "bad-node"))),
        job("r3", "ship", 3, "failed", Some(("definition", "bad-node"))),
        job("r4", "ship", 30, "failed", Some(("environment", "old"))),
        job("r5", WORKFLOW, 1, "succeeded", None),
    ];
    let text = summary(&input_of(&jobs, &[], &[], &[], now() - Duration::hours(12)));
    assert!(
        text.contains("Jobs: 3 started, 1 succeeded, 2 failed"),
        "{text}"
    );
    assert!(text.contains("- definition bad-node: 2"), "{text}");
    assert!(!text.contains("old"), "{text}");
    assert!(!text.contains("goal of r5"), "{text}");
}

#[test]
fn the_summary_leaves_test_mode_jobs_out_of_its_job_counts() {
    let mut test_job = job("r2", "ship", 2, "failed", None);
    test_job.test_mode = true;
    let jobs = vec![job("r1", "ship", 1, "succeeded", None), test_job];
    let text = summary(&input_of(&jobs, &[], &[], &[], now() - Duration::hours(12)));
    assert!(
        text.contains("Jobs: 1 started, 1 succeeded, 0 failed"),
        "{text}"
    );
    assert!(!text.contains("goal of r2"), "{text}");
}

#[test]
fn the_summary_lists_waits_with_age_pending_decisions_and_the_latest_lane_state() {
    let waiting = vec![WaitingRow {
        run: "r1".to_string(),
        key: "build#1".to_string(),
        kind: WaitingKind::Environment,
        groups: vec![crate::waiting::GROUP_ENVIRONMENT.to_string()],
        text: "r1 waits for the drive".to_string(),
        since: (now() - Duration::minutes(90)).to_rfc3339(),
        next_check: None,
        target: None,
        point: None,
        needs: None,
        arrival: None,
        count: None,
        chain: None,
    }];
    let decisions = vec![
        Decision {
            question: "Which format?".to_string(),
            default: "pdf".to_string(),
            ..Decision::default()
        },
        Decision {
            question: "Settled one".to_string(),
            status: DecisionStatus::Accepted {
                by: "x".to_string(),
                at: "y".to_string(),
            },
            ..Decision::default()
        },
    ];
    let lane = |at: i64, state: &str| LaneStateRow {
        lane: "build-1".to_string(),
        at: (now() - Duration::minutes(at)).to_rfc3339(),
        state: state.to_string(),
        reason: None,
    };
    let lanes = vec![lane(60, "running"), lane(10, "idle")];
    let text = summary(&input_of(
        &[],
        &waiting,
        &decisions,
        &lanes,
        now() - Duration::hours(1),
    ));
    assert!(text.contains("r1 waits for the drive"), "{text}");
    assert!(text.contains("90"), "{text}");
    assert!(
        text.contains("Which format?") && !text.contains("Settled one"),
        "{text}"
    );
    assert!(
        text.contains("- build-1: idle") && !text.contains("build-1: running"),
        "{text}"
    );
}

#[test]
fn the_window_is_the_hours_asked_for_else_the_last_report_else_twelve_hours() {
    let last = now() - Duration::hours(5);
    assert_eq!(
        since(Some(3), Some(last), now()),
        now() - Duration::hours(3)
    );
    assert_eq!(since(None, Some(last), now()), last);
    assert_eq!(since(None, None, now()), now() - Duration::hours(12));
    assert_eq!(since(Some(0), None, now()), now() - Duration::hours(12));
}

#[test]
fn an_answer_is_cut_to_ten_lines() {
    let answer = (1..=25)
        .map(|n| format!("line {n}  \n"))
        .collect::<String>();
    let cut = cut(&format!("\n\n{answer}"));
    assert_eq!(cut.lines().count(), MAX_LINES);
    assert!(
        cut.starts_with("line 1\n") && cut.ends_with("line 10\n"),
        "{cut:?}"
    );
    assert_eq!(crate::progress::cut("short\n\n"), "short\n");
}

#[test]
fn the_summary_names_no_file_and_holds_no_stream_text() {
    let jobs = vec![
        job("r1", "ship", 1, "succeeded", None),
        job("r2", "ship", 2, "failed", Some(("definition", "bad-node"))),
    ];
    let text = summary(&input_of(&jobs, &[], &[], &[], now() - Duration::hours(12)));
    assert!(!text.contains('/'), "a path or stream text: {text}");
    assert!(
        !text.contains("events.jsonl") && !text.contains("stream"),
        "{text}"
    );
}
