//! Questions, decisions and blocked steps in the replayed run state.

use serde_json::json;

use crate::record::{
    Attention, DecisionEntry, Event, NodeKey, Question, ResumeWhy, StopItem, replay,
};

fn work() -> NodeKey {
    NodeKey::new("work", 1)
}

fn started_and_finished(session: &str) -> Vec<Event> {
    vec![
        Event::Created,
        Event::NodeStarted {
            key: work(),
            try_number: 1,
            pid: 10,
            pid_start_time: 1,
        },
        Event::NodeFinished {
            key: work(),
            try_number: 1,
            result: Some(json!({ "summary": "asked" })),
            failure: None,
            cost_usd: 0.0,
            turns: None,
            elapsed_ms: 0,
            session_id: Some(session.to_string()),
            confinement_refusals: Vec::new(),
            tokens: None,
            stop: Default::default(),
        },
    ]
}

fn question() -> Question {
    Question {
        question: "Which parser?".to_string(),
        options: vec!["nom".to_string(), "pest".to_string()],
        recommended: None,
        why: String::new(),
    }
}

#[test]
fn the_default_is_the_recommended_option_else_the_first() {
    let mut asked = question();
    assert_eq!(asked.default_option(), Some("nom"));
    asked.recommended = Some("pest".to_string());
    assert_eq!(asked.default_option(), Some("pest"));
    asked.recommended = None;
    asked.options.clear();
    assert_eq!(asked.default_option(), None);
    assert_eq!(
        Question::from_value(&json!({ "question": "Go on?", "recommended": "yes" }))
            .unwrap()
            .default_option(),
        Some("yes")
    );
    assert_eq!(Question::from_value(&json!(null)), None);
}

#[test]
fn a_held_question_waits_on_you_and_its_answer_resumes_the_session() {
    let mut events = started_and_finished("sess-q");
    events.push(Event::QuestionHeld {
        key: work(),
        question: question(),
    });
    let state = replay(&events);
    assert_eq!(
        state.attention(),
        Some(Attention::WaitingOnYou(
            "Waiting on you: question: Which parser?".to_string()
        ))
    );
    assert_eq!(state.resume_due(&work()), None);

    events.push(Event::QuestionAnswered {
        key: work(),
        answer: "pest".to_string(),
        by: "kyle".to_string(),
    });
    let state = replay(&events);
    assert!(state.questions.is_empty());
    assert_eq!(state.attention(), None);
    assert_eq!(
        state.resume_due(&work()),
        Some(("sess-q".to_string(), ResumeWhy::Answer))
    );
    let reply = &state.replies[&work()];
    assert_eq!(reply.text, "Answer: pest");
    assert_eq!(reply.answered, "Which parser?\npest");
    assert!(state.env_cleared.contains(&work()));
}

#[test]
fn a_decision_that_answers_the_question_resumes_with_the_default() {
    let mut events = started_and_finished("sess-d");
    events.push(Event::DecisionRecorded {
        key: work(),
        decision_id: "d-1".to_string(),
        decision: DecisionEntry {
            question: "Which parser?".to_string(),
            options: vec!["nom".to_string()],
            default: "nom".to_string(),
            why: String::new(),
        },
        resumes: true,
    });
    let state = replay(&events);
    assert_eq!(state.decisions.len(), 1);
    assert_eq!(state.question_decisions["work"], 1);
    assert_eq!(
        state.replies[&work()].text,
        "This run is unattended. Take `nom` and continue."
    );
    assert_eq!(
        state.resume_due(&work()),
        Some(("sess-d".to_string(), ResumeWhy::Decision))
    );
}

#[test]
fn a_blocked_step_waits_on_you_until_unblocked() {
    let mut events = started_and_finished("sess-b");
    events.push(Event::Blocked {
        key: work(),
        stop: StopItem {
            id: "deletions".to_string(),
            text: String::new(),
            detail: "deleted 34 files, plan allows 20".to_string(),
        },
    });
    let state = replay(&events);
    assert_eq!(
        state.attention(),
        Some(Attention::WaitingOnYou(
            "Waiting on you: stop list, deletions: deleted 34 files, plan allows 20".to_string()
        ))
    );
    assert!(state.ended.is_none());
    events.push(Event::Unblocked {
        key: work(),
        by: "kyle".to_string(),
        answer: Some("keep them".to_string()),
        rerun: false,
    });
    let state = replay(&events);
    assert!(state.blocked.is_empty());
    assert!(state.unblocked.contains(&work()));
    assert_eq!(
        state.resume_due(&work()),
        Some(("sess-b".to_string(), ResumeWhy::Answer))
    );
}

#[test]
fn the_new_events_round_trip_through_json() {
    for event in [
        Event::QuestionHeld {
            key: work(),
            question: question(),
        },
        Event::Unblocked {
            key: work(),
            by: "kyle".to_string(),
            answer: None,
            rerun: true,
        },
    ] {
        let line = serde_json::to_string(&event).unwrap();
        assert_eq!(serde_json::from_str::<Event>(&line).unwrap(), event);
    }
}
