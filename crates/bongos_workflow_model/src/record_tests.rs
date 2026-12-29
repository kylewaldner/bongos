use std::io::{self, Read, Seek, Write};

use serde_json::json;

use crate::failure::{Failure, FailureReason};
use crate::inputs::InputValue;
use crate::record::*;
use crate::record_reference;

/// [`crate::record::replay`], once the real fold matched the frozen reference on `events` and on
/// every prefix of it: every log these tests replay is also checked against the reference.
fn replay(events: &[Event]) -> RunState {
    record_reference::assert_matches_reference(events);
    crate::record::replay(events)
}

fn key(node: &str) -> NodeKey {
    NodeKey::new(node, 1)
}

fn started(key: &NodeKey, try_number: u32) -> Event {
    Event::NodeStarted {
        key: key.clone(),
        try_number,
        pid: 4000 + try_number,
        pid_start_time: 123_456,
    }
}

fn finished(key: &NodeKey, try_number: u32, result: serde_json::Value, cost: f64) -> Event {
    Event::NodeFinished {
        key: key.clone(),
        try_number,
        result: Some(result),
        failure: None,
        cost_usd: cost,
        turns: Some(3),
        elapsed_ms: 1500,
        session_id: Some("session-1".to_string()),
        confinement_refusals: Vec::new(),
        tokens: None,
        stop: Default::default(),
    }
}

fn failed(key: &NodeKey, try_number: u32, reason: FailureReason) -> Event {
    Event::NodeFinished {
        key: key.clone(),
        try_number,
        result: None,
        failure: Some(Failure::new(reason, Some(key.clone()), "exit 2")),
        cost_usd: 0.25,
        turns: None,
        elapsed_ms: 10,
        session_id: None,
        confinement_refusals: Vec::new(),
        tokens: None,
        stop: Default::default(),
    }
}

fn every_event() -> Vec<Event> {
    let plan = key("plan");
    let branch = NodeKey::new("write", 2)
        .in_branch("plan", 0)
        .in_branch("items", 3);
    vec![
        Event::Created,
        Event::Queued,
        started(&plan, 1),
        finished(&plan, 1, json!({ "items": ["a", "b"] }), 0.5),
        failed(&branch, 2, FailureReason::AgentExitedNonzero),
        Event::GateOpened {
            key: plan.clone(),
            question: "Approve the plan?".to_string(),
            person_only: false,
        },
        Event::GateClosed {
            key: plan.clone(),
            by: "person".to_string(),
            edit: Some(json!({ "items": ["a"] })),
            comment: Some("one is enough".to_string()),
        },
        Event::BranchMerged {
            join: "collect".to_string(),
            branch: vec![("plan".to_string(), 0)],
            sha: "abc123".to_string(),
        },
        Event::RouteTaken {
            from: plan.clone(),
            to: "write".to_string(),
            pass: 2,
        },
        Event::Paused,
        Event::Halted,
        Event::Resumed,
        Event::Interrupted {
            keys: vec![plan.clone(), branch],
        },
        Event::Held {
            key: plan.clone(),
            failure: Failure::new(
                FailureReason::CheckNoVerdict,
                Some(plan.clone()),
                "tests: the runner crashed",
            ),
        },
        Event::ConsentAsked {
            key: plan.clone(),
            reason: "bwrap not found".to_string(),
        },
        Event::ConsentAnswered {
            allowed: true,
            by: "person".to_string(),
            at: "2026-01-02T03:04:05Z".to_string(),
        },
        Event::DefinitionReloaded { rev: 2 },
        Event::FanPlaced {
            fan: plan.clone(),
            request: "request-1".to_string(),
            keys: vec![NodeKey::new("write", 1).in_branch("plan", 0)],
        },
        Event::FanKept {
            fan: plan.clone(),
            reason: "no placement seam".to_string(),
        },
        Event::FanWidthChosen {
            fan: plan.clone(),
            width: 5,
            over: Some("items".to_string()),
        },
        Event::FanReturned {
            key: NodeKey::new("write", 1).in_branch("plan", 0),
            reason: "the host went away".to_string(),
            lost: true,
        },
        Event::Ended {
            state: EndState::Failed,
            failure: Some(Failure::new(
                FailureReason::NoRouteForResult,
                Some(plan),
                "verdict = maybe",
            )),
            note: None,
        },
        Event::Cancelled,
    ]
}

#[test]
fn every_event_round_trips_as_one_json_line() {
    for event in every_event() {
        let line = event.to_line();
        assert!(line.ends_with('\n'));
        assert_eq!(line.matches('\n').count(), 1, "{line}");
        let parsed: Event = serde_json::from_str(line.trim_end()).unwrap();
        assert_eq!(parsed, event);
    }
}

#[test]
fn events_are_tagged_by_name() {
    let value = serde_json::to_value(started(&key("plan"), 1)).unwrap();
    assert_eq!(
        value,
        json!({
            "event": "NodeStarted",
            "key": { "node": "plan", "pass": 1 },
            "try": 1,
            "pid": 4001,
            "pid_start_time": 123456
        })
    );
    assert_eq!(
        serde_json::to_value(Event::Created).unwrap(),
        json!({ "event": "Created" })
    );
}

#[test]
fn node_keys_have_a_stable_string_form() {
    let plain = key("triage");
    assert_eq!(plain.to_string(), "triage#1");
    assert_eq!(plain.branch_label(), "root");
    let nested = NodeKey::new("write", 2)
        .in_branch("plan", 0)
        .in_branch("items", 3);
    assert_eq!(nested.to_string(), "write[plan=0][items=3]#2");
    assert_eq!(nested.branch_label(), "plan-0.items-3");
    for key in [plain, nested] {
        assert_eq!(key.to_string().parse::<NodeKey>().unwrap(), key);
    }
    for bad in [
        "", "triage", "#1", "a[b]#1", "a[=1]#1", "a[b=x]#1", "a#x", "a[b=1",
    ] {
        assert!(bad.parse::<NodeKey>().is_err(), "{bad}");
    }
}

/// Counts every call so a test can see exactly how `append` writes.
#[derive(Default)]
struct Recorder {
    bytes: Vec<u8>,
    write_alls: usize,
    syncs: usize,
    synced_len: usize,
}

impl Write for Recorder {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        self.write_alls += 1;
        self.bytes.extend_from_slice(buf);
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl SyncWrite for Recorder {
    fn sync_data(&mut self) -> io::Result<()> {
        self.syncs += 1;
        self.synced_len = self.bytes.len();
        Ok(())
    }
}

#[test]
fn append_is_one_line_one_write_and_one_sync() {
    let mut recorder = Recorder::default();
    let event = finished(&key("plan"), 1, json!({ "ok": true }), 0.1);
    append(&mut recorder, &event).unwrap();
    assert_eq!(recorder.write_alls, 1);
    assert_eq!(recorder.syncs, 1);
    assert_eq!(
        recorder.synced_len,
        recorder.bytes.len(),
        "synced after the write"
    );
    let text = String::from_utf8(recorder.bytes).unwrap();
    assert_eq!(text, event.to_line());
    assert_eq!(text.lines().count(), 1);
}

#[test]
fn append_to_a_real_file_reads_back() {
    let mut file = tempfile::tempfile().unwrap();
    for event in every_event() {
        append(&mut file, &event).unwrap();
    }
    file.rewind().unwrap();
    let mut text = String::new();
    file.read_to_string(&mut text).unwrap();
    let parsed = parse_log(&text).unwrap();
    assert!(!parsed.dropped_tail);
    assert_eq!(parsed.valid_len, text.len());
    assert_eq!(parsed.events, every_event());
}

fn log(events: &[Event]) -> String {
    events.iter().map(Event::to_line).collect()
}

fn parsed(events: Vec<Event>, dropped_tail: bool, valid_len: usize) -> ParsedLog {
    ParsedLog {
        events,
        dropped_tail,
        valid_len,
    }
}

#[test]
fn a_truncated_last_line_is_dropped_and_reported() {
    let events = vec![Event::Created, Event::Queued];
    let full = log(&events);
    let tail = finished(&key("plan"), 1, json!({}), 0.0).to_line();
    let text = format!("{full}{}", &tail[..tail.len() / 2]);
    assert_eq!(
        parse_log(&text).unwrap(),
        parsed(events.clone(), true, full.len())
    );
    // A complete log drops nothing.
    assert_eq!(
        parse_log(&full).unwrap(),
        parsed(events.clone(), false, full.len())
    );
    assert_eq!(parse_log("").unwrap(), parsed(Vec::new(), false, 0));
    // A last line with complete JSON but no newline is still an unfinished write: dropped.
    let unterminated = full.trim_end();
    assert_eq!(
        parse_log(unterminated).unwrap(),
        parsed(vec![Event::Created], true, Event::Created.to_line().len())
    );
    // A crash inside a multi-byte character leaves bytes that are not UTF-8; still just a tail.
    let mut bytes = full.clone().into_bytes();
    bytes.extend_from_slice(&"{\"event\":\"é".as_bytes()[..11]);
    assert_eq!(parse_log(&bytes).unwrap(), parsed(events, true, full.len()));
}

#[test]
fn a_bad_middle_line_is_an_error() {
    let text = format!(
        "{}{{\"event\": \"Nope\"}}\n{}",
        Event::Created.to_line(),
        Event::Queued.to_line()
    );
    let error = parse_log(&text).unwrap_err();
    assert_eq!(error.line, 2);
}

#[test]
fn a_bad_terminated_last_line_is_dropped_like_a_crash_tail() {
    let good = Event::Created.to_line();
    let text = format!("{good}{{\"event\": \"Nope\"}}\n");
    let parsed = parse_log(&text).unwrap();
    assert_eq!(parsed.events, vec![Event::Created]);
    assert!(parsed.dropped_tail);
    assert_eq!(parsed.valid_len, good.len());
    // Half a line followed by a newline is a torn last line too.
    let tail = Event::Queued.to_line();
    let text = format!("{good}{}\n", &tail[..tail.len() / 2]);
    let parsed = parse_log(&text).unwrap();
    assert_eq!(parsed.events, vec![Event::Created]);
    assert!(parsed.dropped_tail);
    assert_eq!(parsed.valid_len, good.len());
}

#[test]
fn repair_after_a_crash_mid_line_lets_appends_continue() {
    let mut file = tempfile::tempfile().unwrap();
    append(&mut file, &Event::Created).unwrap();
    append(&mut file, &Event::Queued).unwrap();
    let tail = finished(&key("plan"), 1, json!({}), 0.0).to_line();
    file.write_all(&tail.as_bytes()[..tail.len() / 2]).unwrap();

    let repaired = repair(&mut file).unwrap();
    assert_eq!(repaired.events, vec![Event::Created, Event::Queued]);
    assert!(repaired.dropped_tail);
    assert_eq!(file.metadata().unwrap().len(), repaired.valid_len as u64);

    let plan = key("plan");
    append(&mut file, &started(&plan, 1)).unwrap();
    file.rewind().unwrap();
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).unwrap();
    assert_eq!(
        parse_log(&bytes).unwrap(),
        parsed(
            vec![Event::Created, Event::Queued, started(&plan, 1)],
            false,
            bytes.len()
        )
    );
    // A second repair of a clean log changes nothing.
    let again = repair(&mut file).unwrap();
    assert!(!again.dropped_tail);
    assert_eq!(file.metadata().unwrap().len(), bytes.len() as u64);
}

#[test]
fn repair_leaves_a_damaged_log_alone() {
    let mut file = tempfile::tempfile().unwrap();
    let text = format!("{{\"event\": \"Nope\"}}\n{}half", Event::Created.to_line());
    file.write_all(text.as_bytes()).unwrap();
    assert!(matches!(repair(&mut file), Err(RepairError::Log(_))));
    assert_eq!(file.metadata().unwrap().len(), text.len() as u64);
}

#[test]
fn replay_of_a_successful_run() {
    let triage = key("triage");
    let write = key("write");
    let state = replay(&[
        Event::Created,
        Event::Queued,
        started(&triage, 1),
        finished(&triage, 1, json!({ "mode": "planned" }), 0.5),
        Event::RouteTaken {
            from: triage.clone(),
            to: "write".to_string(),
            pass: 1,
        },
        started(&write, 1),
        finished(&write, 1, json!({ "summary": "done" }), 1.25),
        Event::Ended {
            state: EndState::Succeeded,
            failure: None,
            note: None,
        },
    ]);
    assert_eq!(state.lifecycle(), Lifecycle::Ended(EndState::Succeeded));
    assert!(state.running.is_empty());
    assert_eq!(state.finished.len(), 2);
    assert!(state.finished.iter().all(|f| f.had_start && f.succeeded()));
    assert_eq!(state.cost_usd, 1.75);
    assert_eq!(state.routes.len(), 1);
    assert_eq!(state.passes.get("write"), Some(&1));
    assert_eq!(state.ignored_after_end, 0);
}

#[test]
fn replay_tracks_lifecycle_before_any_node() {
    assert_eq!(replay(&[]).lifecycle(), Lifecycle::New);
    assert_eq!(replay(&[Event::Created]).lifecycle(), Lifecycle::Created);
    assert_eq!(
        replay(&[Event::Created, Event::Queued]).lifecycle(),
        Lifecycle::Queued
    );
}

#[test]
fn replay_of_a_failed_run_with_a_retry() {
    let build = key("build");
    let state = replay(&[
        Event::Created,
        started(&build, 1),
        failed(&build, 1, FailureReason::AgentExitedNonzero),
        started(&build, 2),
        failed(&build, 2, FailureReason::AgentExitedNonzero),
        Event::Ended {
            state: EndState::Failed,
            failure: Some(Failure::new(
                FailureReason::AgentExitedNonzero,
                Some(build.clone()),
                "",
            )),
            note: None,
        },
    ]);
    assert_eq!(state.lifecycle(), Lifecycle::Ended(EndState::Failed));
    assert_eq!(state.finished.len(), 2);
    assert_eq!(state.last_finish(&build).unwrap().try_number, 2);
    assert!(!state.last_finish(&build).unwrap().succeeded());
    assert_eq!(state.cost_usd, 0.5);
    let (_, failure) = state.ended.as_ref().unwrap();
    assert_eq!(
        failure.as_ref().unwrap().reason,
        FailureReason::AgentExitedNonzero
    );
}

#[test]
fn replay_running_node_keeps_its_try_and_pid() {
    let plan = key("plan");
    let state = replay(&[Event::Created, started(&plan, 2)]);
    assert_eq!(state.lifecycle(), Lifecycle::Running);
    assert_eq!(
        state.running.get(&plan),
        Some(&RunningNode {
            try_number: 2,
            pid: 4002,
            pid_start_time: 123_456
        })
    );
}

#[test]
fn replay_of_gates() {
    let plan = key("plan");
    let opened = replay(&[
        Event::Created,
        Event::GateOpened {
            key: plan.clone(),
            question: "Go?".to_string(),
            person_only: false,
        },
    ]);
    assert_eq!(
        opened.open_gates.get(&plan).map(String::as_str),
        Some("Go?")
    );
    let closed = replay(&[
        Event::Created,
        Event::GateOpened {
            key: plan.clone(),
            question: "Go?".to_string(),
            person_only: false,
        },
        Event::GateClosed {
            key: plan,
            by: "person".to_string(),
            edit: None,
            comment: Some("fine".to_string()),
        },
    ]);
    assert!(closed.open_gates.is_empty());
    assert_eq!(closed.closed_gates.len(), 1);
    assert_eq!(closed.closed_gates[0].comment.as_deref(), Some("fine"));
}

#[test]
fn replay_of_fan_out_branches_and_merge() {
    let plan = key("plan");
    let first = NodeKey::new("write", 1).in_branch("plan", 0);
    let second = NodeKey::new("write", 1).in_branch("plan", 1);
    let state = replay(&[
        Event::Created,
        started(&plan, 1),
        finished(&plan, 1, json!({ "items": ["a", "b"] }), 0.0),
        started(&first, 1),
        started(&second, 1),
        finished(&first, 1, json!({ "ok": 1 }), 0.1),
        Event::BranchMerged {
            join: "collect".to_string(),
            branch: first.branch.clone(),
            sha: "aaa".to_string(),
        },
    ]);
    assert_eq!(state.running.keys().collect::<Vec<_>>(), vec![&second]);
    assert!(state.last_finish(&first).unwrap().succeeded());
    assert_eq!(
        state.merged,
        vec![MergedBranch {
            join: "collect".to_string(),
            branch: vec![("plan".to_string(), 0)],
            sha: "aaa".to_string(),
        }]
    );
}

#[test]
fn replay_of_loops_counts_passes() {
    let review = key("review");
    let state = replay(&[
        Event::Created,
        started(&review, 1),
        finished(&review, 1, json!({ "verdict": "changes" }), 0.0),
        Event::RouteTaken {
            from: review.clone(),
            to: "fix".to_string(),
            pass: 1,
        },
        Event::RouteTaken {
            from: key("fix"),
            to: "review".to_string(),
            pass: 2,
        },
        started(&NodeKey::new("review", 2), 1),
    ]);
    assert_eq!(state.passes.get("review"), Some(&2));
    assert_eq!(state.passes.get("fix"), Some(&1));
    assert_eq!(state.routes.len(), 2);
}

#[test]
fn replay_of_pause_halt_and_resume() {
    let paused = replay(&[Event::Created, Event::Paused]);
    assert_eq!(paused.lifecycle(), Lifecycle::Paused);
    let halted = replay(&[Event::Created, Event::Paused, Event::Halted]);
    assert_eq!(halted.lifecycle(), Lifecycle::Halted);
    let resumed = replay(&[Event::Created, Event::Halted, Event::Resumed]);
    assert!(!resumed.paused && !resumed.halted);
    assert_eq!(resumed.lifecycle(), Lifecycle::Created);
}

#[test]
fn replay_of_held_then_resumed() {
    let check = key("check");
    let other = key("other");
    let failure = Failure::new(
        FailureReason::CheckNoVerdict,
        Some(check.clone()),
        "tests: timed out",
    );
    let held = |key: &NodeKey| Event::Held {
        key: key.clone(),
        failure: failure.clone(),
    };
    let base = vec![
        Event::Created,
        started(&check, 1),
        finished(&check, 1, json!({ "verdict": "no_verdict" }), 0.0),
        held(&check),
    ];
    let state = replay(&base);
    assert_eq!(state.held.len(), 1);
    assert_eq!(state.held[&check], failure);
    assert_eq!(
        state.lifecycle(),
        Lifecycle::Running,
        "a hold is not an end"
    );
    assert!(state.ended.is_none());

    let line = held(&check).to_line();
    assert!(line.contains("\"event\":\"Held\""), "{line}");
    assert!(line.contains("check_no_verdict"), "{line}");

    let mut resumed = base.clone();
    resumed.push(Event::Resumed);
    assert!(
        replay(&resumed).held.is_empty(),
        "a resume clears every hold"
    );

    let mut rerun = base;
    rerun.push(held(&other));
    rerun.push(started(&check, 2));
    let state = replay(&rerun);
    assert_eq!(
        state.held.keys().collect::<Vec<_>>(),
        vec![&other],
        "a new try of a held key clears only its hold"
    );
}

#[test]
fn replay_of_interrupted_then_resumed() {
    let a = key("a");
    let b = key("b");
    let state = replay(&[
        Event::Created,
        started(&a, 1),
        started(&b, 1),
        Event::Interrupted {
            keys: vec![a.clone(), b.clone()],
        },
    ]);
    assert!(state.running.is_empty());
    assert!(state.finished.is_empty(), "interrupted is not finished");
    assert_eq!(state.interrupted.len(), 2);
    assert_eq!(state.interrupted[&a].as_ref().unwrap().pid, 4001);

    let resumed = replay(&[
        Event::Created,
        started(&a, 1),
        started(&b, 1),
        Event::Interrupted {
            keys: vec![a.clone(), b.clone()],
        },
        Event::Resumed,
        started(&a, 2),
    ]);
    assert_eq!(resumed.interrupted.keys().collect::<Vec<_>>(), vec![&b]);
    assert_eq!(resumed.running[&a].try_number, 2);
}

fn ended(end: EndState, failure: Option<Failure>) -> Event {
    Event::Ended {
        state: end,
        failure,
        note: None,
    }
}

fn run_failure(key: &NodeKey) -> Failure {
    Failure::new(
        FailureReason::AgentExitedNonzero,
        Some(key.clone()),
        "exit 2",
    )
}

#[test]
fn replay_of_a_cancelled_run_keeps_costs_and_ignores_the_rest() {
    let plan = key("plan");
    let write = key("write");
    let state = replay(&[
        Event::Created,
        started(&plan, 1),
        Event::Cancelled,
        // The cancelled try reports its cost: applied, lifecycle unchanged.
        finished(&plan, 1, json!({}), 9.0),
        ended(EndState::Succeeded, None),
        started(&write, 1),
        Event::Resumed,
    ]);
    assert_eq!(state.lifecycle(), Lifecycle::Cancelled);
    assert_eq!(state.finished.len(), 1);
    assert!(state.finished[0].had_start);
    assert!(state.running.is_empty());
    assert_eq!(state.cost_usd, 9.0);
    assert!(state.ended.is_none());
    assert_eq!(state.ignored_after_end, 3);
}

#[test]
fn replay_of_a_succeeded_run_keeps_late_costs_and_ignores_the_rest() {
    let plan = key("plan");
    let state = replay(&[
        Event::Created,
        started(&plan, 1),
        finished(&plan, 1, json!({}), 1.0),
        ended(EndState::Succeeded, None),
        finished(&plan, 2, json!({}), 0.5),
        Event::Cancelled,
        started(&plan, 3),
    ]);
    assert_eq!(state.lifecycle(), Lifecycle::Ended(EndState::Succeeded));
    assert_eq!(state.cost_usd, 1.5);
    assert!(!state.cancelled);
    assert!(state.running.is_empty());
    assert_eq!(state.ignored_after_end, 2);
}

#[test]
fn replay_of_a_failed_run_then_retry_step_then_success() {
    let plan = key("plan");
    let events = [
        Event::Created,
        started(&plan, 1),
        failed(&plan, 1, FailureReason::AgentExitedNonzero),
        ended(EndState::Failed, Some(run_failure(&plan))),
    ];
    let failed_state = replay(&events);
    assert_eq!(failed_state.lifecycle(), Lifecycle::Ended(EndState::Failed));
    assert!(!failed_state.is_over(), "a failed run stays active");

    // Retry step reruns the failed key in the same attempt: the run is live again.
    let mut retried = events.to_vec();
    retried.push(started(&plan, 2));
    let state = replay(&retried);
    assert_eq!(state.lifecycle(), Lifecycle::Running);
    assert!(state.ended.is_none());
    assert_eq!(state.running[&plan].try_number, 2);

    retried.push(finished(&plan, 2, json!({ "ok": true }), 1.0));
    retried.push(ended(EndState::Succeeded, None));
    let state = replay(&retried);
    assert_eq!(state.lifecycle(), Lifecycle::Ended(EndState::Succeeded));
    assert!(state.last_finish(&plan).unwrap().succeeded());
    assert_eq!(state.cost_usd, 1.25);
    assert_eq!(state.ignored_after_end, 0);

    // Retry step fresh reloads the definition first, which also makes the run live.
    let mut fresh = events.to_vec();
    fresh.push(Event::DefinitionReloaded { rev: 1 });
    let state = replay(&fresh);
    assert!(state.ended.is_none());
    assert_eq!(state.definition_rev, Some(1));
}

#[test]
fn replay_of_a_failed_run_then_cancelled_closes_it_out() {
    let plan = key("plan");
    let state = replay(&[
        Event::Created,
        started(&plan, 1),
        failed(&plan, 1, FailureReason::AgentExitedNonzero),
        ended(EndState::Failed, Some(run_failure(&plan))),
        Event::Cancelled,
        started(&plan, 2),
    ]);
    assert_eq!(state.lifecycle(), Lifecycle::Cancelled);
    assert!(state.is_over());
    assert!(state.running.is_empty());
    assert_eq!(state.ignored_after_end, 1);
}

#[test]
fn replay_records_the_definition_revision() {
    assert_eq!(replay(&[Event::Created]).definition_rev, None);
    let state = replay(&[
        Event::Created,
        Event::DefinitionReloaded { rev: 1 },
        Event::DefinitionReloaded { rev: 3 },
    ]);
    assert_eq!(state.definition_rev, Some(3));
}

#[test]
fn replay_never_invents_state() {
    let plan = key("plan");
    // A finish with no start is still recorded as finished, marked as such.
    let state = replay(&[Event::Created, finished(&plan, 1, json!({}), 0.5)]);
    assert_eq!(state.finished.len(), 1);
    assert!(!state.finished[0].had_start);
    assert_eq!(state.cost_usd, 0.5);
    // A finish of another try leaves the running try alone.
    let state = replay(&[
        Event::Created,
        started(&plan, 2),
        finished(&plan, 1, json!({}), 0.0),
    ]);
    assert_eq!(state.running[&plan].try_number, 2);
    assert!(!state.finished[0].had_start);
    // An interrupted key that was not running is recorded with no try.
    let state = replay(&[
        Event::Created,
        Event::Interrupted {
            keys: vec![plan.clone()],
        },
    ]);
    assert_eq!(state.interrupted.get(&plan), Some(&None));
}

const RUN_ID: &str = "01928c4e-7b3a-7c2d-9e4f-0123456789ab";

fn run_toml() -> RunToml {
    RunToml {
        schema: RUN_SCHEMA,
        id: RUN_ID.to_string(),
        workflow: "pr-ship".to_string(),
        layer: "shipped".to_string(),
        subject: RunSubject::Task {
            id: "task-1".to_string(),
        },
        task_id: "task-1".to_string(),
        created: "2026-11-11T10:00:00Z".to_string(),
        started_by: StartedBy::TreeRun,
        parent: None,
        lane: None,
        unattended: None,
        origin: None,
        tree: None,
        definitions: None,
        env: Vec::new(),
        lane_dirs: Default::default(),
        todo: Some(TodoRef {
            index: 0,
            name: "implement".to_string(),
        }),
        repos: Vec::new(),
        inputs: vec![
            RecordedInput {
                name: "goal".to_string(),
                source: "task.goal".to_string(),
                value: Some(InputValue::Text("ship it".to_string())),
            },
            RecordedInput {
                name: "artifacts".to_string(),
                source: "task.artifacts".to_string(),
                value: Some(InputValue::List(vec!["/t/a.md".to_string()])),
            },
            RecordedInput {
                name: "ship".to_string(),
                source: "task.merge_is_ship".to_string(),
                value: Some(InputValue::Bool(true)),
            },
            RecordedInput {
                name: "pr".to_string(),
                source: "task.pr".to_string(),
                value: None,
            },
        ],
        attempts: vec![
            Attempt {
                n: 1,
                created: "2026-11-11T10:00:00Z".to_string(),
                definition_hash: "h1".to_string(),
                definition_commit: Some(COMMIT.to_string()),
                worktree: "/w/1".to_string(),
                branch: "run/1".to_string(),
                git_dir: Some("/repo/.git/worktrees/1".to_string()),
                loop_bound: Some(7),
                trees: Vec::new(),
                bongos_version: None,
            },
            Attempt {
                n: 2,
                created: "2026-11-11T11:00:00Z".to_string(),
                definition_hash: "h2".to_string(),
                definition_commit: None,
                worktree: "/w/2".to_string(),
                branch: "run/2".to_string(),
                git_dir: None,
                loop_bound: None,
                trees: Vec::new(),
                bongos_version: None,
            },
        ],
        test_mode: false,
        pass_limits: Vec::new(),
        node_tiers: Vec::new(),
    }
}

fn two_repository_run() -> RunToml {
    let mut run = run_toml();
    run.repos = vec![RepoTree {
        repo: "docs".to_string(),
        path: "/t/docs-task".into(),
        branch: "task-1".to_string(),
    }];
    run.attempts[1].trees = vec![
        RepoTree {
            repo: "app".to_string(),
            path: "/w/2".into(),
            branch: "run/2".to_string(),
        },
        RepoTree {
            repo: "docs".to_string(),
            path: "/w/2-docs".into(),
            branch: "run/2".to_string(),
        },
    ];
    run
}

#[test]
fn the_trees_of_a_run_in_two_repositories_round_trip() {
    let run = two_repository_run();
    let text = run.to_toml();
    assert!(text.contains("repo = \"docs\""), "{text}");
    assert_eq!(RunToml::parse(&text).unwrap(), run);
}

#[test]
fn a_run_in_one_repository_writes_no_trees_and_an_old_record_reads_with_none() {
    let run = run_toml();
    let text = run.to_toml();
    for written in ["[[attempts.trees]]", "trees = ", "[[repos]]", "repos = "] {
        assert!(!text.contains(written), "{written}: {text}");
    }
    let parsed = RunToml::parse(&text).unwrap();
    assert!(parsed.repos.is_empty());
    assert!(
        parsed
            .attempts
            .iter()
            .all(|attempt| attempt.trees.is_empty())
    );
}

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

#[test]
fn run_toml_round_trips() {
    let run = run_toml();
    let text = run.to_toml();
    assert!(text.contains("started_by = \"tree-run\""), "{text}");
    assert_eq!(RunToml::parse(&text).unwrap(), run);
    assert_eq!(run.current_attempt().unwrap().n, 2);
}

#[test]
fn an_old_run_toml_started_by_kyle_loads_as_a_person() {
    let mut run = run_toml();
    run.started_by = StartedBy::Person;
    let old = run
        .to_toml()
        .replace("started_by = \"person\"", "started_by = \"kyle\"");
    assert!(old.contains("started_by = \"kyle\""), "{old}");
    assert_eq!(RunToml::parse(&old).unwrap(), run);
}

#[test]
fn a_new_run_toml_writes_started_by_person() {
    let mut run = run_toml();
    run.started_by = StartedBy::Person;
    let text = run.to_toml();
    assert!(text.contains("started_by = \"person\""), "{text}");
    assert!(!text.contains("kyle"), "{text}");
}

#[test]
fn run_toml_refuses_a_bad_id_or_schema() {
    let mut run = run_toml();
    run.id = "not-a-uuid".to_string();
    assert!(matches!(
        RunToml::parse(&run.to_toml()),
        Err(RunTomlError::Id(_))
    ));
    let mut run = run_toml();
    run.schema = 2;
    assert!(matches!(
        RunToml::parse(&run.to_toml()),
        Err(RunTomlError::Schema(2))
    ));
}

#[test]
fn uuid_v7_shape() {
    assert!(is_uuid_v7(RUN_ID));
    assert!(is_uuid_v7("01928C4E-7B3A-7C2D-BE4F-0123456789AB"));
    // Version 4, wrong variant, missing hyphen, wrong length.
    assert!(!is_uuid_v7("01928c4e-7b3a-4c2d-9e4f-0123456789ab"));
    assert!(!is_uuid_v7("01928c4e-7b3a-7c2d-1e4f-0123456789ab"));
    assert!(!is_uuid_v7("01928c4e7b3a-7c2d-9e4f-0123456789abc"));
    assert!(!is_uuid_v7("01928c4e-7b3a-7c2d-9e4f-0123456789a"));
}

#[test]
fn a_landing_run_writes_started_by_landing() {
    let mut run = run_toml();
    run.started_by = StartedBy::Landing;
    let text = run.to_toml();
    assert!(text.contains("started_by = \"landing\""), "{text}");
    assert_eq!(
        RunToml::parse(&text).unwrap().started_by,
        StartedBy::Landing
    );
}

#[test]
fn an_old_run_toml_parses_with_no_origin_and_writes_none() {
    let text = run_toml().to_toml();
    assert!(!text.contains("origin"), "{text}");
    assert_eq!(RunToml::parse(&text).unwrap().origin, None);
}

#[test]
fn a_trigger_run_keeps_its_origin_and_unattended_source() {
    let mut run = run_toml();
    run.started_by = StartedBy::Trigger;
    run.unattended = Some(UnattendedChoice {
        value: false,
        source: UnattendedSource::Trigger,
    });
    run.origin = Some(RunOrigin {
        trigger: "nightly-check".to_string(),
        item: None,
    });
    let text = run.to_toml();
    assert!(text.contains("started_by = \"trigger\""), "{text}");
    assert!(text.contains("source = \"trigger\""), "{text}");
    assert!(text.contains("trigger = \"nightly-check\""), "{text}");
    assert!(!text.contains("item"), "{text}");
    assert_eq!(RunToml::parse(&text).unwrap(), run);
}

#[test]
fn the_definition_commit_is_written_only_when_there_is_one() {
    let text = run_toml().to_toml();
    assert_eq!(text.matches("definition_commit").count(), 1, "{text}");
    assert!(
        text.contains(&format!("definition_commit = \"{COMMIT}\"")),
        "{text}"
    );
    // A record from before the field reads with none.
    let old = text.replace(&format!("definition_commit = \"{COMMIT}\"\n"), "");
    let parsed = RunToml::parse(&old).unwrap();
    assert!(
        parsed
            .attempts
            .iter()
            .all(|a| a.definition_commit.is_none())
    );
}

#[test]
fn the_git_directory_is_written_only_when_there_is_one() {
    let text = run_toml().to_toml();
    assert_eq!(text.matches("git_dir").count(), 1, "{text}");
    // A record from before the field reads with none, and writes none back.
    let old = text.replace("git_dir = \"/repo/.git/worktrees/1\"\n", "");
    let parsed = RunToml::parse(&old).unwrap();
    assert!(parsed.attempts.iter().all(|a| a.git_dir.is_none()));
    assert!(!parsed.to_toml().contains("git_dir"));
}

#[test]
fn run_toml_refuses_a_definition_commit_that_is_not_a_commit_id() {
    for bad in [
        "--output=/etc/passwd",
        "main",
        "0123",
        "ABCDEF0123456789ABCDEF0123456789ABCDEF01",
        "",
    ] {
        let mut run = run_toml();
        run.attempts[1].definition_commit = Some(bad.to_string());
        assert!(
            matches!(RunToml::parse(&run.to_toml()), Err(RunTomlError::Commit(2))),
            "{bad}"
        );
    }
    assert!(is_commit_id(COMMIT));
    assert!(is_commit_id(&"a".repeat(64)));
}

#[test]
fn the_loop_bound_is_written_only_when_there_is_one_and_old_records_load() {
    let text = run_toml().to_toml();
    assert_eq!(text.matches("loop_bound").count(), 1, "{text}");
    assert!(text.contains("loop_bound = 7"), "{text}");
    let old = text.replace("loop_bound = 7\n", "");
    let parsed = RunToml::parse(&old).unwrap();
    assert!(parsed.attempts.iter().all(|a| a.loop_bound.is_none()));
    assert_eq!(
        RunToml::parse(&text).unwrap().attempts[0].loop_bound,
        Some(7)
    );
}

#[test]
fn a_project_subject_run_toml_round_trips_with_no_todo_and_an_empty_task_id() {
    let mut run = run_toml();
    run.subject = RunSubject::Project {
        id: "project-1".to_string(),
    };
    run.task_id = String::new();
    run.todo = None;
    run.started_by = StartedBy::Lane;
    run.parent = Some(RUN_ID.to_string());
    run.lane = Some(LaneRef {
        id: "lane-1".to_string(),
        kind: "build".to_string(),
    });
    run.unattended = Some(UnattendedChoice {
        value: true,
        source: UnattendedSource::Lane,
    });
    run.tree = Some(RunTreeRecord::Repository {
        repo: "/repos/app".into(),
        base: "main".to_string(),
        merge_into: Some("integration".to_string()),
    });
    run.definitions = Some("/projects/app/repository/definitions".into());
    run.env = vec![
        crate::EnvEdit::Set {
            name: "CARGO_TARGET_DIR".to_string(),
            value: "/lanes/1/target".to_string(),
        },
        crate::EnvEdit::Unset {
            name: "RUSTC_WRAPPER".to_string(),
        },
    ];
    run.lane_dirs = [("target".to_string(), "/lanes/1/target".into())].into();
    let text = run.to_toml();
    assert!(!text.contains("[todo]"), "{text}");
    assert_eq!(RunToml::parse(&text).unwrap(), run);
    run.tree = Some(RunTreeRecord::Snapshot {
        path: "/snapshots/abc".into(),
    });
    let text = run.to_toml();
    assert!(text.contains("task_id = \"\""), "{text}");
    assert!(text.contains("kind = \"project\""), "{text}");
    assert_eq!(RunToml::parse(&text).unwrap(), run);
    assert_eq!(run.subject.task_id(), None);
    run.tree = Some(RunTreeRecord::Work);
    let text = run.to_toml();
    assert!(text.contains("kind = \"work\""), "{text}");
    assert_eq!(RunToml::parse(&text).unwrap(), run);
}

#[test]
fn an_old_run_toml_with_no_subject_reads_as_its_task() {
    let run = run_toml();
    let text = run.to_toml();
    let start = text.find("[subject]").unwrap();
    let end = start
        + text[start..]
            .find("\n\n")
            .map_or(text.len() - start, |at| at + 2);
    let old = format!("{}{}", &text[..start], &text[end..]);
    assert!(!old.contains("subject"), "{old}");
    let parsed = RunToml::parse(&old).unwrap();
    assert_eq!(
        parsed.subject,
        RunSubject::Task {
            id: "task-1".to_string()
        }
    );
    assert_eq!(parsed, run);
}

#[test]
fn host_and_lane_starts_round_trip() {
    for started_by in [StartedBy::Host, StartedBy::Lane] {
        let mut run = run_toml();
        run.started_by = started_by;
        assert_eq!(
            RunToml::parse(&run.to_toml()).unwrap().started_by,
            started_by
        );
    }
}

fn consent_asked(key: &NodeKey) -> Event {
    Event::ConsentAsked {
        key: key.clone(),
        reason: "bwrap not found".to_string(),
    }
}

fn consent_answered(allowed: bool) -> Event {
    Event::ConsentAnswered {
        allowed,
        by: "person".to_string(),
        at: "2026-01-02T03:04:05Z".to_string(),
    }
}

#[test]
fn replay_of_consent_ask_then_answer_releases_the_held_keys() {
    let first = key("lint");
    let second = key("format");
    let base = vec![
        Event::Created,
        consent_asked(&first),
        consent_asked(&second),
        consent_asked(&first),
    ];
    let state = replay(&base);
    assert_eq!(
        state.consent_pending,
        Some(ConsentPending {
            reason: "bwrap not found".to_string(),
            keys: vec![first.clone(), second.clone()],
        }),
        "a later ask joins the pending one, each key once"
    );
    assert_eq!(state.held.len(), 2);
    assert_eq!(state.held[&first].reason, FailureReason::SandboxRequired);
    assert!(state.finished.is_empty(), "an ask is not a try");
    assert!(state.ended.is_none());

    let mut allowed = base.clone();
    allowed.push(consent_answered(true));
    let state = replay(&allowed);
    assert!(state.held.is_empty(), "allowed keys are ready to start");
    assert!(state.finished.is_empty(), "nothing failed");
    assert_eq!(state.consent_pending, None);
    assert_eq!(
        state.consent_history,
        vec![ConsentAnswer {
            allowed: true,
            by: "person".to_string(),
            at: "2026-01-02T03:04:05Z".to_string(),
        }]
    );

    let mut stopped = base;
    stopped.push(consent_answered(false));
    let state = replay(&stopped);
    assert!(state.held.is_empty());
    assert_eq!(state.consent_pending, None);
    assert_eq!(state.consent_history.len(), 1);
    assert!(!state.consent_history[0].allowed);
    let failed: Vec<_> = state
        .finished
        .iter()
        .map(|finished| {
            let failure = finished.failure.as_ref().unwrap();
            (finished.key.clone(), failure.reason, finished.had_start)
        })
        .collect();
    assert_eq!(
        failed,
        vec![
            (first, FailureReason::SandboxRefused, false),
            (second, FailureReason::SandboxRefused, false),
        ],
        "a stop fails each held key with nothing run"
    );
    assert_eq!(state.cost_usd, 0.0);
}

#[test]
fn a_resume_or_a_new_start_of_the_held_keys_clears_the_pending_ask() {
    let lint = key("lint");
    let format = key("format");
    // Ask, then resume: the resume releases the held key, so nothing is pending and a later
    // answer (which the writer refuses) releases and fails nothing.
    let mut events = vec![Event::Created, consent_asked(&lint), Event::Resumed];
    let state = replay(&events);
    assert_eq!(
        state.consent_pending, None,
        "a resume leaves no ask pending"
    );
    assert!(state.held.is_empty());
    events.push(consent_answered(false));
    let state = replay(&events);
    assert_eq!(state.consent_pending, None);
    assert!(state.finished.is_empty(), "a stale answer fails nothing");
    assert_eq!(state.consent_history.len(), 1);

    // After the resume a new ask is a new one, never joined to the stale one.
    events.push(consent_asked(&format));
    let state = replay(&events);
    assert_eq!(
        state.consent_pending.map(|pending| pending.keys),
        Some(vec![format.clone()])
    );

    // A new start of one held key drops it from the ask; once no held key is left, the ask goes.
    let events = vec![
        Event::Created,
        consent_asked(&lint),
        consent_asked(&format),
        started(&lint, 1),
    ];
    let state = replay(&events);
    assert_eq!(
        state.consent_pending.as_ref().map(|pending| &pending.keys),
        Some(&vec![format.clone()])
    );
    let mut events = events;
    events.push(started(&format, 1));
    assert_eq!(replay(&events).consent_pending, None);
}

#[test]
fn replay_never_yields_a_grant() {
    let lint = key("lint");
    let events = vec![Event::Created, consent_asked(&lint), consent_answered(true)];
    let state = replay(&events);
    // The state after an allow is the state of a run that never asked, plus the answer in its
    // history: nothing in it says the run may go unsandboxed.
    let mut expected = replay(&[Event::Created]);
    expected.consent_history = state.consent_history.clone();
    assert_eq!(state, expected);

    // The next unsandboxed start asks again, and replay shows it pending again.
    let mut again = events;
    again.push(consent_asked(&lint));
    let state = replay(&again);
    assert_eq!(
        state.consent_pending.map(|pending| pending.keys),
        Some(vec![lint.clone()])
    );
    assert_eq!(state.held[&lint].reason, FailureReason::SandboxRequired);
}

#[test]
fn a_log_without_consent_events_has_no_consent_state() {
    let empty = RunState::default();
    assert_eq!(empty.consent_pending, None);
    assert!(empty.consent_history.is_empty());

    let plan = key("plan");
    let events = vec![
        Event::Created,
        started(&plan, 1),
        finished(&plan, 1, json!({ "done": true }), 0.5),
        Event::Held {
            key: plan.clone(),
            failure: Failure::new(FailureReason::CheckNoVerdict, Some(plan.clone()), "x"),
        },
        Event::Resumed,
    ];
    let state = replay(&events);
    assert_eq!(state.consent_pending, None);
    assert!(state.consent_history.is_empty());
    assert_eq!(state.finished.len(), 1);
    assert!(state.held.is_empty());
}

#[test]
fn graph_edits_events_round_trip_and_replay_to_what_a_later_node_reads() {
    let plan = key("plan");
    let landed = |change: &str, commit: &str, created: &[(&str, &str)]| Event::GraphEditsLanded {
        key: plan.clone(),
        project: "p-1".to_string(),
        change_id: change.to_string(),
        commit: commit.to_string(),
        created: created
            .iter()
            .map(|(name, id)| (name.to_string(), id.to_string()))
            .collect(),
    };
    let submitted = |change: &str| Event::GraphEditsSubmitted {
        key: plan.clone(),
        project: "p-1".to_string(),
        change_id: change.to_string(),
    };
    let events = vec![
        Event::Created,
        started(&plan, 1),
        submitted("c-1"),
        submitted("c-1"),
        landed("c-1", "commit-1", &[("api", "t-1")]),
        submitted("c-2"),
    ];
    for event in &events {
        let parsed: Event = serde_json::from_str(event.to_line().trim_end()).unwrap();
        assert_eq!(&parsed, event);
    }

    let state = replay(&events);
    // Still landing: the key runs, with its second change submitted.
    assert!(state.running.contains_key(&plan));
    assert_eq!(
        state.graph_edits_submitted[&plan],
        vec![("p-1".to_string(), "c-2".to_string())]
    );
    assert_eq!(state.graph_edits["plan"].commit, "commit-1");
    // Since the key's last finish both changes were submitted, the landed one too.
    assert_eq!(
        state.graph_edits_since_finish[&plan],
        vec![
            ("p-1".to_string(), "c-1".to_string()),
            ("p-1".to_string(), "c-2".to_string())
        ]
    );
    // A rerun of the try (a crash before its finish) keeps them.
    let rerun = replay(&[events.clone(), vec![started(&plan, 2)]].concat());
    assert_eq!(rerun.graph_edits_since_finish[&plan].len(), 2);

    let mut events = events;
    events.push(landed("c-2", "commit-2", &[("ui", "t-2")]));
    events.push(finished(&plan, 1, json!({ "summary": "ok" }), 0.0));
    let state = replay(&events);
    assert!(state.graph_edits_submitted.is_empty());
    assert!(state.graph_edits_since_finish.is_empty());
    assert!(state.running.is_empty());
    let edits = &state.graph_edits["plan"];
    assert_eq!(edits.project, "p-1");
    assert_eq!(edits.commit, "commit-2");
    assert_eq!(
        edits.created.iter().collect::<Vec<_>>(),
        [
            (&"api".to_string(), &"t-1".to_string()),
            (&"ui".to_string(), &"t-2".to_string())
        ]
    );
}

#[test]
fn graph_edits_staged_and_ending_serialize_like_their_siblings() {
    let staged = Event::GraphEditsStaged {
        key: key("plan"),
        try_number: 2,
        created: [("api".to_string(), "t-1".to_string())].into(),
    };
    let line = staged.to_line();
    assert!(line.contains(r#""event":"GraphEditsStaged""#), "{line}");
    assert!(line.contains(r#""try":2"#), "{line}");
    let none = Event::Ending { change_id: None };
    assert_eq!(none.to_line(), "{\"event\":\"Ending\"}\n");
    let some = Event::Ending {
        change_id: Some("c-1".to_string()),
    };
    assert_eq!(
        some.to_line(),
        "{\"event\":\"Ending\",\"change_id\":\"c-1\"}\n"
    );
    let bare = Event::GraphEditsStaged {
        key: key("plan"),
        try_number: 1,
        created: Default::default(),
    };
    assert!(!bare.to_line().contains("created"));
    for event in [staged, none, some, bare] {
        let parsed: Event = serde_json::from_str(event.to_line().trim_end()).unwrap();
        assert_eq!(parsed, event);
    }
}

#[test]
fn staged_ids_are_read_by_later_nodes_and_kept_per_try() {
    let plan = key("plan");
    let events = vec![
        Event::Created,
        started(&plan, 1),
        Event::GraphEditsStaged {
            key: plan.clone(),
            try_number: 1,
            created: [("api".to_string(), "t-1".to_string())].into(),
        },
        finished(&plan, 1, json!({ "summary": "ok" }), 0.0),
    ];
    let state = replay(&events);
    assert_eq!(state.graph_edits["plan"].created["api"], "t-1");
    assert_eq!(
        state.graph_edits_staged,
        [StagedGraphEdits {
            key: plan,
            try_number: 1,
            created: [("api".to_string(), "t-1".to_string())].into(),
        }]
    );
    assert_eq!(state.ending, None);
}

#[test]
fn ending_is_set_by_ending_and_cleared_only_by_ended() {
    let plan = key("plan");
    let mut events = vec![
        Event::Created,
        started(&plan, 1),
        finished(&plan, 1, json!({ "summary": "ok" }), 0.0),
        Event::Ending { change_id: None },
    ];
    let state = replay(&events);
    assert_eq!(state.ending, Some(None));
    assert_eq!(state.lifecycle(), Lifecycle::Running);

    // A later `Ending` with its change replaces `None`; one without never drops the change.
    events.push(Event::Ending {
        change_id: Some("c-1".to_string()),
    });
    events.push(Event::Ending { change_id: None });
    // Nothing but `Ended` clears it: not a resume, an interruption, a hand-over or a gate.
    events.push(Event::Resumed);
    events.push(Event::Interrupted { keys: Vec::new() });
    events.push(Event::HandedOver { to_pid: 7 });
    events.push(Event::GateOpened {
        key: key("gate"),
        question: "ok?".to_string(),
        person_only: false,
    });
    events.push(Event::GateClosed {
        key: key("gate"),
        by: "kyle".to_string(),
        edit: None,
        comment: None,
    });
    let state = replay(&events);
    assert_eq!(state.ending, Some(Some("c-1".to_string())));
    assert_eq!(state.ending_changes, ["c-1"]);

    events.push(Event::Ended {
        state: EndState::Failed,
        failure: None,
        note: None,
    });
    let state = replay(&events);
    assert_eq!(state.ending, None);
    // The changes an `Ending` named are kept, so a landed one is never made again.
    assert_eq!(state.ending_changes, ["c-1"]);

    // A retry step reaches the end again: a new `Ending` for a new change.
    events.push(started(&plan, 2));
    events.push(finished(&plan, 2, json!({ "summary": "ok" }), 0.0));
    events.push(Event::Ending { change_id: None });
    events.push(Event::Ending {
        change_id: Some("c-2".to_string()),
    });
    events.push(Event::Ended {
        state: EndState::Succeeded,
        failure: None,
        note: None,
    });
    let state = replay(&events);
    assert_eq!(state.ending, None);
    assert_eq!(state.ending_changes, ["c-1", "c-2"]);
    assert!(state.is_over());
}

// 48's handover of a run waiting at its end: `HandedOver` after `Ending` keeps the run ending,
// with its change, and never interrupts it, so the process that loads it lands from there.
#[test]
fn a_hand_over_after_ending_keeps_the_run_ending_and_uninterrupted() {
    let plan = key("plan");
    let events = vec![
        Event::Created,
        started(&plan, 1),
        finished(&plan, 1, json!({ "summary": "ok" }), 0.0),
        Event::Ending { change_id: None },
        Event::Ending {
            change_id: Some("c-1".to_string()),
        },
        Event::HandedOver { to_pid: 200 },
    ];
    let state = replay(&events);
    assert_eq!(state.ending, Some(Some("c-1".to_string())));
    assert!(state.interrupted.is_empty());
    assert!(state.running.is_empty());
    assert_eq!(state.lifecycle(), Lifecycle::Running);
}

// An `Ended` note is written only when there is one and is read back into the run state.
#[test]
fn an_ended_note_round_trips_and_is_kept_by_replay() {
    let plain = Event::Ended {
        state: EndState::Succeeded,
        failure: None,
        note: None,
    };
    assert!(!plain.to_line().contains("note"));
    let noted = Event::Ended {
        state: EndState::Succeeded,
        failure: None,
        note: Some("cancel arrived after the graph edits landed".to_string()),
    };
    let line = noted.to_line();
    let read: Event = serde_json::from_str(line.trim_end()).unwrap();
    assert_eq!(read, noted);
    let state = replay(&[Event::Created, noted]);
    assert_eq!(
        state.end_note.as_deref(),
        Some("cancel arrived after the graph edits landed")
    );
    assert_eq!(state.ended, Some((EndState::Succeeded, None)));
}

#[test]
fn an_old_record_without_a_key_replays_with_one() {
    let old = r#"{"event":"Ended","state":"failed","failure":{"reason":"disk_below_floor","node":{"node": "plan", "branch": [], "pass": 1},"detail":"","class":"environment"}}"#;
    let event: Event = serde_json::from_str(old).unwrap();
    let state = replay(&[event]);
    let (_, failure) = state.ended.unwrap();
    assert_eq!(failure.unwrap().key, "environment:disk below floor:plan##");
}

#[test]
fn class_and_key_survive_a_log_round_trip() {
    let plan = key("plan");
    let failure = Failure::new(FailureReason::DiskBelowFloor, Some(plan), "full");
    let event = Event::Ended {
        state: EndState::Failed,
        failure: Some(failure.clone()),
        note: None,
    };
    let text = serde_json::to_string(&event).unwrap();
    let back: Event = serde_json::from_str(&text).unwrap();
    let state = replay(&[back]);
    assert_eq!(state.ended.unwrap().1, Some(failure));
}

const MINIMAL_RUN: &str = r#"
schema = 1
id = "0190a0a0-0000-7000-8000-000000000001"
workflow = "single"
layer = "project"
task_id = ""
created = "2026-01-01T00:00:00Z"
started_by = "person"
"#;

#[test]
fn a_run_toml_without_test_mode_reads_as_a_run_that_is_not_in_test_mode() {
    let run = RunToml::parse(MINIMAL_RUN).unwrap();
    assert!(!run.test_mode);
    assert!(!run.is_test_mode());
    // An ordinary run writes no `test_mode`, so older readers see the file they always did.
    assert!(!run.to_toml().contains("test_mode"));
}

#[test]
fn a_test_mode_run_toml_keeps_its_test_mode_through_a_write_and_a_read() {
    let mut run = RunToml::parse(MINIMAL_RUN).unwrap();
    run.test_mode = true;
    let text = run.to_toml();
    assert!(text.contains("test_mode = true"), "{text}");
    assert!(RunToml::parse(&text).unwrap().is_test_mode());
}

#[test]
fn a_test_mode_refusal_replays_into_the_run_state_and_survives_the_log() {
    let merge = key("merge");
    let refused = Event::TestModeRefused {
        key: merge.clone(),
        what: "merge".to_string(),
        detail: "the run branch was not merged".to_string(),
    };
    let line = refused.to_line();
    let parsed = parse_log(format!("{line}\n")).unwrap();
    assert_eq!(parsed.events, vec![refused.clone()]);
    let events = vec![
        Event::Created,
        started(&merge, 1),
        refused,
        finished(
            &merge,
            1,
            json!({ "result": "merged", "bongos_test_mode": true }),
            0.0,
        ),
    ];
    let state = replay(&events);
    assert_eq!(
        state.test_mode_refusals,
        vec![TestModeRefusal {
            key: merge,
            what: "merge".to_string(),
            detail: "the run branch was not merged".to_string(),
        }]
    );
    assert_eq!(replay(&[Event::Created]).test_mode_refusals, Vec::new());
}

#[test]
fn a_healer_run_is_outside_the_run_limit_and_a_persons_run_is_under_it() {
    assert!(!StartedBy::Healer.counts_toward_run_limit());
    assert!(!StartedBy::Lane.counts_toward_run_limit());
    assert!(!StartedBy::Landing.counts_toward_run_limit());
    assert!(StartedBy::Person.counts_toward_run_limit());
    assert!(StartedBy::Host.counts_toward_run_limit());
}

#[test]
fn an_attempt_without_a_version_omits_the_key_and_reads_back_none() {
    let text = run_toml().to_toml();
    assert!(!text.contains("bongos_version"), "{text}");
    let run = RunToml::parse(&text).unwrap();
    assert!(run.attempts.iter().all(|a| a.bongos_version.is_none()));
}

#[test]
fn an_attempt_version_round_trips() {
    let mut run = run_toml();
    run.attempts[0].bongos_version = Some("0.4.7".to_string());
    let text = run.to_toml();
    assert!(text.contains("bongos_version = \"0.4.7\""), "{text}");
    let back = RunToml::parse(&text).unwrap();
    assert_eq!(back.attempts[0].bongos_version.as_deref(), Some("0.4.7"));
    assert_eq!(back.attempts[1].bongos_version, None);
}

#[test]
fn a_spread_log_round_trips_and_replays() {
    let plan = key("plan");
    let first = NodeKey::new("work", 1).in_branch("plan", 0);
    let second = NodeKey::new("work", 1).in_branch("plan", 1);
    let events = vec![
        Event::Created,
        started(&plan, 1),
        finished(&plan, 1, json!({ "items": ["a", "b"] }), 0.5),
        Event::FanPlaced {
            fan: plan.clone(),
            request: "request-7".to_string(),
            keys: vec![first.clone(), second.clone()],
        },
        Event::FanReturned {
            key: second.clone(),
            reason: "given back".to_string(),
            lost: false,
        },
    ];
    let text: String = events.iter().map(Event::to_line).collect();
    let back: Vec<Event> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(back, events);
    // `lost` is written only when set.
    assert!(
        !events[4].to_line().contains("lost"),
        "{}",
        events[4].to_line()
    );

    let state = replay(&back);
    let placed_try = RunningNode {
        try_number: 1,
        pid: 0,
        pid_start_time: 0,
    };
    assert_eq!(state.running.get(&first), Some(&placed_try));
    assert!(!state.running.contains_key(&second));
    assert_eq!(
        state.placed.get(&first).map(String::as_str),
        Some("request-7")
    );
    assert!(!state.placed.contains_key(&second));
    assert!(state.fans_handled.contains(&plan));
    assert_eq!(state.finished.len(), 1, "a return is no finished try");
    assert_eq!(next_try(&back, &second), 1);
    assert_eq!(next_try(&back, &first), 2);

    // The placed key's finish clears it as any finish does.
    let mut more = back;
    more.push(finished(&first, 1, json!({ "summary": "s" }), 0.0));
    let state = replay(&more);
    assert!(state.running.is_empty());
    assert!(state.placed.is_empty());

    // A kept fan is handled and places nothing.
    let kept = replay(&[
        Event::Created,
        Event::FanKept {
            fan: plan.clone(),
            reason: "no placement seam".to_string(),
        },
    ]);
    assert!(kept.fans_handled.contains(&plan));
    assert!(kept.running.is_empty() && kept.placed.is_empty());
}

fn width_chosen(fan: &NodeKey, width: u32, over: Option<&str>) -> Event {
    Event::FanWidthChosen {
        fan: fan.clone(),
        width,
        over: over.map(str::to_string),
    }
}

fn fan_result(events: &[Event], fan: &NodeKey) -> serde_json::Value {
    replay(events)
        .finished
        .iter()
        .rev()
        .find(|finished| &finished.key == fan)
        .and_then(|finished| finished.result.clone())
        .unwrap()
}

#[test]
fn a_chosen_width_with_over_writes_the_auto_items_into_the_fans_result() {
    let fan = key("split");
    let events = [
        started(&fan, 1),
        finished(&fan, 1, json!({ "items": ["x"], "other": 1 }), 0.0),
        width_chosen(&fan, 3, Some("items")),
    ];
    let result = fan_result(&events, &fan);
    assert_eq!(
        result["items"],
        serde_json::Value::Array(crate::scheduler::auto_fan_values(3))
    );
    assert_eq!(result["other"], json!(1));
    assert_eq!(replay(&events).fan_widths.get(&fan), Some(&3));
}

#[test]
fn a_chosen_width_without_over_leaves_the_result_unchanged() {
    let fan = key("split");
    let events = [
        started(&fan, 1),
        finished(&fan, 1, json!({ "items": ["x"] }), 0.0),
        width_chosen(&fan, 3, None),
    ];
    assert_eq!(fan_result(&events, &fan), json!({ "items": ["x"] }));
}

#[test]
fn the_width_event_round_trips_with_and_without_over() {
    let fan = key("split");
    for over in [Some("items"), None] {
        let event = width_chosen(&fan, 4, over);
        let line = serde_json::to_string(&event).unwrap();
        assert_eq!(line.contains("\"over\""), over.is_some());
        assert_eq!(serde_json::from_str::<Event>(&line).unwrap(), event);
    }
}

#[test]
fn work_ahead_events_round_trip_and_touch_only_their_own_state_fields() {
    let full = Event::ForwardMerged {
        parent: "t-parent".to_string(),
        commits: 2,
        files: vec!["src/a.rs".to_string()],
        conflicts: vec!["src/b.rs".to_string()],
        delayed: Some("uncommitted edits to src/a.rs".to_string()),
        merged_at: "2026-01-02T03:04:05Z".to_string(),
        told_at: Some("2026-01-02T03:05:00Z".to_string()),
    };
    let bare = Event::ForwardMerged {
        parent: "t-parent".to_string(),
        commits: 0,
        files: Vec::new(),
        conflicts: Vec::new(),
        delayed: None,
        merged_at: "2026-01-02T03:04:05Z".to_string(),
        told_at: None,
    };
    assert_eq!(
        bare.to_line(),
        "{\"event\":\"ForwardMerged\",\"parent\":\"t-parent\",\"commits\":0,\
         \"merged_at\":\"2026-01-02T03:04:05Z\"}\n"
    );
    let notice = Event::WorkAheadNotice {
        n: 3,
        at: "2026-01-02T03:04:05Z".to_string(),
    };
    assert_eq!(
        notice.to_line(),
        "{\"event\":\"WorkAheadNotice\",\"n\":3,\"at\":\"2026-01-02T03:04:05Z\"}\n"
    );
    for event in [full.clone(), bare.clone(), notice.clone()] {
        let parsed: Event = serde_json::from_str(event.to_line().trim_end()).unwrap();
        assert_eq!(parsed, event);
    }
    let plan = key("plan");
    let with = replay(&[Event::Created, full, started(&plan, 1), bare, notice]);
    assert_eq!(with.forward_merges.len(), 2);
    assert_eq!(with.forward_merges[0].parent, "t-parent");
    assert_eq!(with.forward_merges[0].conflicts, ["src/b.rs"]);
    assert_eq!(
        with.work_ahead_notices,
        [(3, "2026-01-02T03:04:05Z".to_string())]
    );
    let without = replay(&[Event::Created, started(&plan, 1)]);
    let mut cleared = with;
    cleared.forward_merges.clear();
    cleared.work_ahead_notices.clear();
    assert_eq!(cleared, without, "the events touch only their own fields");
}

#[test]
fn every_event_log_matches_the_frozen_reference() {
    record_reference::assert_matches_reference(&every_event());
    let plan = key("plan");
    record_reference::assert_matches_reference(&[
        Event::Created,
        started(&plan, 1),
        failed(&plan, 1, FailureReason::AgentExitedNonzero),
        ended(EndState::Failed, Some(run_failure(&plan))),
        started(&plan, 2),
        finished(&plan, 2, json!({}), 0.5),
        ended(EndState::Succeeded, None),
        Event::Paused,
        finished(&plan, 2, json!({}), 0.25),
    ]);
}

#[test]
fn the_has_begun_scan_is_a_start_a_gate_or_a_merge() {
    let plan = key("plan");
    assert!(!record_reference::has_begun(&[]));
    assert!(!record_reference::has_begun(&[
        Event::Created,
        Event::Queued
    ]));
    assert!(record_reference::has_begun(&[
        Event::Created,
        started(&plan, 1)
    ]));
    assert!(record_reference::has_begun(&[Event::GateOpened {
        key: plan,
        question: String::new(),
        person_only: true,
    }]));
}

/// A small seeded generator (splitmix64): the same seed always gives the same logs.
struct Seeded(u64);

impl Seeded {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

/// A log of up to 40 events over a few keys, with failed ends reopened by starts and gates,
/// fan placements returned, finished and interrupted, gates opened and closed by different
/// people with different questions, and events after a close (a cancel or a succeeded end).
fn generated_log(seed: u64) -> Vec<Event> {
    let mut rng = Seeded(seed);
    let keys = [
        key("plan"),
        key("write"),
        NodeKey::new("write", 2).in_branch("plan", 0),
        NodeKey::verify_pre(),
    ];
    let questions = ["", "Approve?", "Start it?"];
    let persons = ["ann", "bob"];
    let length = rng.below(41);
    let mut events = Vec::with_capacity(length);
    for _ in 0..length {
        let key = rng.pick(&keys).clone();
        let try_number = 1 + rng.below(3) as u32;
        let event = match rng.below(17) {
            0 => Event::Created,
            1 => Event::Queued,
            2 | 3 => started(&key, try_number),
            4 => finished(&key, try_number, json!({ "n": try_number }), 0.5),
            5 => failed(&key, try_number, FailureReason::AgentExitedNonzero),
            6 => Event::GateOpened {
                key,
                question: rng.pick(&questions).to_string(),
                person_only: rng.below(2) == 0,
            },
            7 => Event::GateClosed {
                key,
                by: rng.pick(&persons).to_string(),
                edit: None,
                comment: None,
            },
            8 => {
                // Sometimes a key twice in one placement.
                let placed = (0..1 + rng.below(3))
                    .map(|_| rng.pick(&keys[..3]).clone())
                    .collect();
                Event::FanPlaced {
                    fan: keys[0].clone(),
                    request: "request-1".to_string(),
                    keys: placed,
                }
            }
            9 => Event::FanReturned {
                key,
                reason: "the host went away".to_string(),
                lost: rng.below(2) == 0,
            },
            10 => Event::Interrupted {
                keys: vec![key, rng.pick(&keys).clone()],
            },
            11 => ended(EndState::Failed, Some(run_failure(&key))),
            12 => ended(EndState::Succeeded, None),
            13 => Event::Cancelled,
            14 => Event::DefinitionReloaded { rev: try_number },
            15 => Event::BranchMerged {
                join: "collect".to_string(),
                branch: vec![("plan".to_string(), 0)],
                sha: "abc123".to_string(),
            },
            _ => {
                if rng.below(2) == 0 {
                    Event::Resumed
                } else {
                    Event::Held {
                        key: key.clone(),
                        failure: run_failure(&key),
                    }
                }
            }
        };
        events.push(event);
    }
    events
}

#[test]
fn generated_logs_fold_like_the_reference_after_every_event() {
    let mut closed_then_more = 0;
    let mut reopened = 0;
    let mut returned = 0;
    for seed in 0..200 {
        let events = generated_log(seed);
        record_reference::assert_matches_reference(&events);
        let close = events.iter().position(|event| {
            matches!(
                event,
                Event::Cancelled
                    | Event::Ended {
                        state: EndState::Succeeded,
                        ..
                    }
            )
        });
        if close.is_some_and(|close| close + 1 < events.len()) {
            closed_then_more += 1;
        }
        if events.windows(2).any(|pair| {
            matches!(
                pair,
                [
                    Event::Ended {
                        state: EndState::Failed,
                        ..
                    },
                    Event::NodeStarted { .. } | Event::GateOpened { .. }
                ]
            )
        }) {
            reopened += 1;
        }
        let placed_at = events
            .iter()
            .position(|event| matches!(event, Event::FanPlaced { .. }));
        if placed_at.is_some_and(|placed_at| {
            events[placed_at..]
                .iter()
                .any(|event| matches!(event, Event::FanReturned { .. }))
        }) {
            returned += 1;
        }
    }
    // The generator reaches the edges the folds must keep.
    assert!(
        closed_then_more > 20,
        "{closed_then_more} logs go on after a close"
    );
    assert!(reopened > 5, "{reopened} logs reopen a failed end");
    assert!(returned > 20, "{returned} logs return a placement");
}

#[test]
fn a_new_replayer_is_the_default_state() {
    let replayer = Replayer::new();
    assert_eq!(replayer.state(), &RunState::default());
    for key in [key("plan"), NodeKey::verify_pre(), NodeKey::new("x", 3)] {
        assert_eq!(replayer.state().next_try(&key), 1);
        assert!(!replayer.state().start_gate_approved(&key, "", "person"));
    }
    assert!(!replayer.state().has_begun());
    assert_eq!(replayer.into_state(), RunState::default());
}

#[test]
fn replay_extend_and_push_give_the_same_state() {
    let mut logs = vec![every_event()];
    logs.extend((0..50).map(|seed| generated_log(1000 + seed)));
    for events in &logs {
        let folded = Replayer::from_events(events);
        assert_eq!(crate::record::replay(events), folded.clone().into_state());
        let mut one_by_one = Replayer::new();
        for event in events {
            one_by_one.push(event);
        }
        let mut extended = Replayer::new();
        let half = events.len() / 2;
        extended.extend(&events[..half]);
        extended.extend(events[half..].iter());
        assert_eq!(one_by_one, folded);
        assert_eq!(extended, folded);
    }
}

#[test]
fn reading_the_state_applies_nothing() {
    let plan = key("plan");
    // No close: every pushed event is applied once.
    let events = [
        Event::Created,
        Event::Queued,
        started(&plan, 1),
        failed(&plan, 1, FailureReason::AgentExitedNonzero),
        started(&plan, 2),
        finished(&plan, 2, json!({}), 0.5),
    ];
    let before = APPLIED.with(|applied| applied.get());
    let mut replayer = Replayer::new();
    for event in &events {
        replayer.push(event);
        for _ in 0..10 {
            assert!(replayer.state().has_begun() || replayer.state().finished.is_empty());
            let _ = replayer.state().next_try(&plan);
        }
    }
    for _ in 0..100 {
        assert_eq!(replayer.state().next_try(&plan), 3);
    }
    assert_eq!(APPLIED.with(|applied| applied.get()) - before, events.len());
}
