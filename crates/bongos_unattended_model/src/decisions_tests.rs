use crate::decisions::{
    Decision, DecisionStatus, decision_key, overturn_key, overturn_reason, render_markdown,
};

fn decision(id: &str, at: &str, question: &str) -> Decision {
    Decision {
        id: id.to_string(),
        question: question.to_string(),
        options: vec!["postgres".to_string(), "sqlite".to_string()],
        default: "sqlite".to_string(),
        why: "fewer moving parts".to_string(),
        run: "run-1".to_string(),
        node: "build".to_string(),
        task: "l1".to_string(),
        at: at.to_string(),
        status: DecisionStatus::Pending,
    }
}

#[test]
fn every_field_and_the_status_are_in_the_entry() {
    let mut accepted = decision("d-1", "2026-03-01T10:00:00Z", "Which store?");
    accepted.status = DecisionStatus::Accepted {
        by: "ana".to_string(),
        at: "2026-03-02T09:00:00Z".to_string(),
    };
    let text = render_markdown(&[accepted]);
    for line in [
        "## Decision d-1: Which store?",
        "- id: d-1",
        "- status: accepted by ana at 2026-03-02T09:00:00Z",
        "- question: Which store?",
        "- options: postgres; sqlite",
        "- default: sqlite",
        "- why: fewer moving parts",
        "- run: run-1",
        "- node: build",
        "- task: l1",
        "- at: 2026-03-01T10:00:00Z",
    ] {
        assert!(text.contains(line), "{line:?} missing in:\n{text}");
    }
}

#[test]
fn entries_are_newest_first_and_one_line_each_field() {
    let old = decision("d-1", "2026-03-01T10:00:00Z", "Old\nquestion");
    let new = decision("d-2", "2026-03-03T10:00:00Z", "New question");
    let text = render_markdown(&[old, new]);
    let new_at = text.find("## Decision d-2").unwrap();
    let old_at = text.find("## Decision d-1: Old question").unwrap();
    assert!(new_at < old_at, "{text}");
    assert_eq!(render_markdown(&[]), "# Decisions\n\nNo decisions yet.\n");
}

#[test]
fn the_rework_goal_names_the_question_the_options_and_the_decision() {
    let decision = decision("d-7", "2026-03-01T10:00:00Z", "Which store?");
    assert_eq!(
        decision.rework_goal("postgres"),
        "Rework: Which store?: use postgres instead of sqlite (decision d-7)"
    );
    assert!(
        decision
            .rework_document("postgres")
            .contains("Take `postgres` instead.")
    );
    assert_eq!(
        overturn_reason("d-7"),
        "overturns decision d-7; a person approves it"
    );
    assert_eq!(decision_key("d-7"), "d/d-7");
    assert_eq!(overturn_key("c-1"), "overturn/c-1");
}

#[test]
fn only_pending_and_accepted_decisions_are_open() {
    assert!(DecisionStatus::Pending.is_open());
    assert!(
        !DecisionStatus::OverturnLanded {
            commit: "abc".to_string()
        }
        .is_open()
    );
}
