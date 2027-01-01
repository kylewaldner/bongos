//! The hand-off's markdown and the file it is written to, with an injected clock.

use std::collections::BTreeMap;

use bongos_supervision_model::router::{AlertState, WakeMode};
use tempfile::TempDir;

use crate::heal::hand_off::{HandOffInput, OpenDecision, file_name, path_in, render, write};
use crate::sections::{LaneCounts, SectionsInput, SupervisionSections};
use crate::sections_tests::{T0, active, alert};
use crate::supervision_rows::SupervisionRows;

fn rows() -> SupervisionRows {
    let mut rows = SupervisionRows::default();
    rows.wake = Some(WakeMode::Jobs);
    rows.active.insert("build".into(), active("build"));
    rows.alerts
        .push(alert(1, "stall", "run r1 is stalled", AlertState::Shown));
    rows.alerts
        .push(alert(2, "low-disk", "disk is low", AlertState::Shown));
    rows
}

fn rendered(rows: &SupervisionRows, since: Option<i64>) -> String {
    let sections = SupervisionSections::build(&SectionsInput {
        rows: rows.clone(),
        lanes: LaneCounts::default(),
        healing_on: true,
        now: T0,
        ..SectionsInput::default()
    });
    let decisions = [OpenDecision {
        id: "d1".into(),
        summary: "Pick a database".into(),
    }];
    let paths = BTreeMap::from([("build".to_string(), "healing/build-notes.md".to_string())]);
    render(&HandOffInput {
        sections: &sections,
        rows,
        decisions: &decisions,
        last_hand_off: since,
        notes_paths: &paths,
        now: T0,
    })
}

#[test]
fn the_hand_off_names_the_wake_mode_decisions_heals_and_notes() {
    let text = rendered(&rows(), None);
    assert!(text.contains("- Wake mode: jobs"), "{text}");
    assert!(text.contains("- Healing: on"));
    assert!(text.contains("d1: Pick a database"));
    assert!(text.contains("heal-build: run run-1, key boom, step fix, running 1h 30m"));
    assert!(text.contains("build: definitions/healing/build-notes.md"));
    assert!(text.contains("run r1 is stalled") && text.contains("disk is low"));
    assert!(text.contains("## Queued heals\n\nNone."));
}

#[test]
fn alerts_before_the_last_hand_off_are_not_listed_again() {
    let text = rendered(&rows(), Some(T0 + 1500));
    assert!(!text.contains("run r1 is stalled"));
    assert!(text.contains("disk is low"));
}

#[test]
fn the_file_is_named_by_the_injected_time_and_written_whole() {
    // 2027-01-15 08:00 UTC.
    assert_eq!(file_name(T0), "hand-off-20270115-0800.md");
    let dir = TempDir::new().unwrap();
    let state_dir = dir.path().join("state");
    let rows = rows();
    let sections = SupervisionSections::build(&SectionsInput {
        rows: rows.clone(),
        now: T0,
        ..SectionsInput::default()
    });
    let paths = BTreeMap::new();
    let input = HandOffInput {
        sections: &sections,
        rows: &rows,
        decisions: &[],
        last_hand_off: None,
        notes_paths: &paths,
        now: T0,
    };
    let path = write(&state_dir, &input).unwrap();
    assert_eq!(path, path_in(&state_dir, T0));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), render(&input));
    let names: Vec<String> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["hand-off-20270115-0800.md".to_string()]);
}
