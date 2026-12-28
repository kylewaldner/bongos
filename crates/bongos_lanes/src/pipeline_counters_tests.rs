//! Tests of the work-ahead counters: a judgement is counted only when it changes.

use bongos_lanes_model::{Counters, TaskId, WorkAheadLine, WorkAheadReason};
use tempfile::TempDir;

use crate::pipeline_counters::{
    bump_current, counters_text, read_counters, record_judgements, record_taken,
};
use crate::test_support::writer;

const RUN: &str = "dispatcher-run";

fn task(name: &str) -> TaskId {
    TaskId::new(name)
}

fn counters(writer: &bongos_project_repo::StateWriter) -> Counters {
    writer
        .read(|read| read_counters(read, RUN))
        .unwrap()
        .unwrap_or_default()
}

fn lines() -> Vec<WorkAheadLine> {
    vec![
        WorkAheadLine::taken(task("a")),
        WorkAheadLine::refused(task("b"), WorkAheadReason::Area),
        WorkAheadLine::refused(task("c"), WorkAheadReason::NoFreeLane),
    ]
}

#[test]
fn an_unchanged_judgement_counts_nothing() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    let first = writer
        .transact(|tx| record_judgements(tx, RUN, &lines(), false))
        .unwrap();
    assert!(first.is_some());
    let before = counters(&writer);
    assert_eq!(before.possible, 1);
    assert_eq!(before.not_possible.get("area"), Some(&1));
    assert!(!before.not_possible.contains_key("no_free_lane"));

    for _ in 0..3 {
        let again = writer
            .transact(|tx| record_judgements(tx, RUN, &lines(), false))
            .unwrap();
        assert_eq!(again, None, "an unchanged pass writes nothing");
    }
    assert_eq!(counters(&writer), before);
}

#[test]
fn a_changed_judgement_counts_once_and_no_free_lane_needs_every_lane_busy() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    writer
        .transact(|tx| record_judgements(tx, RUN, &lines(), false))
        .unwrap();

    writer
        .transact(|tx| record_judgements(tx, RUN, &lines(), true))
        .unwrap();
    let busy = counters(&writer);
    assert_eq!(busy.not_possible.get("no_free_lane"), Some(&1));
    assert_eq!(busy.possible, 1);

    let changed = vec![WorkAheadLine::refused(
        task("b"),
        WorkAheadReason::ParentNotInReview,
    )];
    writer
        .transact(|tx| record_judgements(tx, RUN, &changed, true))
        .unwrap();
    writer
        .transact(|tx| record_judgements(tx, RUN, &changed, true))
        .unwrap();
    let after = counters(&writer);
    assert_eq!(after.not_possible.get("parent_not_in_review"), Some(&1));
    assert_eq!(after.not_possible.get("area"), Some(&1));
}

#[test]
fn taken_parked_and_parent_changed_are_counted() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    writer
        .transact(|tx| record_taken(tx, RUN, &task("a")).map(|_| ()))
        .unwrap();
    writer
        .transact(|tx| bump_current(tx, |counters| counters.parked += 1))
        .unwrap();
    writer
        .transact(|tx| bump_current(tx, |counters| counters.parent_changed += 2))
        .unwrap();
    let counters = counters(&writer);
    assert_eq!(
        (counters.taken, counters.parked, counters.parent_changed),
        (1, 1, 2)
    );
    // A taken child is already judged possible, so the next pass does not count it again.
    let again = writer
        .transact(|tx| record_judgements(tx, RUN, &[WorkAheadLine::taken(task("a"))], false))
        .unwrap();
    assert_eq!(again, None);
    assert!(counters_text(&counters).contains("taken 1"));
}
