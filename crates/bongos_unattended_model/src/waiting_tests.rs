//! Tests of the waiting rows built from a run's state: groups, the prerequisite's target and
//! arrival, the person-only item, and the text of the list. Runs are synthetic; times are fixed.

use bongos_workflow_model::failure::{Failure, FailureReason};
use bongos_workflow_model::record::{EnvWait, Event, NodeKey, WaitAction, replay};
use bongos_workflow_model::{CannotArrive, PrereqPoint, PrereqWait};
use chrono::{DateTime, Utc};

use crate::prereq::{Arrival, PrereqWaitInfo};
use crate::waiting::{
    GROUP_ENVIRONMENT, GROUP_WORK, GROUP_YOU, WaitingKind, keys, render, run_rows, waiting_key,
};

const RUN: &str = "0190aaaa-0000-7000-8000-000000000001";

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-01T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn key() -> NodeKey {
    NodeKey::new("work", 1)
}

fn prereq_wait() -> PrereqWait {
    PrereqWait {
        target: "t-2".to_string(),
        todo: None,
        point: PrereqPoint::Task(bongos_work_model::UnblockPoint::Merged),
        needs: "the parser".to_string(),
        why: "no parser yet".to_string(),
        since: "2026-12-01T11:00:00Z".to_string(),
        goal: "build the parser".to_string(),
    }
}

fn parked() -> Vec<Event> {
    vec![
        Event::Created,
        Event::PrereqWaitStarted {
            key: key(),
            wait: prereq_wait(),
        },
    ]
}

fn info(arrival: Arrival) -> PrereqWaitInfo {
    PrereqWaitInfo::new(RUN, "task-1", &key(), &prereq_wait(), arrival)
}

#[test]
fn a_prerequisite_wait_is_one_row_in_waiting_on_work_with_its_arrival() {
    let state = replay(&parked());
    let rows = run_rows(
        RUN,
        &state,
        &[info(Arrival::WillWait)],
        state.attention().as_ref(),
    );
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.kind, WaitingKind::Prerequisite);
    assert_eq!(row.groups, vec![GROUP_WORK.to_string()]);
    assert_eq!(row.target.as_deref(), Some("build the parser"));
    assert_eq!(row.point.as_deref(), Some("merged"));
    assert_eq!(row.needs.as_deref(), Some("the parser"));
    assert_eq!(row.arrival.as_deref(), Some("will wait"));
    assert_eq!(row.age_minutes(now()), Some(60));
    assert_eq!(row.key(), waiting_key(RUN, "work#1"));
}

#[test]
fn a_prerequisite_that_cannot_arrive_is_also_waiting_on_you() {
    let state = replay(&parked());
    let arrival = Arrival::CannotArrive(CannotArrive::Cancelled {
        target: "t-2".to_string(),
    });
    let attention = arrival.attention(&prereq_wait());
    let rows = run_rows(RUN, &state, &[info(arrival)], Some(&attention));
    // One row, listed in both groups; the attention adds no second row.
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].groups,
        vec![GROUP_WORK.to_string(), GROUP_YOU.to_string()]
    );
    assert!(rows[0].needs_you());
    assert!(
        rows[0]
            .arrival
            .as_deref()
            .unwrap()
            .starts_with("cannot arrive")
    );
    let text = render(&rows, now());
    assert!(text.contains(GROUP_YOU) && text.contains(GROUP_WORK));
}

#[test]
fn an_environment_wait_is_in_its_group_and_an_asked_one_also_in_waiting_on_you() {
    let failure = Failure::new(FailureReason::UsageLimit, Some(key()), "limit reached");
    let mut waiting = EnvWait::for_failure(&failure, WaitAction::Wait, "2026-12-01T11:00:00Z");
    waiting.next_check = Some("2026-12-01T12:05:00Z".to_string());
    let asked = EnvWait::for_failure(&failure, WaitAction::Ask, "2026-12-01T11:00:00Z");
    for (wait, groups) in [
        (waiting, vec![GROUP_ENVIRONMENT]),
        (asked, vec![GROUP_ENVIRONMENT, GROUP_YOU]),
    ] {
        let events = vec![
            Event::Created,
            Event::EnvWaitStarted {
                key: Some(key()),
                wait,
            },
        ];
        let state = replay(&events);
        let rows = run_rows(RUN, &state, &[], state.attention().as_ref());
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].groups, groups);
        assert_eq!(rows[0].kind, WaitingKind::Environment);
    }
}

#[test]
fn a_run_with_nothing_set_has_no_rows_and_the_list_says_so() {
    let state = replay(&[Event::Created]);
    let rows = run_rows(RUN, &state, &[], state.attention().as_ref());
    assert!(rows.is_empty());
    assert_eq!(render(&rows, now()), "nothing waits\n");
}

#[test]
fn rows_read_back_from_their_values_and_have_distinct_keys() {
    let state = replay(&parked());
    let rows = run_rows(RUN, &state, &[info(Arrival::WillWait)], None);
    let back: crate::waiting::WaitingRow = rows[0].to_value().unwrap().try_into().unwrap();
    assert_eq!(back, rows[0]);
    assert_eq!(keys(&rows).len(), 1);
}
