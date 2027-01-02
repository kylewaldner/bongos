use bongos_hosted::alert_needs::{HeldRead, HeldTask};
use bongos_hosted_model::HostedSettings;
use bongos_hosted_model::acted::{ActedBy, Actor};
use bongos_lanes_model::{LaneId, LaneState, TaskId};
use bongos_project_repo_model::authority::{Provenance, RecordKey};
use chrono::{TimeZone as _, Utc};

use super::{halted_rows, hosted_rows_of_status};
use crate::lane_control::{LaneStatus, LanesStatus};
use crate::remote_claims::TaskClaim;

fn held(task: &str, held_by: Option<&str>, released: Option<ActedBy>) -> HeldTask {
    HeldTask {
        task: task.to_string(),
        note: None,
        run: None,
        reason: None,
        halted_at: None,
        held_by: held_by.map(str::to_string),
        person_fix: false,
        fix_unseen: false,
        released,
        retry: None,
    }
}

fn acted() -> ActedBy {
    ActedBy {
        actor: Actor::Person {
            name: "kyle".to_string(),
        },
        at: 1_900_000_000,
        reason: "looked fine".to_string(),
    }
}

fn read(tasks: Vec<HeldTask>) -> HeldRead {
    HeldRead {
        tasks,
        ..HeldRead::default()
    }
}

fn status_of(lanes: Vec<LaneStatus>) -> LanesStatus {
    LanesStatus {
        phase: None,
        table_commit: None,
        table_wait: None,
        lanes,
    }
}

fn hosted_lane(index: u32, task: &str) -> LaneStatus {
    LaneStatus {
        id: LaneId::new("build", index),
        state: LaneState::Running,
        reason: None,
        task: Some(TaskId(task.to_string())),
        pause_requested: false,
        stop_requested: false,
        asked: None,
        job: None,
        jobs_done: 0,
        runs_on: Some("github".to_string()),
    }
}

fn lane_rows(held: &[(String, TaskClaim)]) -> Vec<super::HostedRow> {
    let now = Utc.with_ymd_and_hms(2030, 1, 1, 12, 0, 0).unwrap();
    hosted_rows_of_status(
        &status_of(vec![hosted_lane(1, "task-7")]),
        held,
        &[],
        &Provenance::Live,
        now,
        0,
    )
}

#[test]
fn a_halted_task_gets_a_halted_row_and_no_lane_row() {
    let key = RecordKey::Task("task-3".to_string());
    let body = "state = \"halted\"\n".to_string();
    let records = [(&key, body.as_str())];
    let view = crate::github_host::hosted_view_of(records, &[], &HostedSettings::default(), &[]);
    let rows = halted_rows(&view.halted);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].task, "task-3");
    assert!(rows[0].may_release);
    assert_eq!(rows[0].text(), "task-3  may be released");
    let now = Utc.with_ymd_and_hms(2030, 1, 1, 12, 0, 0).unwrap();
    let lanes = hosted_rows_of_status(
        &status_of(Vec::new()),
        &view.held,
        &[],
        &Provenance::Live,
        now,
        0,
    );
    assert!(lanes.is_empty());
}

#[test]
fn a_fix_held_row_says_held_by_fix_and_offers_no_release() {
    let rows = halted_rows(&read(vec![held("task-3", Some("fixes#1"), None)]));
    assert_eq!(rows[0].text(), "task-3  held by fix fixes#1");
    assert!(!rows[0].may_release);
}

#[test]
fn the_released_line_shows_on_a_halted_row() {
    let rows = halted_rows(&read(vec![held("task-3", None, Some(acted()))]));
    let line = acted().line();
    assert_eq!(rows[0].released.as_deref(), Some(line.as_str()));
    assert_eq!(
        rows[0].text(),
        format!("task-3  may be released  released {line}")
    );
}

#[test]
fn the_released_line_shows_on_a_lane_row() {
    let record = TaskClaim {
        lane: Some(LaneId::new("build", 1)),
        released: Some(acted()),
        ..TaskClaim::default()
    };
    let rows = lane_rows(&[("task-7".to_string(), record)]);
    assert!(
        rows[0]
            .lane_text()
            .ends_with(&format!("released {}", acted().line())),
        "{}",
        rows[0].lane_text()
    );
}

#[test]
fn a_lane_row_whose_record_is_another_lanes_shows_no_released_line() {
    let record = TaskClaim {
        lane: Some(LaneId::new("build", 2)),
        released: Some(acted()),
        ..TaskClaim::default()
    };
    let rows = lane_rows(&[("task-7".to_string(), record)]);
    assert_eq!(rows[0].released, None);
}

#[test]
fn the_halted_rows_follow_the_read_order() {
    let rows = halted_rows(&read(vec![held("a", None, None), held("b", None, None)]));
    let tasks: Vec<&str> = rows.iter().map(|row| row.task.as_str()).collect();
    assert_eq!(tasks, ["a", "b"]);
}
