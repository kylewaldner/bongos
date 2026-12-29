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
        work_ahead: false,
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
    let rows = super::hosted_rows_of_status(&status, &[], &[], &Provenance::Live, clock(), 0);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].text(), "build-1  github  running  task-7");

    let progress = [(
        LaneId::new("build", 1),
        fan(vec![index(
            0,
            bongos_lanes_model::BranchState::Requested,
            None,
            None,
        )]),
    )];
    let rows = super::hosted_rows_of_status(&status, &[], &progress, &Provenance::Live, clock(), 0);
    assert_eq!(rows[0].branches.len(), 1);
    assert_eq!(rows[0].lane_text(), "build-1  github  running  task-7");
}

#[test]
fn a_hosted_row_text_has_one_indented_line_per_branch() {
    use bongos_lanes_model::BranchState::*;
    let lane = LaneId::new("build", 1);
    let claim = claim(Some(fan(vec![
        index(0, Requested, None, None),
        index(1, Done, None, Some("https://example.test/jobs/80")),
    ])));
    let provenance = Provenance::Live;
    let facts = [HostedLaneFacts {
        lane: &lane,
        state: LaneState::Running,
        claim: &claim,
        run: None,
        started: None,
        provenance: &provenance,
    }];
    let row = &hosted_rows(&facts, clock(), 0)[0];
    let item = |n: u32| {
        format!("item number {n} {}", "x".repeat(60))
            .chars()
            .take(40)
            .collect::<String>()
    };
    assert_eq!(
        row.text(),
        format!(
            "build-1  github  running  task-7\n    branch  review  0  {}  requested\n    branch  review  1  {}  done  https://example.test/jobs/80",
            item(0),
            item(1)
        )
    );
    assert_eq!(row.branch_lines().len(), 2);
}

fn fan(indexes: Vec<bongos_lanes_model::IndexProgress>) -> Progress {
    Progress {
        fans: vec![bongos_lanes_model::FanProgress {
            request: "f1".to_string(),
            node: "review".to_string(),
            indexes,
        }],
        ..Progress::default()
    }
}

fn index(
    index: u32,
    state: bongos_lanes_model::BranchState,
    run_url: Option<&str>,
    job_url: Option<&str>,
) -> bongos_lanes_model::IndexProgress {
    bongos_lanes_model::IndexProgress {
        index,
        item: format!("item number {index} {}", "x".repeat(60)),
        state,
        round: Some(1),
        run_url: run_url.map(str::to_string),
        job_url: job_url.map(str::to_string),
        started_at: None,
    }
}

#[test]
fn branch_rows_say_each_state_and_link_the_job_or_the_run() {
    use bongos_lanes_model::BranchState::*;
    let now = clock();
    let lane = LaneId::new("build", 2);
    let mut running = index(
        3,
        Running,
        Some("https://example.test/runs/9"),
        Some("https://example.test/jobs/77"),
    );
    running.started_at = Some((now - Duration::minutes(4)).timestamp_millis());
    let progress = fan(vec![
        index(0, Requested, None, None),
        index(1, Dispatched, Some("https://example.test/runs/9"), None),
        index(2, Retry, Some("https://example.test/runs/9"), None),
        running,
        index(4, Local, None, None),
        index(5, Done, None, Some("https://example.test/jobs/80")),
        index(6, Failed, None, None),
    ]);
    let claim = claim(Some(progress));
    let provenance = Provenance::Remote { at: 1_000 };
    let facts = [HostedLaneFacts {
        lane: &lane,
        state: LaneState::Running,
        claim: &claim,
        run: None,
        started: None,
        provenance: &provenance,
    }];
    let rows = hosted_rows(&facts, now, 1_004);
    let texts: Vec<String> = rows[0].branches.iter().map(|row| row.text()).collect();
    let item = |n: u32| {
        format!("item number {n} {}", "x".repeat(60))
            .chars()
            .take(40)
            .collect::<String>()
    };
    assert_eq!(item(0).chars().count(), 40);
    assert_eq!(
        texts,
        vec![
            format!(
                "branch  review  0  {}  requested  (remote, 4 s ago)",
                item(0)
            ),
            format!(
                "branch  review  1  {}  dispatched  https://example.test/runs/9  (remote, 4 s ago)",
                item(1)
            ),
            format!(
                "branch  review  2  {}  lost, running again  https://example.test/runs/9  (remote, 4 s ago)",
                item(2)
            ),
            format!(
                "branch  review  3  {}  running  https://example.test/jobs/77  4m  (remote, 4 s ago)",
                item(3)
            ),
            format!(
                "branch  review  4  {}  inside the run  (remote, 4 s ago)",
                item(4)
            ),
            format!(
                "branch  review  5  {}  done  https://example.test/jobs/80  (remote, 4 s ago)",
                item(5)
            ),
            format!("branch  review  6  {}  failed  (remote, 4 s ago)", item(6)),
        ]
    );
}

#[test]
fn a_branch_item_with_newlines_shows_on_one_line() {
    use bongos_lanes_model::BranchState::*;
    let now = clock();
    let lane = LaneId::new("build", 2);
    let mut multi = index(0, Requested, None, None);
    multi.item = "first line\nsecond\tline\r\nthird".to_string();
    let claim = claim(Some(fan(vec![multi])));
    let provenance = Provenance::Remote { at: 1_000 };
    let facts = [HostedLaneFacts {
        lane: &lane,
        state: LaneState::Running,
        claim: &claim,
        run: None,
        started: None,
        provenance: &provenance,
    }];
    let rows = hosted_rows(&facts, now, 1_004);
    let item = &rows[0].branches[0].item;
    assert_eq!(item, "first line second line  third");
    assert!(!rows[0].branches[0].text().contains(['\n', '\r', '\t']));
}

#[test]
fn a_row_with_no_fans_has_no_branch_rows() {
    let lane = LaneId::new("build", 1);
    let claim = claim(Some(Progress::default()));
    let provenance = Provenance::Live;
    let facts = [HostedLaneFacts {
        lane: &lane,
        state: LaneState::Running,
        claim: &claim,
        run: None,
        started: None,
        provenance: &provenance,
    }];
    assert!(hosted_rows(&facts, clock(), 0)[0].branches.is_empty());
}

#[test]
fn the_header_names_fan_out_live_jobs_beside_the_total() {
    let caps = [
        CapUsage {
            name: "total".to_string(),
            live: 5,
            cap: 16,
        },
        CapUsage {
            name: "fan-out".to_string(),
            live: 2,
            cap: 8,
        },
    ];
    assert_eq!(
        caps_line(&caps).as_deref(),
        Some("hosted jobs: total 5 of 16, fan-out 2 of 8")
    );
}

#[test]
fn a_branch_link_is_its_job_then_its_round_run() {
    use bongos_lanes_model::BranchState::*;
    use bongos_workflow_model::NodeKey;
    let progress = fan(vec![
        index(0, Dispatched, Some("https://example.test/runs/9"), None),
        index(
            1,
            Running,
            Some("https://example.test/runs/9"),
            Some("https://example.test/jobs/77"),
        ),
    ]);
    let key = |n: u32| NodeKey::new("review", 1).in_branch("split", n);
    assert_eq!(
        super::branch_link(&progress.fans, "f1", &key(0)).as_deref(),
        Some("https://example.test/runs/9")
    );
    assert_eq!(
        super::branch_link(&progress.fans, "f1", &key(1)).as_deref(),
        Some("https://example.test/jobs/77")
    );
    assert_eq!(super::branch_link(&progress.fans, "f2", &key(1)), None);
}
