//! Tests of the environment wait events: their replay into `RunState::env_waits`, the clear, the
//! readings of rechecks, old logs without them, `RunState::attention` and what the scheduler does
//! with a run that waits.

use serde_json::json;

use crate::definition::parse;
use crate::failure::{Failure, FailureClass, FailureReason};
use crate::record::{
    Attention, ClearedBy, DeferredStart, EnvWait, Event, NodeKey, WaitAction, parse_log, replay,
};
use crate::scheduler::{Command, Limits, step};

const SINGLE: &str = r#"
schema = 1
name = "single"
start = "work"

[nodes.work]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

fn key(node: &str) -> NodeKey {
    NodeKey::new(node, 1)
}

fn started(node: &str, try_number: u32) -> Event {
    Event::NodeStarted {
        key: key(node),
        try_number,
        pid: 0,
        pid_start_time: 0,
    }
}

fn failed(node: &str, try_number: u32, reason: FailureReason) -> Event {
    Event::NodeFinished {
        key: key(node),
        try_number,
        result: None,
        failure: Some(Failure::new(reason, Some(key(node)), "disk at 2%")),
        cost_usd: 0.0,
        turns: None,
        elapsed_ms: 0,
        session_id: None,
        confinement_refusals: Vec::new(),
        tokens: None,
        stop: Default::default(),
    }
}

fn wait(action: WaitAction) -> EnvWait {
    EnvWait::for_failure(
        &Failure::new(
            FailureReason::DiskBelowFloor,
            Some(key("work")),
            "disk at 2%",
        ),
        action,
        "2026-01-01T00:00:00Z",
    )
}

fn waiting(action: WaitAction) -> Vec<Event> {
    vec![
        Event::Created,
        started("work", 1),
        failed("work", 1, FailureReason::DiskBelowFloor),
        Event::EnvWaitStarted {
            key: Some(key("work")),
            wait: wait(action),
        },
    ]
}

#[test]
fn the_wait_events_round_trip_and_a_run_wait_writes_no_key() {
    let events = vec![
        Event::EnvWaitStarted {
            key: None,
            wait: wait(WaitAction::Cleanup { tries: 2 }),
        },
        Event::EnvRechecked {
            key: Some(key("work")),
            ok: false,
            reading: "2% free".to_string(),
        },
        Event::EnvCleanupRan {
            key: None,
            try_n: 1,
            outcome: "freed 3 GB".to_string(),
        },
        Event::EnvWaitCleared {
            key: Some(key("work")),
            by: ClearedBy::Recheck,
            at: None,
        },
    ];
    let text: String = events.iter().map(Event::to_line).collect();
    assert_eq!(parse_log(&text).unwrap().events, events);
    let first: serde_json::Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    assert_eq!(first.get("key"), None);
    assert_eq!(
        first["wait"]["action"],
        json!({ "kind": "cleanup", "tries": 2 })
    );
    assert_eq!(first["wait"].get("reading"), None);
}

#[test]
fn an_old_log_without_wait_events_replays_unchanged() {
    let old = concat!(
        "{\"event\":\"Created\"}\n",
        "{\"event\":\"NodeStarted\",\"key\":{\"node\":\"work\",\"pass\":1},\"try\":1,\"pid\":7,\"pid_start_time\":9}\n",
        "{\"event\":\"NodeFinished\",\"key\":{\"node\":\"work\",\"pass\":1},\"try\":1,\"failure\":{\"reason\":\"worktree_unavailable\",\"detail\":\"gone\",\"class\":\"task\"}}\n",
    );
    let state = replay(&parse_log(old).unwrap().events);
    assert!(state.env_waits.is_empty());
    assert!(state.env_cleared.is_empty());
    assert!(state.env_waited_finishes.is_empty());
    assert_eq!(state.attention(), None);
    // The class the record wrote stays: it is not an environment wait.
    assert!(state.env_waits_due().is_empty());
}

#[test]
fn a_wait_replays_open_until_cleared_and_a_second_clear_changes_nothing() {
    let mut events = waiting(WaitAction::Wait);
    let state = replay(&events);
    assert_eq!(state.env_waits.len(), 1);
    assert!(state.env_waits_due().is_empty());
    assert_eq!(state.env_wait_count[&Some(key("work"))], 1);

    events.push(Event::EnvRechecked {
        key: Some(key("work")),
        ok: false,
        reading: "still 2%".to_string(),
    });
    let state = replay(&events);
    assert_eq!(
        state.env_waits[&Some(key("work"))].reading.as_deref(),
        Some("still 2%")
    );

    let clear = Event::EnvWaitCleared {
        key: Some(key("work")),
        by: ClearedBy::Probe,
        at: None,
    };
    events.push(clear.clone());
    let cleared = replay(&events);
    assert!(cleared.env_waits.is_empty());
    assert!(cleared.env_cleared.contains(&key("work")));
    assert!(cleared.env_waited_finishes.contains(&0));
    events.push(clear);
    assert_eq!(replay(&events), cleared);

    // The rerun's start ends the cleared mark.
    events.push(started("work", 2));
    assert!(replay(&events).env_cleared.is_empty());
}

#[test]
fn an_environment_failure_is_due_a_wait_until_it_has_one() {
    let events = &waiting(WaitAction::Wait)[..3];
    let due = replay(events).env_waits_due();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].0, key("work"));
    assert_eq!(due[0].1.class, FailureClass::Environment);
    // A task failure is never due one.
    let task = [
        Event::Created,
        started("work", 1),
        failed("work", 1, FailureReason::AgentExitedNonzero),
    ];
    assert!(replay(&task).env_waits_due().is_empty());
}

#[test]
fn attention_puts_a_person_first_then_the_environment() {
    let state = replay(&waiting(WaitAction::Wait));
    assert_eq!(
        state.attention(),
        Some(Attention::WaitingOnEnvironment(
            "Waiting on environment: disk below floor, work: disk at 2%".to_string()
        ))
    );
    let state = replay(&waiting(WaitAction::Ask));
    assert_eq!(
        state.attention(),
        Some(Attention::WaitingOnYou(
            "Waiting on environment: disk below floor, work: disk at 2%".to_string()
        ))
    );

    // An open gate comes before any wait.
    let mut events = waiting(WaitAction::Wait);
    events.push(Event::GateOpened {
        key: key("review"),
        question: "Ship it?".to_string(),
        person_only: false,
    });
    assert_eq!(
        replay(&events).attention(),
        Some(Attention::WaitingOnYou(
            "Waiting on you: gate at review: Ship it?".to_string()
        ))
    );

    // A check held with no verdict and no wait (environment waits off) waits on you.
    let held = vec![
        Event::Created,
        Event::Held {
            key: key("check"),
            failure: Failure::new(
                FailureReason::CheckNoVerdict,
                Some(key("check")),
                "lint: no verdict",
            ),
        },
    ];
    assert_eq!(
        replay(&held).attention(),
        Some(Attention::WaitingOnYou(
            "Waiting on you: check had no verdict, check: lint: no verdict".to_string()
        ))
    );
    assert_eq!(replay(&[Event::Created]).attention(), None);
}

#[test]
fn a_cleared_gate_wait_after_a_task_failure_still_counts_that_failure_against_retries() {
    let definition = parse(SINGLE).unwrap();
    let limits = Limits {
        retries: 1,
        ..Limits::default()
    };
    // The key's last try failed on its own; a start gate then made its retry wait.
    let mut events = vec![
        Event::Created,
        started("work", 1),
        failed("work", 1, FailureReason::AgentExitedNonzero),
        Event::EnvWaitStarted {
            key: Some(key("work")),
            wait: wait(WaitAction::Wait),
        },
        Event::EnvWaitCleared {
            key: Some(key("work")),
            by: ClearedBy::Probe,
            at: None,
        },
    ];
    let state = replay(&events);
    assert!(
        state.env_waited_finishes.is_empty(),
        "a task failure counts"
    );
    assert_eq!(
        step(&definition, &state, &limits, 6),
        [Command::Start(key("work"))]
    );
    // Its one retry is spent: a second task failure fails the branch.
    events.push(started("work", 2));
    events.push(failed("work", 2, FailureReason::AgentExitedNonzero));
    let commands = step(&definition, &replay(&events), &limits, 6);
    assert!(
        matches!(&commands[..], [Command::End { failure: Some(failure), .. }] if failure.reason == FailureReason::AgentExitedNonzero),
        "{commands:?}"
    );
}

#[test]
fn a_gate_wait_on_a_retry_step_reopens_a_failed_run_and_resets_the_keys_retries() {
    let events = vec![
        Event::Created,
        started("work", 1),
        failed("work", 1, FailureReason::AgentExitedNonzero),
        Event::Ended {
            state: crate::record::EndState::Failed,
            failure: None,
            note: None,
        },
        Event::EnvWaitStarted {
            key: Some(key("work")),
            wait: wait(WaitAction::Wait),
        },
    ];
    let state = replay(&events);
    assert_eq!(state.ended, None);
    assert_eq!(state.retry_floors[&key("work")], 1);
    assert!(state.env_waits.contains_key(&Some(key("work"))));
}

#[test]
fn a_waiting_run_gets_no_command_and_a_cleared_key_starts_again() {
    let definition = parse(SINGLE).unwrap();
    let limits = Limits {
        retries: 0,
        ..Limits::default()
    };
    let mut events = waiting(WaitAction::Wait);
    assert!(step(&definition, &replay(&events), &limits, 6).is_empty());

    events.push(Event::EnvWaitCleared {
        key: Some(key("work")),
        by: ClearedBy::Person,
        at: None,
    });
    // With no retries left the cleared key starts all the same: the wait does not count.
    assert_eq!(
        step(&definition, &replay(&events), &limits, 6),
        [Command::Start(key("work"))]
    );
    // A task failure of the rerun then fails the branch: retries is 0.
    events.push(started("work", 2));
    events.push(failed("work", 2, FailureReason::AgentExitedNonzero));
    let commands = step(&definition, &replay(&events), &limits, 6);
    assert!(
        matches!(&commands[..], [Command::End { failure: Some(failure), .. }] if failure.reason == FailureReason::AgentExitedNonzero),
        "{commands:?}"
    );
}

/// A refused start that waits: the trees it left and the wait of the whole run.
#[test]
fn an_unreachable_remote_waits_and_counts_against_no_retries() {
    let definition = parse(SINGLE).unwrap();
    let limits = Limits {
        retries: 0,
        ..Limits::default()
    };
    let failure = Failure::new(
        FailureReason::RemoteUnreachable,
        Some(key("work")),
        "origin",
    );
    assert_eq!(failure.class, FailureClass::Environment);
    let mut events = vec![
        Event::Created,
        started("work", 1),
        failed("work", 1, FailureReason::RemoteUnreachable),
    ];
    assert_eq!(replay(&events).env_waits_due().len(), 1);
    events.push(Event::EnvWaitStarted {
        key: Some(key("work")),
        wait: EnvWait::for_failure(&failure, WaitAction::Ask, "2026-01-01T00:00:00Z"),
    });
    assert!(step(&definition, &replay(&events), &limits, 6).is_empty());
    events.push(Event::EnvWaitCleared {
        key: Some(key("work")),
        by: ClearedBy::Person,
        at: None,
    });
    // With no retries the cleared key starts all the same: the unreachable remote counted none.
    assert_eq!(
        step(&definition, &replay(&events), &limits, 6),
        [Command::Start(key("work"))]
    );
}

fn refused_start() -> Vec<Event> {
    vec![
        Event::Created,
        Event::StartDeferred {
            trees: DeferredStart::Task {
                slug: "leaf".to_string(),
                worktree: Some("/work/leaf".into()),
                branch: Some("task/leaf".to_string()),
                primary_repo: "app".to_string(),
                repos: Vec::new(),
            },
        },
        Event::EnvWaitStarted {
            key: None,
            wait: EnvWait::for_failure(
                &Failure::new(
                    FailureReason::ProfileVerifyFailed,
                    None,
                    "drive 'fast' is not mounted",
                ),
                WaitAction::Ask,
                "2026-01-01T00:00:00Z",
            ),
        },
    ]
}

#[test]
fn start_refusal_replays_to_a_wait_of_the_whole_run_with_its_trees() {
    let events = refused_start();
    let text: String = events.iter().map(Event::to_line).collect();
    assert_eq!(parse_log(&text).unwrap().events, events);
    let deferred: serde_json::Value = serde_json::from_str(text.lines().nth(1).unwrap()).unwrap();
    assert_eq!(deferred["trees"]["kind"], json!("task"));
    assert_eq!(deferred["trees"].get("repos"), None);

    let state = replay(&events);
    let wait = state.env_waits.get(&None).expect("the run waits");
    assert_eq!(wait.reason, FailureReason::ProfileVerifyFailed);
    assert_eq!(wait.class, FailureClass::Environment);
    assert_eq!(wait.action, WaitAction::Ask);
    assert_eq!(wait.waits_for, "drive 'fast' is not mounted");
    assert!(matches!(
        state.deferred_start,
        Some(DeferredStart::Task { ref slug, .. }) if slug == "leaf"
    ));
    assert_eq!(
        state.attention(),
        Some(Attention::WaitingOnYou(
            "Waiting on environment: project profile verify failed: drive 'fast' is not mounted"
                .to_string()
        ))
    );
    assert!(state.ended.is_none());
    assert!(state.env_waits_due().is_empty());
}

#[test]
fn start_refusal_wait_gets_no_command_until_it_clears() {
    let definition = parse(SINGLE).unwrap();
    let limits = Limits::default();
    let mut events = refused_start();
    assert!(step(&definition, &replay(&events), &limits, 6).is_empty());

    events.push(Event::EnvWaitCleared {
        key: None,
        by: ClearedBy::Person,
        at: None,
    });
    let state = replay(&events);
    assert!(state.env_waits.is_empty());
    assert_eq!(state.env_wait_count.get(&None), Some(&1));
    assert_eq!(
        step(&definition, &state, &limits, 6),
        [Command::Start(key("work"))]
    );
}
