//! The usage limit parser and the wait's schedule, on synthetic stream lines written for these
//! tests (made-up ids and times). Every time is an offset from a pinned instant; nothing reads
//! the clock.

use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};

use crate::usage::{
    LimitRecord, UsageLimit, UsageSchedule, UsageStep, limit_from_stream, noted, probe_outcome,
    probed, reset_time, step, tokens_of,
};

/// The pinned "now" of every test.
fn base() -> DateTime<Utc> {
    DateTime::from_timestamp(2_000_000_000, 0).unwrap()
}

fn patterns() -> Vec<String> {
    ["usage limit", "rate limit", "limit reached", "resets at"]
        .iter()
        .map(|pattern| pattern.to_string())
        .collect()
}

fn init() -> Value {
    json!({"type": "system", "subtype": "init", "session_id": "sess-0001"})
}

fn limit_event(status: &str, resets_at: Value) -> Value {
    json!({
        "type": "rate_limit_event",
        "rate_limit_info": {"status": status, "resetsAt": resets_at, "rateLimitType": "five_hour"},
        "uuid": "evt-0001",
        "session_id": "sess-0001",
    })
}

fn error_result(text: &str) -> Value {
    json!({
        "type": "result", "subtype": "error_during_execution", "is_error": true,
        "session_id": "sess-0001", "result": text,
    })
}

fn success() -> Value {
    json!({
        "type": "result", "subtype": "success", "is_error": false, "session_id": "sess-0001",
        "result": "{}", "structured_output": {"done": "yes"},
        "usage": {"input_tokens": 12, "output_tokens": 7, "cache_read_input_tokens": 3,
                  "cache_creation_input_tokens": 2},
    })
}

#[test]
fn a_rejected_limit_event_is_a_limit_with_its_reset_time_in_seconds_or_milliseconds() {
    let reset = base() + Duration::hours(2);
    let seconds = [
        init(),
        limit_event("rejected", json!(reset.timestamp())),
        error_result("stopped"),
    ];
    assert_eq!(
        limit_from_stream(&seconds, "", Some(1), &patterns()),
        Some(UsageLimit {
            resets_at: Some(reset)
        })
    );
    let millis = [
        init(),
        limit_event("rejected", json!(reset.timestamp_millis())),
        error_result("stopped"),
    ];
    assert_eq!(
        limit_from_stream(&millis, "", Some(1), &patterns()),
        Some(UsageLimit {
            resets_at: Some(reset)
        })
    );
}

#[test]
fn a_clean_success_after_a_warning_event_is_not_a_limit() {
    let reset = base() + Duration::hours(2);
    let events = [
        init(),
        limit_event("allowed_warning", json!(reset.timestamp())),
        success(),
    ];
    assert_eq!(limit_from_stream(&events, "", Some(0), &patterns()), None);
    // Even a rejected event before a clean success is no limit: the call went through.
    let events = [
        init(),
        limit_event("rejected", json!(reset.timestamp())),
        success(),
    ];
    assert_eq!(limit_from_stream(&events, "", Some(0), &patterns()), None);
}

#[test]
fn an_error_result_matching_a_pattern_is_a_limit_without_a_reset_time() {
    let events = [init(), error_result("Claude USAGE LIMIT reached for now")];
    assert_eq!(
        limit_from_stream(&events, "", Some(1), &patterns()),
        Some(UsageLimit { resets_at: None })
    );
    let other = [init(), error_result("the tool crashed")];
    assert_eq!(limit_from_stream(&other, "", Some(1), &patterns()), None);
    // With no result, stderr of a failed exit is read; of a clean exit it is not.
    assert_eq!(
        limit_from_stream(&[init()], "API Error: rate limit", Some(1), &patterns()),
        Some(UsageLimit { resets_at: None })
    );
    assert_eq!(
        limit_from_stream(&[init()], "rate limit", Some(0), &patterns()),
        None
    );
}

#[test]
fn reset_times_and_tokens_are_read() {
    assert_eq!(reset_time(&json!(0)), None);
    assert_eq!(
        reset_time(&json!(2_000_000_000)),
        DateTime::from_timestamp(2_000_000_000, 0)
    );
    assert_eq!(tokens_of(&success()["usage"]), Some((12, 7, 3, 2)));
    assert_eq!(tokens_of(&json!(null)), None);
}

#[test]
fn with_no_record_a_wait_notes_its_limit_and_with_no_reset_time_waits_the_retry_interval() {
    let schedule = UsageSchedule::default();
    let since = base();
    let due = schedule.due(None, since);
    assert_eq!(due, since + Duration::minutes(15));
    assert_eq!(
        step(None, since, due, since, 0, &schedule),
        UsageStep::Note { until: due }
    );
    let reset = base() + Duration::minutes(30);
    assert_eq!(
        schedule.due(Some(reset), since),
        reset + Duration::seconds(60)
    );
    // The record keeps the later of two limits.
    let record = noted(None, due, "run-1", since).unwrap();
    assert_eq!(
        noted(Some(&record), due - Duration::minutes(1), "run-2", since),
        None
    );
    let later = noted(Some(&record), due + Duration::minutes(1), "run-2", since).unwrap();
    assert_eq!(later.until, Some(due + Duration::minutes(1)));
    assert!(later.holds(since));
    assert!(!later.holds(due + Duration::minutes(1)));
}

#[test]
fn the_wait_sleeps_in_chunks_then_probes_and_a_failed_probe_waits_the_retry_interval() {
    let schedule = UsageSchedule::default();
    let since = base();
    let due = since + Duration::minutes(12);
    let record = noted(None, due, "run-1", since).unwrap();
    assert_eq!(
        step(Some(&record), since, due, since, 0, &schedule),
        UsageStep::Wait { until: due }
    );
    assert_eq!(schedule.sleep(since, due), Duration::minutes(5));
    assert_eq!(
        schedule.sleep(due - Duration::minutes(2), due),
        Duration::minutes(2)
    );
    assert_eq!(schedule.sleep(due, due), Duration::zero());
    assert_eq!(
        step(Some(&record), since, due, due, 0, &schedule),
        UsageStep::Probe
    );
    let failed = probed(false, "run-1", due, &schedule);
    assert_eq!(failed.until, Some(due + Duration::minutes(15)));
    assert_eq!(
        step(
            Some(&failed),
            since,
            due,
            due + Duration::minutes(1),
            0,
            &schedule
        ),
        UsageStep::Wait {
            until: due + Duration::minutes(15)
        }
    );
    // A passing probe clears the record: every wait that began before it clears; one that began
    // after waits again.
    let passed = probed(true, "run-1", due + Duration::minutes(15), &schedule);
    assert_eq!(
        step(
            Some(&passed),
            since,
            due,
            due + Duration::minutes(16),
            0,
            &schedule
        ),
        UsageStep::Clear
    );
    let later = due + Duration::minutes(20);
    assert_eq!(
        step(
            Some(&passed),
            later,
            later + Duration::minutes(15),
            later,
            0,
            &schedule
        ),
        UsageStep::Note {
            until: later + Duration::minutes(15)
        }
    );
}

#[test]
fn the_thirteenth_resume_and_a_thirty_hour_reset_go_to_a_person() {
    let schedule = UsageSchedule::default();
    let now = base();
    assert_eq!(schedule.bound(None, now, 11), None);
    let text = schedule.bound(None, now, 12).expect("the 13th resume asks");
    assert!(text.contains("wait.max_resumes"), "{text}");
    let text = schedule
        .bound(Some(now + Duration::hours(30)), now, 0)
        .expect("a 30-hour reset asks");
    assert_eq!(
        text,
        "usage limit: reset in 30 hours exceeds wait.usage_ceiling_hours"
    );
    assert_eq!(schedule.bound(Some(now + Duration::hours(5)), now, 0), None);
    // Waiting past the ceiling in all, across earlier waits, asks too.
    let record = LimitRecord {
        until: Some(now + Duration::hours(30)),
        seen_by_run: "run-1".to_string(),
        at: now,
    };
    let since = now;
    let step_at = |hours: i64, before: u64| {
        step(
            Some(&record),
            since,
            since,
            since + Duration::hours(hours),
            before,
            &schedule,
        )
    };
    assert!(matches!(step_at(23, 0), UsageStep::Wait { .. }));
    assert!(matches!(step_at(25, 0), UsageStep::Ask(_)));
    assert!(matches!(step_at(2, 23 * 3600), UsageStep::Ask(_)));
}

#[test]
fn a_probe_passes_only_on_a_result_that_is_no_limit() {
    let ok = r#"{"type":"result","subtype":"success","is_error":false,"total_cost_usd":0.002,"result":"ok"}"#;
    assert_eq!(probe_outcome(ok, &patterns()), (true, 0.002));
    let lines = format!("{}\n{ok}\n", init());
    assert_eq!(probe_outcome(&lines, &patterns()), (true, 0.002));
    let limited = format!(
        "{}\n{}\n",
        limit_event("rejected", json!(base().timestamp())),
        error_result("usage limit reached")
    );
    assert!(!probe_outcome(&limited, &patterns()).0);
    assert_eq!(probe_outcome("", &patterns()), (false, 0.0));
}
