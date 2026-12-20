use bongos_hosted_model::note::HostedRun;
use bongos_lanes_model::{LaneId, LaneState, Progress, TaskId};
use bongos_project_repo_model::authority::Provenance;
use chrono::{DateTime, Duration, TimeZone as _, Utc};

use super::{CapUsage, HostedLaneFacts, caps_line, hosted_rows};
use crate::remote_claims::LaneClaim;

fn clock() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2030, 1, 1, 12, 0, 0).unwrap()
}

fn claim(progress: Option<Progress>) -> LaneClaim {
    LaneClaim {
        task: TaskId("task-7".to_string()),
        runs_on: Some("github".to_string()),
        progress,
    }
}

fn run() -> HostedRun {
    HostedRun {
        run_id: "42".to_string(),
        attempt: 1,
        url: "https://example.test/runs/42".to_string(),
    }
}

#[test]
fn a_hosted_row_with_progress_shows_phase_time_link_and_provenance() {
    let now = clock();
    let lane = LaneId::new("build", 2);
    let progress = Progress {
        phase: "verify".to_string(),
        ..Progress::default()
    };
    let claim = claim(Some(progress));
    let run = run();
    let started = (now - Duration::minutes(12)).to_rfc3339();
    let provenance = Provenance::Remote { at: 1_000 };
    let facts = [HostedLaneFacts {
        lane: &lane,
        state: LaneState::Running,
        claim: &claim,
        run: Some(&run),
        started: Some(&started),
        provenance: &provenance,
    }];
    let rows = hosted_rows(&facts, now, 1_004);
    assert_eq!(rows[0].kind, "build");
    assert_eq!(rows[0].slot, 2);
    assert_eq!(
        rows[0].text(),
        "build-2  github  running  task-7  phase verify  12m  https://example.test/runs/42  (remote, 4 s ago)"
    );
}

#[test]
fn a_hosted_row_with_no_progress_still_renders() {
    let now = clock();
    let lane = LaneId::new("build", 1);
    let claim = claim(None);
    let provenance = Provenance::Live;
    let facts = [HostedLaneFacts {
        lane: &lane,
        state: LaneState::Running,
        claim: &claim,
        run: None,
        started: None,
        provenance: &provenance,
    }];
    let rows = hosted_rows(&facts, now, 0);
    assert_eq!(rows[0].text(), "build-1  github  running  task-7");
}

#[test]
fn the_header_names_live_jobs_for_two_caps() {
    let caps = [
        CapUsage {
            name: "total".to_string(),
            live: 3,
            cap: 16,
        },
        CapUsage {
            name: "build".to_string(),
            live: 1,
            cap: 2,
        },
    ];
    assert_eq!(
        caps_line(&caps).as_deref(),
        Some("hosted jobs: total 3 of 16, build 1 of 2")
    );
    assert_eq!(caps_line(&[]), None);
}

#[test]
fn only_github_lanes_holding_a_task_get_a_hosted_row() {
    use crate::lane_control::{LaneStatus, LanesStatus};

    fn lane(index: u32, task: Option<&str>, runs_on: Option<&str>) -> LaneStatus {
        LaneStatus {
            id: LaneId::new("build", index),
            state: LaneState::Running,
            reason: None,
            task: task.map(|task| TaskId(task.to_string())),
            pause_requested: false,
            stop_requested: false,
            asked: None,
            job: None,
            jobs_done: 0,
            runs_on: runs_on.map(str::to_string),
        }
    }
    let status = LanesStatus {
        phase: None,
        table_commit: None,
        table_wait: None,
        lanes: vec![
            lane(1, Some("task-7"), Some("github")),
            lane(2, Some("task-8"), None),
            lane(3, None, Some("github")),
        ],
    };
    let rows = super::hosted_rows_of_status(&status, &[], &Provenance::Live, clock(), 0);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].text(), "build-1  github  running  task-7");
}
