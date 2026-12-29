//! Tests of the work-ahead counters: a judgement is counted only when it changes.

use bongos_lanes_model::{Counters, LaneId, TaskId, WorkAheadLine, WorkAheadReason};
use tempfile::TempDir;

use crate::pipeline_counters::{
    bump_current, counters_text, read_counters, record_judgements, record_taken,
};
use crate::test_support::writer;

const RUN: &str = "dispatcher-run";

fn task(name: &str) -> TaskId {
    TaskId::new(name)
}

fn lane(index: u32) -> LaneId {
    LaneId::new("build", index)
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
        .transact(|tx| record_judgements(tx, RUN, &lane(1), &lines(), false, Some(&task("a"))))
        .unwrap();
    assert!(first.is_some());
    let before = counters(&writer);
    assert_eq!(before.possible, 1);
    assert_eq!(before.not_possible.get("area"), Some(&1));
    assert!(!before.not_possible.contains_key("no_free_lane"));

    for _ in 0..3 {
        let again = writer
            .transact(|tx| record_judgements(tx, RUN, &lane(1), &lines(), false, Some(&task("a"))))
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
        .transact(|tx| record_judgements(tx, RUN, &lane(1), &lines(), false, Some(&task("a"))))
        .unwrap();

    writer
        .transact(|tx| record_judgements(tx, RUN, &lane(1), &lines(), true, Some(&task("a"))))
        .unwrap();
    let busy = counters(&writer);
    assert_eq!(busy.not_possible.get("no_free_lane"), Some(&1));
    assert_eq!(busy.possible, 1);

    let changed = vec![WorkAheadLine::refused(
        task("b"),
        WorkAheadReason::ParentNotInReview,
    )];
    writer
        .transact(|tx| record_judgements(tx, RUN, &lane(1), &changed, true, None))
        .unwrap();
    writer
        .transact(|tx| record_judgements(tx, RUN, &lane(1), &changed, true, None))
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
        .transact(|tx| record_taken(tx, RUN, &lane(1), &task("a")).map(|_| ()))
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
        .transact(|tx| {
            record_judgements(
                tx,
                RUN,
                &lane(1),
                &[WorkAheadLine::taken(task("a"))],
                false,
                Some(&task("a")),
            )
        })
        .unwrap();
    assert_eq!(again, None);
    assert!(counters_text(&counters).contains("taken 1"));
}

#[test]
fn two_lanes_judging_differently_do_not_inflate_the_counters() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    // Lane 1 would take `a`; lane 2 finds no lane free for it.
    let first = vec![WorkAheadLine::taken(task("a"))];
    let second = vec![WorkAheadLine::refused(
        task("a"),
        WorkAheadReason::NoFreeLane,
    )];
    let pass = |writer: &bongos_project_repo::StateWriter| {
        writer
            .transact(|tx| {
                record_judgements(tx, RUN, &lane(1), &first, true, Some(&task("a")))?;
                record_judgements(tx, RUN, &lane(2), &second, true, None)
            })
            .unwrap();
    };
    pass(&writer);
    let after_first = counters(&writer);
    assert_eq!(after_first.possible, 1);
    assert_eq!(after_first.not_possible.get("no_free_lane"), Some(&1));
    for _ in 0..3 {
        pass(&writer);
    }
    assert_eq!(counters(&writer), after_first);
}

#[test]
fn a_leaf_judged_possible_counts_only_when_the_lane_takes_it() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    let lines = vec![WorkAheadLine::taken(task("a"))];
    let not_taken = writer
        .transact(|tx| record_judgements(tx, RUN, &lane(1), &lines, false, None))
        .unwrap();
    assert_eq!(not_taken, None);
    assert_eq!(counters(&writer).possible, 0);
    writer
        .transact(|tx| record_judgements(tx, RUN, &lane(1), &lines, false, Some(&task("a"))))
        .unwrap();
    assert_eq!(counters(&writer).possible, 1);
}
