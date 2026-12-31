//! `roll: mark safe`: the decisions and the roll coordinator's mark row, over a real state
//! writer in a temporary directory and an injected clock. Nothing sleeps.

use bongos_project_repo_model::CompatibilityMark;
use bongos_supervision_model::compat::{Kind, Mark};
use bongos_supervision_model::roll::{LaneCommit, lane_key};
use bongos_work_model::AuthorKind;
use tempfile::TempDir;

use crate::compatibility_mark::never_safe_message;
use crate::core::heal_store::HealOp;
use crate::core::roll_error::{REASON_NEEDED, RecordedAuthor};
use crate::roll::roll_coordinator_tests::{NOW, PROMPT, bare_roll};
use crate::roll::roll_mark::decide_open_mark;

fn author(kind: AuthorKind, name: &str) -> RecordedAuthor {
    RecordedAuthor {
        kind,
        name: name.into(),
    }
}

fn refusal(kind: &str, name: &str) -> String {
    format!(
        "this change was written by {kind} {name}; its author sets the mark. It needs every \
         lane stopped, or land a revert"
    )
}

#[test]
fn an_open_working_copy_of_the_person_lands_with_the_mark_and_the_reason() {
    let kim = author(AuthorKind::Person, "kim");
    assert_eq!(
        decide_open_mark(&kim, true, "kim", " prompt wording only "),
        Ok(CompatibilityMark {
            safe: true,
            reason: "prompt wording only".into()
        })
    );
    // A person read back from the state is a claim; the marking person is the one at the window.
    let claimed = author(AuthorKind::PersonClaimed, "kim");
    assert!(decide_open_mark(&claimed, true, "kim", "why").is_ok());
}

#[test]
fn a_working_copy_that_is_not_the_persons_own_open_one_is_refused() {
    let kim = author(AuthorKind::Person, "kim");
    for other in [
        author(AuthorKind::Agent, "kim"),
        author(AuthorKind::Healer, "healer"),
        author(AuthorKind::Person, "lee"),
    ] {
        let refused = decide_open_mark(&other, true, "kim", "why")
            .unwrap_err()
            .to_string();
        assert!(refused.contains("not yours"), "{refused}");
    }
    assert!(decide_open_mark(&kim, false, "kim", "why").is_err());
    assert_eq!(
        decide_open_mark(&kim, true, "kim", "  "),
        Err(REASON_NEEDED.to_string())
    );
}

#[test]
fn a_landed_change_a_person_wrote_gets_the_persons_mark_row() {
    let root = TempDir::new().unwrap();
    let roll = bare_roll(&root, 3);
    roll.repo.land(&[(PROMPT, Some("a"), "b")], "", "");
    roll.coordinator.verified_commit_changed().unwrap();
    assert_eq!(roll.coordinator.changes().unwrap()[0].kind, Kind::StopFirst);

    let message = roll
        .coordinator
        .mark_safe(
            2,
            "kim",
            "wording only",
            Some(&author(AuthorKind::PersonClaimed, "kim")),
        )
        .unwrap();
    assert!(message.contains("marked safe by kim"), "{message}");
    let row = roll.coordinator.changes().unwrap()[0].clone();
    assert_eq!((row.kind, row.mark), (Kind::Marked, Mark::Safe));
    assert_eq!(row.reason, "marked safe: wording only");
    assert_eq!(
        (row.set_by.kind.as_str(), row.set_by.name.as_str()),
        ("person", "kim")
    );
    let rows = roll.store.scan("roll", "mark/").unwrap();
    assert_eq!(rows.len(), 1, "one person mark row");
    // A second mark finds it marked.
    let again = roll
        .coordinator
        .mark_safe(2, "kim", "x", Some(&author(AuthorKind::Person, "kim")))
        .unwrap_err()
        .to_string();
    assert!(again.contains("marked already"), "{again}");
}

#[test]
fn a_landed_change_someone_else_wrote_is_refused_with_who_wrote_it() {
    let root = TempDir::new().unwrap();
    let roll = bare_roll(&root, 3);
    // The commit's trailer claims kim; only the recorded author counts.
    roll.repo.land(
        &[(PROMPT, Some("a"), "b")],
        "",
        "Bongos-Author-Kind: person\nBongos-Author: kim",
    );
    roll.coordinator.verified_commit_changed().unwrap();
    for (recorded, expected) in [
        (
            Some(author(AuthorKind::Agent, "bot")),
            refusal("agent", "bot"),
        ),
        (
            Some(author(AuthorKind::Healer, "healer")),
            refusal("healer", "healer"),
        ),
        (
            Some(author(AuthorKind::Workflow, "nightly")),
            refusal("workflow", "nightly"),
        ),
        (
            Some(author(AuthorKind::PersonClaimed, "lee")),
            refusal("person", "lee"),
        ),
        (
            None,
            "this change was written by nobody; its author sets the mark. It needs every lane \
             stopped, or land a revert"
                .to_string(),
        ),
    ] {
        let refused = roll
            .coordinator
            .mark_safe(2, "kim", "why", recorded.as_ref())
            .unwrap_err()
            .to_string();
        assert_eq!(refused, expected);
    }
    assert!(roll.store.scan("roll", "mark/").unwrap().is_empty());
    assert_eq!(roll.coordinator.changes().unwrap()[0].mark, Mark::None);
}

#[test]
fn a_never_safe_change_is_refused_with_the_classifiers_message() {
    let root = TempDir::new().unwrap();
    let roll = bare_roll(&root, 3);
    roll.repo.land(&[("lanes/a.toml", None, "x")], "", "");
    roll.coordinator.verified_commit_changed().unwrap();
    let refused = roll
        .coordinator
        .mark_safe(2, "kim", "why", Some(&author(AuthorKind::Person, "kim")))
        .unwrap_err()
        .to_string();
    assert_eq!(refused, never_safe_message("lanes/a.toml (lane files)"));
    assert!(roll.store.scan("roll", "mark/").unwrap().is_empty());
}

#[test]
fn a_change_a_lane_has_taken_cannot_be_marked() {
    let root = TempDir::new().unwrap();
    let roll = bare_roll(&root, 3);
    roll.repo.land(&[(PROMPT, Some("a"), "b")], "", "");
    roll.coordinator.verified_commit_changed().unwrap();
    let taken = LaneCommit {
        commit: "c2".into(),
        run: "run-1".into(),
        at: NOW,
    };
    roll.store
        .commit(&[HealOp::put_roll(lane_key("build-1"), taken.to_json())])
        .unwrap();
    let refused = roll
        .coordinator
        .mark_safe(2, "kim", "why", Some(&author(AuthorKind::Person, "kim")))
        .unwrap_err()
        .to_string();
    assert!(refused.contains("taken by build-1"), "{refused}");
}
