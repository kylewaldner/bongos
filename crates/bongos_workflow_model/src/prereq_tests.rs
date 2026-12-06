//! Prerequisite reports, the parked wait in the replayed run state, and the schema field.

use bongos_work_model::UnblockPoint;
use serde_json::{Value, json};

use crate::definition::parse;
use crate::prereq::{
    PrereqCleared, PrereqPoint, PrereqReport, PrereqWait, more_than_one_report, reached_text,
};
use crate::record::{Attention, Event, NodeKey, ResumeWhy, replay};
use crate::scheduler::{Limits, step};
use crate::schema::{OutputSchema, validate};

const TARGET: &str = "00000000-0000-7000-8000-000000000003";
const TODO: &str = "00000000-0000-7000-8000-000000000007";

fn work() -> NodeKey {
    NodeKey::new("work", 1)
}

fn report() -> Value {
    json!({
        "bongos_prerequisite": {
            "target": TARGET,
            "needs": "the parser module",
            "why": "the step calls it",
        }
    })
}

fn finished(try_number: u32, result: Value, session: &str) -> Vec<Event> {
    vec![
        Event::NodeStarted {
            key: work(),
            try_number,
            pid: 10,
            pid_start_time: 1,
        },
        Event::NodeFinished {
            key: work(),
            try_number,
            result: Some(result),
            failure: None,
            cost_usd: 0.0,
            turns: None,
            elapsed_ms: 0,
            session_id: Some(session.to_string()),
            confinement_refusals: Vec::new(),
            tokens: None,
        },
    ]
}

fn wait() -> PrereqWait {
    PrereqWait::from_report(
        &PrereqReport::from_result(&report()).unwrap(),
        "2026-01-01T00:00:00Z",
        "Add the parser".to_string(),
    )
}

fn parked() -> Vec<Event> {
    let mut events = vec![Event::Created];
    events.extend(finished(1, report(), "sess-p"));
    events.push(Event::PrereqWaitStarted {
        key: work(),
        wait: wait(),
    });
    events
}

#[test]
fn a_report_names_its_target_point_and_todo() {
    let report = PrereqReport::from_result(&report()).unwrap();
    assert_eq!(report.target, TARGET);
    assert_eq!(report.todo, None);
    assert_eq!(report.point, PrereqPoint::Task(UnblockPoint::Merged));
    let review = PrereqReport::from_result(&json!({
        "bongos_prerequisite": { "target": TARGET, "point": "review", "needs": "n", "why": "w" }
    }))
    .unwrap();
    assert_eq!(review.point, PrereqPoint::Task(UnblockPoint::Review));
    // A todo's point is "done", whatever the report says.
    let todo = PrereqReport::from_result(&json!({
        "bongos_prerequisite": {
            "target": format!("{TARGET}/{TODO}"), "point": "review", "needs": "n", "why": "w"
        }
    }))
    .unwrap();
    assert_eq!(todo.target, TARGET);
    assert_eq!(todo.todo.as_deref(), Some(TODO));
    assert_eq!(todo.point, PrereqPoint::TodoDone);
    for bad in [
        json!({ "summary": "x" }),
        json!({ "bongos_prerequisite": null }),
        json!({ "bongos_prerequisite": { "target": " ", "needs": "n", "why": "w" } }),
        json!({ "bongos_prerequisite": { "target": format!("{TARGET}/"), "needs": "n", "why": "w" } }),
        json!({ "bongos_prerequisite": "later" }),
    ] {
        assert_eq!(PrereqReport::from_result(&bad), None, "{bad}");
    }
}

#[test]
fn a_report_beside_a_stop_or_question_is_more_than_one() {
    let mut both = report();
    assert!(!more_than_one_report(&both));
    both["bongos_stop"] = json!({ "item": "secret", "detail": "d" });
    assert!(more_than_one_report(&both));
    let mut asked = report();
    asked["bongos_question"] = json!({ "question": "q" });
    assert!(more_than_one_report(&asked));
    let mut nulled = report();
    nulled["bongos_stop"] = Value::Null;
    assert!(!more_than_one_report(&nulled));
    // Without a prerequisite, a stop and a question are the earlier rules' to judge.
    assert!(!more_than_one_report(&json!({
        "bongos_stop": { "item": "a", "detail": "b" },
        "bongos_question": { "question": "q" },
    })));
}

#[test]
fn a_reported_prerequisite_is_due_until_its_wait_is_appended() {
    let mut events = vec![Event::Created];
    events.extend(finished(1, report(), "sess-p"));
    let state = replay(&events);
    let due = state.prereqs_due();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].0, work());
    assert_eq!(due[0].1.target, TARGET);
    // A crash before the wait is written: the log still calls for it.
    let state = replay(&parked());
    assert!(state.prereqs_due().is_empty());
}

#[test]
fn a_parked_step_is_waiting_on_work_and_is_no_failure() {
    let state = replay(&parked());
    assert_eq!(state.prereq_waits.get(&work()), Some(&wait()));
    assert_eq!(state.prereq_reports.get(&work()), Some(&1));
    assert!(
        state
            .finished
            .iter()
            .all(|finished| finished.failure.is_none())
    );
    assert_eq!(state.ended, None);
    assert!(state.running.is_empty());
    assert_eq!(
        state.attention(),
        Some(Attention::WaitingOnWork(
            "Waiting on work: Add the parser (merged), for the parser module".to_string()
        ))
    );
    assert_eq!(state.resume_due(&work()), None);
    // The scheduler starts and ends nothing while a step is parked.
    let definition = parse(
        "schema = 1\nname = \"s\"\nstart = \"work\"\n[nodes.work]\nkind = \"agent\"\nprompt = \"p\"\noutput = { summary = { type = \"text\", optional = true } }\nroutes = [{ to = \"done\" }]\n[ends.done]\nkind = \"success\"\n",
    )
    .unwrap();
    assert!(step(&definition, &state, &Limits::default(), 4).is_empty());
}

#[test]
fn a_clear_resumes_the_same_session_once_and_a_second_clear_changes_nothing() {
    let text = reached_text(
        "Add the parser",
        &PrereqPoint::Task(UnblockPoint::Merged),
        None,
    );
    let mut events = parked();
    events.push(Event::PrereqWaitCleared {
        key: work(),
        by: PrereqCleared::Reached,
        text: text.clone(),
    });
    let state = replay(&events);
    assert!(state.prereq_waits.is_empty());
    assert_eq!(state.attention(), None);
    assert_eq!(
        state.resume_due(&work()),
        Some(("sess-p".to_string(), ResumeWhy::Prerequisite))
    );
    let reply = &state.replies[&work()];
    assert_eq!(reply.text, text);
    assert_eq!(reply.header(), "Prerequisite reached:");
    assert!(state.prereqs_due().is_empty());

    // The second clear finds no open wait.
    events.push(Event::PrereqWaitCleared {
        key: work(),
        by: PrereqCleared::Reached,
        text: "again".to_string(),
    });
    let again = replay(&events);
    assert_eq!(again.replies[&work()].text, text);
    assert_eq!(again.env_cleared, state.env_cleared);

    // The rerun starts: the reply is spent, the count of reports stays.
    events.extend(finished(2, json!({ "summary": "done" }), "sess-p"));
    let state = replay(&events);
    assert!(state.replies.is_empty());
    assert_eq!(state.prereq_reports.get(&work()), Some(&1));
    assert!(state.prereqs_due().is_empty());
}

#[test]
fn reports_are_counted_across_cleared_waits() {
    let mut events = parked();
    for n in 2..=4 {
        events.push(Event::PrereqWaitCleared {
            key: work(),
            by: PrereqCleared::Reached,
            text: "t".to_string(),
        });
        events.extend(finished(n, report(), "sess-p"));
        events.push(Event::PrereqWaitStarted {
            key: work(),
            wait: wait(),
        });
    }
    assert_eq!(replay(&events).prereq_reports.get(&work()), Some(&4));
}

#[test]
fn the_reached_text_names_the_result_when_there_is_one() {
    let point = PrereqPoint::Task(UnblockPoint::Merged);
    assert_eq!(
        reached_text(
            "Add the parser",
            &point,
            Some("https://example.invalid/pr/7")
        ),
        "The prerequisite Add the parser has reached merged; its result is \
         https://example.invalid/pr/7. Continue."
    );
    assert_eq!(
        reached_text("Lexer: write it", &PrereqPoint::TodoDone, Some(" ")),
        "The prerequisite Lexer: write it has reached done. Continue."
    );
}

fn summary_schema() -> OutputSchema {
    let definition = parse(
        "schema = 1\nname = \"s\"\nstart = \"a\"\n[nodes.a]\nkind = \"agent\"\noutput = { summary = { type = \"text\" } }\n",
    )
    .unwrap();
    OutputSchema::from_fields(&definition.nodes[0].output).unwrap()
}

#[test]
fn with_the_setting_off_the_field_is_not_in_the_schema() {
    let schema = summary_schema();
    for program in [false, true] {
        let off = schema.with_engine_fields_for(program, false).unwrap();
        assert!(
            off.document()["properties"]
                .get("bongos_prerequisite")
                .is_none()
        );
        assert_eq!(off, schema.with_engine_fields(program).unwrap());
        // A report is then a field the node does not have.
        assert!(validate(&off, &report()).is_err());
    }
}

#[test]
fn with_the_setting_on_a_report_owes_no_declared_field() {
    let schema = summary_schema();
    for program in [false, true] {
        let on = schema.with_engine_fields_for(program, true).unwrap();
        assert!(
            on.document()["properties"]
                .get("bongos_prerequisite")
                .is_some()
        );
        assert_eq!(validate(&on, &report()), Ok(()));
        // Without a report the declared fields are owed as before.
        assert!(validate(&on, &json!({})).is_err());
        let bad = json!({ "bongos_prerequisite": { "target": TARGET } });
        assert!(validate(&on, &bad).is_err());
    }
}
