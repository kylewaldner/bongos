//! The progress report's lines from supervision rows.

use bongos_supervision_model::heal::HealLogRow;
use bongos_supervision_model::router::AlertState;

use crate::heal::progress_input::lines;
use crate::sections_tests::{T0, alert};
use crate::supervision_rows::SupervisionRows;

fn log(at: i64, action: &str) -> HealLogRow {
    HealLogRow {
        at,
        run: "r1".into(),
        workflow: "build".into(),
        key: "boom".into(),
        action: action.into(),
        outcome: "landed".into(),
        ..HealLogRow::default()
    }
}

#[test]
fn nothing_to_say_adds_no_line() {
    assert_eq!(lines(&SupervisionRows::default(), None), None);
}

#[test]
fn the_last_watcher_reports_and_new_heal_rows_become_plain_lines() {
    let mut rows = SupervisionRows::default();
    rows.alerts
        .push(alert(1, "stall", "run r1 is stalled", AlertState::Woke));
    rows.alerts
        .push(alert(2, "stall", "run r2 is stalled", AlertState::Woke));
    rows.log.push((1, log(T0 - 10_000, "old")));
    rows.log.push((2, log(T0 + 10_000, "new")));

    let text = lines(&rows, Some(T0)).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert!(lines[0].starts_with("Watcher stall: run r2 is stalled ("));
    assert!(lines[1].starts_with("Heal 2027-01-15 08:00: build (boom) in run r1: landed"));

    let all = lines_all(&rows);
    assert_eq!(all.lines().filter(|l| l.starts_with("Heal ")).count(), 2);
}

fn lines_all(rows: &SupervisionRows) -> String {
    lines(rows, None).unwrap()
}
