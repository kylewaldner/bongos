//! Tests of the markers of a success end's verification and their replay: `Verifying`,
//! `Verified` and `Advancing` set and clear `RunState::{verifying, pre_passed, post_passed,
//! advancing}`, and a verification process under the pseudo key `verify/pre` is never a node of
//! the run. The lines are synthetic.

use crate::definition::parse;
use crate::failure::{Failure, FailureReason};
use crate::record::{
    Advancing, Attention, EndState, Ending, Event, JudgeVerdict, Judgment, NodeKey, SuccessEnd,
    VERIFY_PRE_NODE, VerifyOutcome, VerifyPhase, parse_log, replay,
};
use crate::record_reference;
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

fn work() -> NodeKey {
    NodeKey::new("work", 1)
}

fn started(key: &NodeKey, try_number: u32) -> Event {
    Event::NodeStarted {
        key: key.clone(),
        try_number,
        pid: 4100 + try_number,
        pid_start_time: 77,
    }
}

fn finished(key: &NodeKey, try_number: u32) -> Event {
    Event::NodeFinished {
        key: key.clone(),
        try_number,
        result: Some(serde_json::json!({ "summary": "ok" })),
        failure: None,
        cost_usd: 0.25,
        turns: None,
        elapsed_ms: 0,
        session_id: None,
        confinement_refusals: Vec::new(),
        tokens: None,
        stop: Default::default(),
    }
}

/// A run whose only node finished: held at its success end.
fn at_end() -> Vec<Event> {
    vec![Event::Created, started(&work(), 1), finished(&work(), 1)]
}

fn verifying(phase: VerifyPhase) -> Event {
    Event::Verifying { phase }
}

fn passed(phase: VerifyPhase) -> Event {
    Event::Verified {
        phase,
        outcome: VerifyOutcome::Passed,
    }
}

#[test]
fn verify_markers_round_trip_and_name_their_phase() {
    let failure = Failure::new(FailureReason::VerificationFailed, None, "no merged pr");
    for event in [
        verifying(VerifyPhase::Pre),
        passed(VerifyPhase::Post),
        Event::Verified {
            phase: VerifyPhase::Pre,
            outcome: VerifyOutcome::PassedByPerson {
                by: "person".to_string(),
            },
        },
        Event::Verified {
            phase: VerifyPhase::Post,
            outcome: VerifyOutcome::Failed(failure),
        },
        Event::Advancing {
            todo_id: Some("0190a1b2-todo".to_string()),
        },
        Event::Advancing { todo_id: None },
    ] {
        let line = event.to_line();
        let parsed: Event = serde_json::from_str(line.trim_end()).unwrap();
        assert_eq!(parsed, event, "{line}");
    }
    let line = verifying(VerifyPhase::Pre).to_line();
    assert_eq!(line.trim_end(), r#"{"event":"Verifying","phase":"pre"}"#);
}

#[test]
fn verify_markers_set_pre_passed_for_good_and_advancing_until_the_end() {
    let mut events = at_end();
    events.push(verifying(VerifyPhase::Pre));
    let state = replay(&events);
    assert_eq!(state.verifying, Some(VerifyPhase::Pre));
    assert!(!state.pre_passed);

    events.push(passed(VerifyPhase::Pre));
    let state = replay(&events);
    assert_eq!(state.verifying, None);
    assert!(state.pre_passed);

    events.push(Event::Advancing {
        todo_id: Some("todo-1".to_string()),
    });
    events.push(verifying(VerifyPhase::Post));
    let state = replay(&events);
    assert_eq!(state.advancing, Some(Some("todo-1".to_string())));
    assert_eq!(state.verifying, Some(VerifyPhase::Post));
    assert!(state.pre_passed, "never cleared within the success end");
    assert!(!state.post_passed);

    events.push(passed(VerifyPhase::Post));
    let state = replay(&events);
    assert!(state.post_passed);
    assert_eq!(state.ended, None);

    events.push(Event::Ended {
        state: EndState::Succeeded,
        failure: None,
        note: None,
    });
    let state = replay(&events);
    assert_eq!(state.verifying, None);
    assert_eq!(state.advancing, None);
    assert!(!state.post_passed);
    assert!(state.pre_passed);
}

#[test]
fn verify_markers_a_failed_check_passes_nothing_and_the_end_clears_the_phase() {
    let mut events = at_end();
    events.push(verifying(VerifyPhase::Pre));
    let failure = Failure::new(
        FailureReason::VerificationFailed,
        None,
        "the program said fail",
    );
    events.push(Event::Verified {
        phase: VerifyPhase::Pre,
        outcome: VerifyOutcome::Failed(failure.clone()),
    });
    events.push(Event::Ended {
        state: EndState::Failed,
        failure: Some(failure),
        note: None,
    });
    let state = replay(&events);
    assert!(!state.pre_passed);
    assert_eq!(state.verifying, None);

    // A retry step starts a node again: the next success end is verified anew.
    let mut events = at_end();
    events.push(passed(VerifyPhase::Pre));
    events.push(Event::Ended {
        state: EndState::Failed,
        failure: None,
        note: None,
    });
    events.push(started(&work(), 2));
    let state = replay(&events);
    assert!(!state.pre_passed);
    assert_eq!(state.ended, None);
}

#[test]
fn verify_marker_process_is_no_node_of_the_run() {
    let definition = parse(SINGLE).unwrap();
    let process = NodeKey::verify_pre();
    assert_eq!(process.node, VERIFY_PRE_NODE);
    assert!(process.is_verify());
    assert!(!work().is_verify());

    let mut events = at_end();
    events.push(verifying(VerifyPhase::Pre));
    events.push(started(&process, 1));
    let state = replay(&events);
    assert!(state.running.is_empty(), "{:?}", state.running);
    assert_eq!(
        state.verify_running.as_ref().map(|running| running.pid),
        Some(4101)
    );
    assert_eq!(
        state.verifying,
        Some(VerifyPhase::Pre),
        "a process is no new start"
    );
    // The scheduler still offers the succeeded end the engine holds.
    let commands = step(&definition, &state, &Limits::default(), 4);
    assert!(
        commands.iter().any(|command| matches!(
            command,
            Command::End {
                state: EndState::Succeeded,
                ..
            }
        )),
        "{commands:?}"
    );

    let mut finished_events = events.clone();
    finished_events.push(finished(&process, 1));
    let state = replay(&finished_events);
    assert_eq!(state.verify_running, None);
    assert_eq!(state.finished.len(), 1, "only work's finish");
    assert!((state.cost_usd - 0.5).abs() < 1e-9, "its cost still counts");

    // A crash or a stop interrupts it: nothing is left to resume.
    events.push(Event::Interrupted {
        keys: vec![process],
    });
    let state = replay(&events);
    assert_eq!(state.verify_running, None);
    assert!(state.interrupted.is_empty());
}

#[test]
fn verify_markers_an_old_log_without_them_reads_as_before() {
    let text = concat!(
        r#"{"event":"Created"}"#,
        "\n",
        r#"{"event":"NodeStarted","key":{"node":"work","pass":1},"try":1,"pid":4101,"pid_start_time":77}"#,
        "\n",
    );
    let parsed = parse_log(text.as_bytes()).unwrap();
    let state = replay(&parsed.events);
    assert_eq!(state.verifying, None);
    assert!(!state.pre_passed);
    assert_eq!(state.advancing, None);
    assert_eq!(state.verify_running, None);
}

#[test]
fn verify_start_fingerprint_round_trips_and_replays_into_the_state() {
    let fingerprint = Event::StartFingerprint {
        digest: "sha256:abc".to_string(),
    };
    let line = fingerprint.to_line();
    assert!(line.contains("\"StartFingerprint\""), "{line}");
    let events = parse_log(line.as_bytes()).unwrap().events;
    assert_eq!(events, std::slice::from_ref(&fingerprint));

    // A node starting later (a retry) keeps what the attempt started from.
    let state = replay(&[
        Event::Created,
        fingerprint,
        started(&work(), 1),
        started(&work(), 2),
    ]);
    assert_eq!(state.start_fingerprint.as_deref(), Some("sha256:abc"));
    assert_eq!(replay(&[Event::Created]).start_fingerprint, None);
}

#[test]
fn verify_parses_the_verify_table_and_the_merged_pr_outcome() {
    let text = r#"
schema = 1
name = "claims"
start = "work"

[verify]
program = "verify.py"

[nodes.work]
kind = "agent"
output = { pr = { type = "text", outcome = "merged_pr" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
outcomes = ["merged_pr"]
"#;
    let definition = parse(text).unwrap();
    assert!(definition.unknown_keys.is_empty());
    let verify = definition.verify.expect("a [verify] table");
    assert_eq!(verify.program.as_deref(), Some("verify.py"));
    assert_eq!(
        definition.ends[0].outcomes,
        [crate::definition::Outcome::MergedPr]
    );
    assert_eq!(parse(SINGLE).unwrap().verify, None);
}

fn judged(verdict: JudgeVerdict, why: &str) -> Event {
    Event::Judged {
        verdict,
        why: why.to_string(),
    }
}

#[test]
fn verify_judged_round_trips_and_a_halt_halts_the_run_until_a_new_start() {
    let event = judged(JudgeVerdict::Halt, "the summary claims tests it never ran");
    let line = event.to_line();
    assert_eq!(
        line.trim_end(),
        r#"{"event":"Judged","verdict":"halt","why":"the summary claims tests it never ran"}"#
    );
    assert_eq!(
        parse_log(line.as_bytes()).unwrap().events,
        std::slice::from_ref(&event)
    );

    let mut events = at_end();
    events.push(verifying(VerifyPhase::Pre));
    events.push(event);
    let state = replay(&events);
    assert!(state.halted, "a halt with no Halted after it still halts");
    assert!(!state.pre_passed);
    assert_eq!(state.verifying, Some(VerifyPhase::Pre));
    assert_eq!(
        state.judge_halt().map(|judgment| judgment.why.as_str()),
        Some("the summary claims tests it never ran")
    );
    assert_eq!(
        state.attention(),
        Some(Attention::WaitingOnYou(
            "Waiting on you: judge halted: the summary claims tests it never ran; resume from a \
             window"
                .to_string()
        ))
    );

    // The run went on working: the halt of its last end is no longer what holds it.
    events.push(Event::Resumed);
    events.push(started(&work(), 2));
    let state = replay(&events);
    assert_eq!(state.judged, None);
    assert_eq!(state.judge_halt(), None);
    assert_eq!(state.attention(), None);
}

// A person's pass of a judge halt is `Verified { Pre, PassedByPerson }` before `Resumed`: cut
// between the two (a crash), the run is still halted but no longer by its judge, and Pre has
// passed, so neither Pre nor the judge runs again.
#[test]
fn verify_a_person_passing_a_judge_halt_sets_pre_passed_before_the_resume() {
    let mut events = at_end();
    events.push(verifying(VerifyPhase::Pre));
    events.push(judged(
        JudgeVerdict::Halt,
        "the summary claims tests it never ran",
    ));
    events.push(Event::Verified {
        phase: VerifyPhase::Pre,
        outcome: VerifyOutcome::PassedByPerson {
            by: "ana".to_string(),
        },
    });
    let state = replay(&events);
    assert!(state.pre_passed);
    assert_eq!(state.verifying, None);
    assert!(state.halted, "only the resume lets it go on");
    assert_eq!(state.judge_halt(), None);
    assert_eq!(state.attention(), None);

    events.push(Event::Resumed);
    let state = replay(&events);
    assert!(state.pre_passed);
    assert!(!state.halted);
    assert_eq!(state.judge_halt(), None);
}

#[test]
fn verify_judged_pass_halts_nothing() {
    let mut events = at_end();
    events.push(verifying(VerifyPhase::Pre));
    events.push(judged(JudgeVerdict::Pass, "the work matches the claims"));
    events.push(passed(VerifyPhase::Pre));
    let state = replay(&events);
    assert!(!state.halted);
    assert!(state.pre_passed);
    assert_eq!(
        state.judged,
        Some(Judgment {
            verdict: JudgeVerdict::Pass,
            why: "the work matches the claims".to_string()
        })
    );
    assert_eq!(state.judge_halt(), None);
    assert_eq!(state.attention(), None);
}

#[test]
fn verify_parses_the_judge_key() {
    let judged_on = SINGLE.replace("start = \"work\"", "start = \"work\"\njudge = true");
    let definition = parse(&judged_on).unwrap();
    assert!(definition.unknown_keys.is_empty());
    assert_eq!(definition.judge, Some(true));
    assert_eq!(parse(SINGLE).unwrap().judge, None, "off unless asked for");
}

/// Feeds `event` to the success end the way `RunState::apply` feeds its arms.
fn feed(end: &mut SuccessEnd, event: &Event) {
    match event {
        Event::NodeStarted { .. } => end.node_started(),
        Event::Ended { note, .. } => end.ended(note.clone()),
        Event::Verifying { phase } => end.verifying_phase(*phase),
        Event::Verified { phase, outcome } => end.verified(*phase, outcome.passed()),
        Event::Judged { verdict, why } => {
            end.judged(*verdict, why);
        }
        Event::Advancing { todo_id } => end.advancing(todo_id.clone()),
        Event::Ending { change_id } => end.ending(change_id.clone()),
        other => panic!("not a success-end event: {other:?}"),
    }
}

fn check_against_reference(events: &[Event], end: &SuccessEnd) {
    let reference = record_reference::replay(events);
    assert_eq!(end.verifying(), reference.verifying, "{events:?}");
    assert_eq!(end.pre_passed(), reference.pre_passed, "{events:?}");
    assert_eq!(end.post_passed(), reference.post_passed, "{events:?}");
    assert!(
        !(end.verifying() == Some(VerifyPhase::Post) && end.post_passed()),
        "{events:?}"
    );
    let ending = match &end.ending {
        Ending::Idle => None,
        Ending::Landing => Some(None),
        Ending::Made(id) => Some(Some(id.clone())),
    };
    assert_eq!(ending, reference.ending, "{events:?}");
    assert_eq!(end.changes, reference.ending_changes, "{events:?}");
    assert_eq!(end.note, reference.end_note, "{events:?}");
    let advancing = match &end.advancing {
        Advancing::Idle => None,
        Advancing::Advancing { todo_id } => Some(todo_id.clone()),
    };
    assert_eq!(advancing, reference.advancing, "{events:?}");
    assert_eq!(end.judged, reference.judged, "{events:?}");
}

/// Every sequence of up to `depth` events of `alphabet` (an end that succeeded closes the run, so
/// no sequence goes on past one), compared with the reference at every prefix.
fn explore(alphabet: &[Event], depth: usize, events: &mut Vec<Event>, end: &SuccessEnd) {
    if depth == 0 {
        return;
    }
    for event in alphabet {
        let mut next = end.clone();
        feed(&mut next, event);
        events.push(event.clone());
        check_against_reference(events, &next);
        let closed = matches!(
            event,
            Event::Ended {
                state: EndState::Succeeded,
                ..
            }
        );
        if !closed {
            explore(alphabet, depth - 1, events, &next);
        }
        events.pop();
    }
}

#[test]
fn verify_success_end_matches_the_reference_for_every_short_event_sequence() {
    let ended = |state, note: Option<&str>| Event::Ended {
        state,
        failure: None,
        note: note.map(str::to_string),
    };
    let verified = |phase, outcome| Event::Verified { phase, outcome };
    let failure = Failure::new(FailureReason::VerificationFailed, None, "failed");
    let ending = |id: Option<&str>| Event::Ending {
        change_id: id.map(str::to_string),
    };
    let advancing = |id: Option<&str>| Event::Advancing {
        todo_id: id.map(str::to_string),
    };
    let node_started = started(&work(), 1);

    // Depth 6 over the events that move the checks.
    let checks = [
        node_started.clone(),
        ended(EndState::Failed, Some("note")),
        verifying(VerifyPhase::Pre),
        verifying(VerifyPhase::Post),
        passed(VerifyPhase::Pre),
        passed(VerifyPhase::Post),
        verified(VerifyPhase::Pre, VerifyOutcome::Failed(failure.clone())),
        verified(VerifyPhase::Post, VerifyOutcome::Failed(failure.clone())),
    ];
    explore(&checks, 6, &mut Vec::new(), &SuccessEnd::default());

    // Depth 6 over the events that move the end, the advance and the judgment.
    let end = [
        node_started.clone(),
        ended(EndState::Failed, None),
        ending(None),
        ending(Some("c1")),
        ending(Some("c2")),
        advancing(None),
        advancing(Some("t1")),
        judged(JudgeVerdict::Halt, "stop"),
    ];
    explore(&end, 6, &mut Vec::new(), &SuccessEnd::default());

    // Depth 4 over all of them.
    let all = [
        node_started,
        ended(EndState::Failed, Some("note")),
        ended(EndState::Succeeded, None),
        verifying(VerifyPhase::Pre),
        verifying(VerifyPhase::Post),
        passed(VerifyPhase::Pre),
        passed(VerifyPhase::Post),
        verified(VerifyPhase::Pre, VerifyOutcome::Failed(failure.clone())),
        verified(VerifyPhase::Post, VerifyOutcome::Failed(failure)),
        judged(JudgeVerdict::Pass, "fine"),
        judged(JudgeVerdict::Halt, "stop"),
        advancing(None),
        advancing(Some("t1")),
        ending(None),
        ending(Some("c1")),
    ];
    explore(&all, 4, &mut Vec::new(), &SuccessEnd::default());
}
