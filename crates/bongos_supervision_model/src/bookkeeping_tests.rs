use crate::bookkeeping::{Admission, JobRows, Limits, Reason, admit, recurring};
use crate::heal::{HealLogRow, Streak};

const LIMITS: Limits = Limits {
    max_per_job: 3,
    same_key_limit: 2,
};

fn rows(count: u32, streak: Option<(&str, u32)>) -> JobRows {
    JobRows {
        count,
        streak: streak.map(|(key, count)| Streak {
            key: key.into(),
            count,
        }),
        ended: false,
    }
}

#[test]
fn the_first_heal_of_a_job_is_admitted() {
    assert_eq!(
        admit("job", "task:a", &JobRows::default(), &LIMITS),
        Admission::Admit
    );
}

#[test]
fn the_fourth_heal_of_a_job_is_refused_at_the_default_maximum() {
    assert_eq!(admit("job", "k", &rows(2, None), &LIMITS), Admission::Admit);
    assert_eq!(
        admit("job", "k", &rows(3, None), &LIMITS),
        Admission::Refuse(Reason::MaxPerJob {
            job: "job".into(),
            count: 3,
            max: 3
        })
    );
}

#[test]
fn with_a_limit_of_two_the_first_repeat_after_a_fix_is_refused() {
    assert!(matches!(
        admit("job", "k", &rows(1, Some(("k", 1))), &LIMITS),
        Admission::Refuse(Reason::SameKey { .. })
    ));
}

#[test]
fn with_a_limit_of_three_the_second_repeat_after_fixes_is_refused_and_the_first_is_not() {
    let limits = Limits {
        max_per_job: 10,
        same_key_limit: 3,
    };
    assert_eq!(
        admit("job", "k", &rows(1, Some(("k", 1))), &limits),
        Admission::Admit
    );
    assert!(matches!(
        admit("job", "k", &rows(2, Some(("k", 2))), &limits),
        Admission::Refuse(Reason::SameKey { limit: 3, .. })
    ));
}

#[test]
fn another_key_or_a_repeat_without_a_landed_fix_is_not_a_streak() {
    assert_eq!(
        admit("job", "other", &rows(1, Some(("k", 1))), &LIMITS),
        Admission::Admit
    );
    assert_eq!(
        admit("job", "k", &rows(1, Some(("k", 0))), &LIMITS),
        Admission::Admit
    );
}

#[test]
fn a_job_whose_healing_ended_is_refused() {
    let mut ended = rows(0, None);
    ended.ended = true;
    assert_eq!(
        admit("job", "k", &ended, &LIMITS),
        Admission::Refuse(Reason::JobEnded)
    );
}

const DAY: i64 = 86_400_000;
const NOW: i64 = 100 * DAY;

fn log(key: &str, run: &str, days_ago: i64) -> HealLogRow {
    HealLogRow {
        at: NOW - days_ago * DAY,
        run: run.into(),
        key: key.into(),
        ..HealLogRow::default()
    }
}

#[test]
fn three_distinct_runs_within_seven_days_recur() {
    let rows = [log("k", "a", 1), log("k", "b", 3), log("k", "c", 6)];
    assert!(recurring(&rows, "k", NOW, 3, 7));
}

#[test]
fn two_runs_do_not_recur() {
    let rows = [log("k", "a", 1), log("k", "b", 3), log("other", "c", 2)];
    assert!(!recurring(&rows, "k", NOW, 3, 7));
}

#[test]
fn three_runs_spread_over_ten_days_do_not_recur() {
    let rows = [log("k", "a", 0), log("k", "b", 5), log("k", "c", 10)];
    assert!(!recurring(&rows, "k", NOW, 3, 7));
}

#[test]
fn the_same_run_twice_counts_once() {
    let rows = [log("k", "a", 1), log("k", "a", 2), log("k", "b", 3)];
    assert!(!recurring(&rows, "k", NOW, 3, 7));
}
