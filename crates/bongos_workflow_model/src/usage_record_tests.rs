//! Tests of the usage-limit events and their replay: `UsageLimited`, `UsageProbe`,
//! `SessionResumed` and `SessionLost`, `NodeFinished.tokens`, the time of a clear and
//! `RunState::{resumes, usage_wait_seconds, resume_due}`. Old logs without them still read. The
//! lines are synthetic, with made-up ids and times.

use crate::definition::parse;
use crate::failure::{Failure, FailureReason};
use crate::record::{
    ClearedBy, EnvWait, Event, NodeKey, ResumeWhy, Tokens, WaitAction, parse_log, replay,
};
use crate::scheduler::{Command, Limits, step};

const SINGLE: &str = r#"
schema = 1
name = "single"
start = "work"

[nodes.work]
kind = "agent"
retries = 0
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

const SESSION: &str = "sess-usage-0001";

fn key() -> NodeKey {
    NodeKey::new("work", 1)
}

fn started(try_number: u32) -> Event {
    Event::NodeStarted {
        key: key(),
        try_number,
        pid: 0,
        pid_start_time: 0,
    }
}

fn finished(try_number: u32, failure: Option<FailureReason>, tokens: Option<Tokens>) -> Event {
    Event::NodeFinished {
        key: key(),
        try_number,
        result: failure
            .is_none()
            .then(|| serde_json::json!({"summary": "ok"})),
        failure: failure.map(|reason| Failure::new(reason, Some(key()), "stopped")),
        cost_usd: 0.0,
        turns: None,
        elapsed_ms: 0,
        session_id: Some(SESSION.to_string()),
        confinement_refusals: Vec::new(),
        tokens,
        stop: Default::default(),
    }
}

fn limited() -> Vec<Event> {
    vec![
        Event::Created,
        started(1),
        finished(1, Some(FailureReason::UsageLimit), None),
        Event::UsageLimited {
            key: key(),
            runner: "claude".to_string(),
            resets_at: Some("2033-05-18T04:00:00Z".to_string()),
            session_id: Some(SESSION.to_string()),
        },
        Event::EnvWaitStarted {
            key: Some(key()),
            wait: EnvWait::for_failure(
                &Failure::new(FailureReason::UsageLimit, Some(key()), "stopped"),
                WaitAction::Wait,
                "2033-05-18T03:30:00Z",
            ),
        },
    ]
}

fn cleared(at: Option<&str>) -> Event {
    Event::EnvWaitCleared {
        key: Some(key()),
        by: ClearedBy::Probe,
        at: at.map(str::to_string),
    }
}

#[test]
fn every_usage_event_reads_back_and_old_lines_still_read() {
    let events = vec![
        finished(
            1,
            None,
            Some(Tokens {
                input: 10,
                output: 5,
                cache_read: 2,
                cache_write: 1,
            }),
        ),
        Event::UsageLimited {
            key: key(),
            runner: "claude".to_string(),
            resets_at: None,
            session_id: Some(SESSION.to_string()),
        },
        Event::UsageProbe {
            ok: true,
            cost_usd: 0.002,
        },
        Event::SessionResumed {
            key: key(),
            session_id: SESSION.to_string(),
            n: 1,
            why: ResumeWhy::UsageLimit,
        },
        Event::SessionLost {
            key: key(),
            why: "no conversation found".to_string(),
        },
        cleared(Some("2033-05-18T04:01:00Z")),
    ];
    let text: String = events
        .iter()
        .map(|event| format!("{}\n", serde_json::to_string(event).unwrap()))
        .collect();
    assert_eq!(parse_log(text.as_bytes()).unwrap().events, events);
    // A finish and a clear written before tokens and clear times existed.
    let old = concat!(
        r#"{"event":"NodeFinished","key":{"node":"work","pass":1},"try":1,"cost_usd":0.0}"#,
        "\n",
        r#"{"event":"EnvWaitCleared","key":{"node":"work","pass":1},"by":"probe"}"#,
        "\n"
    );
    let parsed = parse_log(old.as_bytes()).unwrap().events;
    assert!(matches!(
        &parsed[0],
        Event::NodeFinished { tokens: None, .. }
    ));
    assert!(matches!(&parsed[1], Event::EnvWaitCleared { at: None, .. }));
    // A finish with no tokens writes none.
    let line = serde_json::to_string(&finished(1, None, None)).unwrap();
    assert!(!line.contains("tokens"), "{line}");
}

#[test]
fn a_limited_key_resumes_its_session_once_its_wait_clears() {
    let mut events = limited();
    let state = replay(&events);
    assert_eq!(
        state
            .usage_limits
            .get(&key())
            .and_then(|stop| stop.session_id.as_deref()),
        Some(SESSION)
    );
    assert_eq!(state.resume_due(&key()), None, "still waiting");
    events.push(cleared(Some("2033-05-18T04:01:00Z")));
    let state = replay(&events);
    assert_eq!(state.usage_wait_seconds, 31 * 60);
    assert_eq!(
        state.resume_due(&key()),
        Some((SESSION.to_string(), ResumeWhy::UsageLimit))
    );
    events.push(Event::SessionResumed {
        key: key(),
        session_id: SESSION.to_string(),
        n: 1,
        why: ResumeWhy::UsageLimit,
    });
    events.push(started(2));
    events.push(Event::UsageProbe {
        ok: true,
        cost_usd: 0.002,
    });
    let state = replay(&events);
    assert_eq!(state.resumes.get(&key()), Some(&1));
    assert_eq!(state.resume_due(&key()), None, "started since");
    assert_eq!(state.cost_usd, 0.0, "a probe is no try of the run");
    // A clear with no time adds nothing to the time waited.
    let mut untimed = limited();
    untimed.push(cleared(None));
    assert_eq!(replay(&untimed).usage_wait_seconds, 0);
}

#[test]
fn a_lost_session_reruns_its_key_from_the_start_without_counting_the_try() {
    let definition = parse(SINGLE).unwrap();
    let mut events = limited();
    events.push(cleared(Some("2033-05-18T04:01:00Z")));
    events.push(Event::SessionResumed {
        key: key(),
        session_id: SESSION.to_string(),
        n: 1,
        why: ResumeWhy::UsageLimit,
    });
    events.push(started(2));
    events.push(finished(2, Some(FailureReason::AgentExitedNonzero), None));
    // Without `SessionLost`, `retries = 0` fails the run.
    let commands = step(&definition, &replay(&events), &Limits::default(), 4);
    assert!(
        commands
            .iter()
            .any(|command| matches!(command, Command::End { .. })),
        "{commands:?}"
    );
    events.push(Event::SessionLost {
        key: key(),
        why: "No conversation found".to_string(),
    });
    let state = replay(&events);
    assert!(state.env_cleared.contains(&key()));
    assert_eq!(
        state.resume_due(&key()),
        None,
        "a new session, not the lost one"
    );
    let commands = step(&definition, &state, &Limits::default(), 4);
    assert!(
        matches!(commands.as_slice(), [Command::Start(start)] if *start == key()),
        "{commands:?}"
    );
}
