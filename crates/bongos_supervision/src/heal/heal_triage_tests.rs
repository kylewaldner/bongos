//! The triage step of a heal: the strict check of the block, the class rules and the heal log.

use bongos_supervision_model::heal::{HealLogRow, HealNow, LOG_PREFIX};
use bongos_supervision_model::router::AlertRow;
use bongos_supervision_model::watchers::To;
use bongos_workflow_model::FailureClass;

use crate::core::heal_store::{HEAL_NAMESPACE, HealStore};
use crate::heal::heal_coordinator::Outcome;
use crate::heal::heal_coordinator_tests::{Fixture, PROJECT, alert, facts};
use crate::heal::heal_seams::RunFacts;
use crate::heal::heal_triage::TriageOutcome;

const KEY: &str = "definition:node output invalid:work";
const HEAL_RUN: &str = "heal-run-1";

fn failed(class: FailureClass) -> RunFacts {
    RunFacts {
        failure_key: Some(KEY.into()),
        failure_class: Some(class),
        ..facts("build", "job1")
    }
}

fn halt() -> AlertRow {
    alert(1, "halt", KEY, "r1", To::Healer)
}

fn block(cause: &str, layer: &str, action: &str, comment: Option<&str>) -> String {
    let comment = comment
        .map(|text| format!(", \"revise_comment\": \"{text}\""))
        .unwrap_or_default();
    format!(
        "Triage done.\n\n```json\n{{\"cause\": \"{cause}\", \"evidence\": [\"prompts/work.md\"], \"layer\": \"{layer}\", \"action\": \"{action}\"{comment}, \"suspicions\": []}}\n```\n"
    )
}

fn rows(fixture: &Fixture) -> Vec<HealLogRow> {
    fixture
        .store
        .scan(HEAL_NAMESPACE, LOG_PREFIX)
        .unwrap()
        .into_iter()
        .map(|(_, value)| {
            HealLogRow::from_json(crate::core::heal_store::json_of(&value).unwrap()).unwrap()
        })
        .collect()
}

fn started(class: FailureClass) -> (Fixture, String) {
    let fixture = Fixture::new();
    fixture.run("r1", failed(class));
    let heal_id = fixture.started(fixture.offer(&halt()));
    (fixture, heal_id)
}

fn told(fixture: &Fixture) -> Vec<String> {
    fixture.recorder.told.lock().unwrap().clone()
}

#[test]
fn a_definition_failure_goes_on_to_fix_and_keeps_its_cause() {
    let (fixture, heal_id) = started(FailureClass::Definition);
    *fixture.recorder.cost.lock().unwrap() = 0.25;
    let text = block("the prompt omits the output name", "prompt", "edit", None);

    let outcome = fixture
        .coordinator
        .triage_done(&heal_id, HEAL_RUN, &text)
        .unwrap();

    assert_eq!(outcome, Some(TriageOutcome::Fixing));
    // The heal goes on to fix: nothing is cancelled and the row comes when the heal ends.
    assert!(rows(&fixture).is_empty());
    assert!(told(&fixture).is_empty());
    let active = fixture.coordinator.active_heal("build").unwrap().unwrap();
    assert_eq!(
        active.cause.as_deref(),
        Some("the prompt omits the output name")
    );
}

#[test]
fn a_triage_with_no_cause_is_refused_and_logged() {
    for (cause, layer) in [("", "prompt"), ("unknown", "prompt"), (" Unknown ", "task")] {
        let (fixture, heal_id) = started(FailureClass::Definition);
        let text = block(cause, layer, "edit", None);

        let outcome = fixture
            .coordinator
            .triage_done(&heal_id, HEAL_RUN, &text)
            .unwrap();

        assert_eq!(
            outcome,
            Some(TriageOutcome::Refused {
                reason: "triage stated no cause".into()
            })
        );
        let rows = rows(&fixture);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].action, "refused: triage stated no cause");
        assert_eq!(rows[0].key, KEY);
        assert!(told(&fixture).contains(&format!(
            "cancel {HEAL_RUN}: refused: triage stated no cause"
        )));
        let inbox = fixture.recorder.inbox.lock().unwrap();
        assert!(inbox[0].body.contains("refused: triage stated no cause"));
    }
}

#[test]
fn a_valid_cause_with_layer_unknown_is_not_refused() {
    let (fixture, heal_id) = started(FailureClass::Definition);
    let text = block("a real cause", "unknown", "edit", None);

    let outcome = fixture
        .coordinator
        .triage_done(&heal_id, HEAL_RUN, &text)
        .unwrap();

    assert_eq!(outcome, Some(TriageOutcome::Fixing));
}

#[test]
fn a_merge_conflict_failure_never_edits_whatever_triage_concludes() {
    let cases = [
        (
            "edit",
            None,
            "person (task failure; the healer edits nothing)",
        ),
        (
            "person",
            None,
            "person (task failure; the healer edits nothing)",
        ),
        ("retry", None, "retry"),
        ("revise", Some("use the other file"), "revise"),
    ];
    for (action, comment, logged) in cases {
        let (fixture, heal_id) = started(FailureClass::Task);
        let text = block("the branches disagree", "prompt", action, comment);

        let outcome = fixture
            .coordinator
            .triage_done(&heal_id, HEAL_RUN, &text)
            .unwrap();

        assert_ne!(outcome, Some(TriageOutcome::Fixing), "{action}");
        let rows = rows(&fixture);
        assert_eq!(rows.len(), 1, "{action}");
        assert_eq!(rows[0].action, logged, "{action}");
        assert_eq!(rows[0].class, "task");
        let mut expected = vec![
            format!("cancel {HEAL_RUN}: task class: {action}"),
            format!("abandon {heal_id}"),
        ];
        match action {
            "retry" => expected.push(format!("retry r1 {KEY} false")),
            "revise" => expected.push(format!("revise r1 {KEY}: use the other file")),
            _ => {}
        }
        assert_eq!(told(&fixture), expected, "{action}");
        let notified = fixture.recorder.inbox.lock().unwrap().len();
        assert_eq!(
            notified,
            usize::from(logged.starts_with("person")),
            "{action}"
        );
    }
}

#[test]
fn an_engine_that_refuses_a_retry_sends_the_run_to_the_person() {
    let (fixture, heal_id) = started(FailureClass::Task);
    *fixture.recorder.refuse_retry.lock().unwrap() = Some("the node is running".into());
    let text = block("flaky", "task", "retry", None);

    let outcome = fixture
        .coordinator
        .triage_done(&heal_id, HEAL_RUN, &text)
        .unwrap();

    assert!(
        matches!(outcome, Some(TriageOutcome::Person { .. })),
        "{outcome:?}"
    );
    assert_eq!(
        rows(&fixture)[0].action,
        "person (retry failed: the node is running)"
    );
}

#[test]
fn an_invalid_triage_block_is_rejected_with_the_schema_path_and_the_value() {
    let (fixture, heal_id) = started(FailureClass::Definition);
    let text = block("the prompt", "gremlins", "edit", None);

    let outcome = fixture
        .coordinator
        .triage_done(&heal_id, HEAL_RUN, &text)
        .unwrap();

    let Some(TriageOutcome::Refused { reason }) = outcome else {
        panic!("expected a refusal, got {outcome:?}");
    };
    assert!(
        reason.contains("`/layer`") && reason.contains("\"gremlins\""),
        "{reason}"
    );
    let rows = rows(&fixture);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].action.starts_with("refused: triage block rejected"));
    assert!(rows[0].action.contains("`/layer`"));
    assert_eq!(
        told(&fixture).len(),
        2,
        "cancelled and abandoned, nothing else"
    );
}

#[test]
fn a_triage_block_in_a_realistic_final_message_is_read_and_a_missing_block_is_refused() {
    let (fixture, heal_id) = started(FailureClass::Definition);
    let message = "I read the stream and the prompt.\n\n```text\nnot the result\n```\n\nThe result:\n\n```json\n{\"cause\": \"the schema asks for summary; the prompt never says so\", \"evidence\": [\"stream.jsonl line 12\", \"prompts/work.md\"], \"layer\": \"prompt\", \"action\": \"edit\", \"suspicions\": [\"the notes may be stale\"]}\n```\n";
    let outcome = fixture
        .coordinator
        .triage_done(&heal_id, HEAL_RUN, message)
        .unwrap();
    assert_eq!(outcome, Some(TriageOutcome::Fixing));

    let (fixture, heal_id) = started(FailureClass::Definition);
    let outcome = fixture
        .coordinator
        .triage_done(&heal_id, HEAL_RUN, "I could not tell.")
        .unwrap();
    let Some(TriageOutcome::Refused { reason }) = outcome else {
        panic!("expected a refusal, got {outcome:?}");
    };
    assert!(reason.contains("no structured result"), "{reason}");
}

#[test]
fn heal_now_on_a_run_parked_on_a_prerequisite_starts_nothing_and_says_why() {
    let fixture = Fixture::new();
    fixture.run(
        "r1",
        RunFacts {
            prerequisite_only: true,
            waits_on: Some("run-9".into()),
            ..facts("build", "job1")
        },
    );

    let outcome = fixture
        .coordinator
        .heal_now_with(&HealNow {
            run: "r1".into(),
            person: Some("ada".into()),
            allow_edit: true,
        })
        .unwrap();

    assert_eq!(
        outcome,
        Outcome::Declined {
            message: "this run waits on run-9 (a prerequisite, not a failure); answer it from the Waits tab or adopt the target".into()
        }
    );
    assert_eq!(fixture.coordinator.active_heal("build").unwrap(), None);
    assert!(rows(&fixture).is_empty());
}

#[test]
fn a_triage_retry_for_a_parked_key_is_skipped_and_goes_to_the_person() {
    for (action, comment) in [("retry", None), ("revise", Some("again"))] {
        let (fixture, heal_id) = started(FailureClass::Task);
        fixture.run(
            "r1",
            RunFacts {
                prerequisite_only: true,
                waits_on: Some("run-9".into()),
                ..failed(FailureClass::Task)
            },
        );
        let text = block("waiting", "task", action, comment);

        let outcome = fixture
            .coordinator
            .triage_done(&heal_id, HEAL_RUN, &text)
            .unwrap();

        assert_eq!(
            outcome,
            Some(TriageOutcome::Person {
                reason: "skipped: waiting on a prerequisite".into()
            })
        );
        assert_eq!(
            rows(&fixture)[0].action,
            "skipped: waiting on a prerequisite"
        );
        assert!(
            told(&fixture)
                .iter()
                .all(|line| !line.starts_with("retry") && !line.starts_with("revise")),
            "{:?}",
            told(&fixture)
        );
        assert_eq!(fixture.recorder.inbox.lock().unwrap().len(), 1);
    }
}

fn now(person: Option<&str>, allow_edit: bool) -> HealNow {
    HealNow {
        run: "r1".into(),
        person: person.map(str::to_string),
        allow_edit,
    }
}

fn heal_now_then_triage(request: &HealNow) -> (Fixture, TriageOutcome) {
    let fixture = Fixture::new();
    fixture.run("r1", failed(FailureClass::Task));
    let heal_id = fixture.started(fixture.coordinator.heal_now_with(request).unwrap());
    let text = block("a stale answer", "prompt", "edit", None);
    let outcome = fixture
        .coordinator
        .triage_done(&heal_id, HEAL_RUN, &text)
        .unwrap()
        .unwrap();
    (fixture, outcome)
}

#[test]
fn heal_now_on_a_non_definition_failure_edits_only_with_a_persons_yes() {
    let (fixture, outcome) = heal_now_then_triage(&now(Some("ada"), true));
    assert_eq!(outcome, TriageOutcome::Fixing);
    let active = fixture.coordinator.active_heal("build").unwrap().unwrap();
    assert_eq!(
        crate::heal::heal_triage::class_label(&active),
        "definition (by ada)"
    );

    for refused in [now(Some("ada"), false), now(None, true), now(None, false)] {
        let (fixture, outcome) = heal_now_then_triage(&refused);
        assert!(
            matches!(outcome, TriageOutcome::Person { .. }),
            "{refused:?}"
        );
        assert_eq!(rows(&fixture)[0].class, "task", "{refused:?}");
    }
}

#[test]
fn heal_now_on_a_definition_failure_needs_no_yes_and_records_no_person() {
    let fixture = Fixture::new();
    fixture.run("r1", failed(FailureClass::Definition));
    let heal_id = fixture.started(
        fixture
            .coordinator
            .heal_now_with(&now(None, false))
            .unwrap(),
    );
    let text = block("the prompt", "prompt", "edit", None);
    let outcome = fixture
        .coordinator
        .triage_done(&heal_id, HEAL_RUN, &text)
        .unwrap();
    assert_eq!(outcome, Some(TriageOutcome::Fixing));
    let active = fixture.coordinator.active_heal("build").unwrap().unwrap();
    assert_eq!(crate::heal::heal_triage::class_label(&active), "definition");
}

#[test]
fn a_triage_for_a_heal_that_is_not_in_progress_does_nothing() {
    let fixture = Fixture::new();
    let text = block("x", "prompt", "edit", None);
    assert_eq!(
        fixture
            .coordinator
            .triage_done("heal-9", HEAL_RUN, &text)
            .unwrap(),
        None
    );
    assert!(rows(&fixture).is_empty());
    assert_eq!(PROJECT, fixture.coordinator.project());
}
