use crate::brief::*;
use crate::heal::HealLogRow;
use crate::triage::*;

fn row(run: &str, action: &str) -> HealLogRow {
    HealLogRow {
        at: 42,
        run: run.into(),
        workflow: "build".into(),
        key: "work:exit".into(),
        action: action.into(),
        class: "definition".into(),
        cause: "the prompt omits the schema".into(),
        cost_usd: 0.5,
        ..HealLogRow::default()
    }
}

fn input() -> BriefInput {
    BriefInput {
        notes: "Always name the output file.\n".into(),
        log_rows: vec![row("run-1", "would fix"), row("run-2", "retry")],
        failure: BriefFailure {
            class: "definition".into(),
            reason: "node output invalid".into(),
            key: "definition:node output invalid:work".into(),
            detail: "missing field summary".into(),
            node: "work".into(),
        },
        evidence: BriefEvidence {
            stream: "/runs/run-3/stream.jsonl".into(),
            policy: "/runs/run-3/policy.jsonl".into(),
        },
        watcher_reports: vec![WatcherReport {
            watcher: "stall".into(),
            text: "no output for 10 minutes".into(),
        }],
        wait: None,
        recurrence: None,
        recurring: false,
        class_by_person: None,
        overrun: None,
    }
}

#[test]
fn brief_holds_notes_log_rows_failure_evidence_pointers_and_watcher_reports() {
    let text = build(input());
    assert!(text.contains("Always name the output file."));
    assert!(text.contains("run run-1") && text.contains("action retry"));
    assert!(text.contains("- reason: node output invalid"));
    assert!(text.contains("- key: definition:node output invalid:work"));
    assert!(text.contains("- node: work"));
    assert!(text.contains("- detail: missing field summary"));
    assert!(text.contains("/runs/run-3/stream.jsonl"));
    assert!(text.contains("/runs/run-3/policy.jsonl"));
    assert!(text.contains("- stall: no output for 10 minutes"));
    assert!(!text.contains("## Waiting list") && !text.contains("## Recurrence"));
    assert!(!text.contains("(by "));
}

#[test]
fn brief_renders_wait_recurrence_and_the_class_marker_when_present() {
    let mut with = input();
    with.wait = Some("waits on run-9 (will arrive)".into());
    with.recurrence = Some("third time this week".into());
    with.class_by_person = Some("ada".into());
    let text = build(with);
    assert!(text.contains("## Waiting list\n\nwaits on run-9 (will arrive)"));
    assert!(text.contains("## Recurrence\n\nthird time this week"));
    assert!(text.contains("class: definition (by ada)"));
}

#[test]
fn brief_without_notes_or_log_rows_says_so() {
    let mut empty = input();
    empty.notes = "  \n".into();
    empty.log_rows.clear();
    empty.watcher_reports.clear();
    let text = build(empty);
    assert!(text.contains("(the workflow has no notes yet)"));
    assert!(text.contains("(no earlier heal of this workflow)"));
    assert!(text.contains("(no watcher reported on this run)"));
}

const VALID: &str = "The failure is the prompt.\n\n```json\n{\"cause\": \"the prompt omits the output name\", \"evidence\": [\"prompts/work.md\"], \"layer\": \"prompt\", \"action\": \"edit\", \"suspicions\": []}\n```\n";

#[test]
fn triage_reads_a_valid_fenced_block() {
    let triage = parse_triage(VALID).unwrap();
    assert_eq!(triage.cause, "the prompt omits the output name");
    assert_eq!(triage.layer, "prompt");
    assert_eq!(triage.action, TriageAction::Edit);
    assert_eq!(triage.evidence, vec!["prompts/work.md".to_string()]);
    assert_eq!(triage.revise_comment, None);
    assert!(!triage.no_cause());
}

#[test]
fn triage_rejection_names_the_schema_path_and_the_value() {
    let text = VALID.replace("\"layer\": \"prompt\"", "\"layer\": \"gremlins\"");
    let error = parse_triage(&text).unwrap_err();
    assert!(error.contains("`/layer`"), "{error}");
    assert!(error.contains("\"gremlins\""), "{error}");
    let text = VALID.replace("\"evidence\": [\"prompts/work.md\"]", "\"evidence\": [3]");
    let error = parse_triage(&text).unwrap_err();
    assert!(
        error.contains("`/evidence/0`") && error.contains('3'),
        "{error}"
    );
    let text = VALID.replace(", \"suspicions\": []", "");
    let error = parse_triage(&text).unwrap_err();
    assert!(error.contains("`/suspicions`"), "{error}");
}

#[test]
fn triage_rejects_an_unknown_field_and_a_missing_block() {
    let text = VALID.replace("\"suspicions\": []", "\"suspicions\": [], \"extra\": 1");
    assert!(parse_triage(&text).unwrap_err().contains("`/extra`"));
    let error = parse_triage("I could not tell.").unwrap_err();
    assert!(error.contains("no structured result"), "{error}");
}

#[test]
fn triage_states_no_cause_only_for_an_empty_or_unknown_cause() {
    for (from, to) in [
        ("the prompt omits the output name", ""),
        ("the prompt omits the output name", "Unknown"),
    ] {
        let triage = parse_triage(&VALID.replace(from, to)).unwrap();
        assert!(triage.no_cause(), "{to}");
    }
    let triage =
        parse_triage(&VALID.replace("\"layer\": \"prompt\"", "\"layer\": \"unknown\"")).unwrap();
    assert!(!triage.no_cause());
}

#[test]
fn a_recurring_brief_says_so_and_asks_for_a_guard() {
    let plain = build(input());
    assert!(!plain.contains("Recurring"));
    let mut recurring = input();
    recurring.recurring = true;
    let text = build(recurring);
    assert!(text.contains("## Recurring"));
    assert!(text.contains("test case or a validation rule"));
}
