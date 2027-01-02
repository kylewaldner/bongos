//! The hosted view the desktop and the pass publish: the caps, the waits, the held tasks, the lane
//! progress and the branch links, as read from the remote's records and the runs listing.

use std::collections::BTreeMap;

use bongos_forge::{CallOptions, FakeForge, RepoRef};
use bongos_hosted_model::HostedSettings;
use bongos_lanes_model::{Progress, ProgressLifecycle, TaskId};
use bongos_project_repo_model::authority::{EngineId, RecordKey};
use futures::executor::block_on;
use gpui::TestAppContext;

use crate::test_support::hosted::lane_run;
use bongos_lanes::github_host::publish_hosted_view;
use bongos_lanes::test_support::FakeRemote;

const HELD_T1: &str = "engine = \"hosted-build-1\"\nlane = \"build-1\"\nstate = \"active\"\n\
     [run]\nrun_id = \"77\"\nattempt = 1\nurl = \"https://example.invalid/runs/77\"\n";

#[gpui::test]
fn a_desktop_read_sets_the_views_and_the_hosted_rows_carry_run_and_age(cx: &mut TestAppContext) {
    use bongos_lanes::github_host::{desktop_hosted_view, lane_runs_listed};
    use bongos_lanes::{LaneStatus, LanesStatus};
    use bongos_lanes_model::{LaneId, LaneState};
    use bongos_project_repo_model::authority::Provenance;

    let t1 = RecordKey::Task("t1".into());
    let records = [(&t1, HELD_T1)];
    let mut settings = HostedSettings::default();
    settings.caps.total = 4;
    settings.caps.kinds.insert("build".into(), 2);
    let kinds = vec!["build".to_string()];
    let forge = FakeForge::new();
    forge.default_runs_list(Ok(vec![
        lane_run(77, "bongos build-1", "in_progress"),
        lane_run(70, "bongos build-2", "completed"),
    ]));
    let slug = RepoRef::parse("owner/project").unwrap();
    let runs = lane_runs_listed(&*forge, &CallOptions::default(), &slug, &kinds, false);
    // The lane workflow of each kind is the one listed.
    let listed: Vec<Vec<String>> = forge
        .calls()
        .iter()
        .filter(|call| call.method == "runs_list")
        .map(|call| call.args.clone())
        .collect();
    assert_eq!(listed.len(), 1);
    assert!(
        listed[0].iter().any(|arg| arg == "bongos-lane-build.yml"),
        "{listed:?}"
    );
    let read_at = 1_800_000_000;
    let view = desktop_hosted_view(
        records,
        runs,
        &settings,
        &kinds,
        Provenance::Remote { at: read_at },
    );

    cx.update(|cx| publish_hosted_view("p", view, cx));

    cx.update(|cx| {
        use bongos_lanes::{CapUsage, HostedCapUsage, HostedReadProvenance};
        let usage = |name: &str, live, cap| CapUsage {
            name: name.into(),
            live,
            cap,
        };
        // The caps line, the worked-on marks and the Runs panel's link, as a pass sets them.
        assert_eq!(
            HostedCapUsage::get("p", cx),
            vec![usage("total", 1, 4), usage("build", 1, 2)]
        );
        let held = bongos_lanes::remote_claims::HeldTasks::get("p", cx);
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].0, "t1");
        let infos = cx.global::<bongos_workflow::runs_panel::HostedRunInfos>();
        assert_eq!(
            infos.0.get("77"),
            Some(&(
                "github".to_string(),
                Some("https://example.invalid/runs/77".to_string())
            ))
        );
        assert_eq!(infos.0.get("70"), None, "a completed run has no live link");
        let provenance = HostedReadProvenance::get("p", cx);
        assert_eq!(provenance, Provenance::Remote { at: read_at });

        let lane = |index, task: &str| LaneStatus {
            id: LaneId::new("build", index),
            state: LaneState::Running,
            reason: None,
            task: Some(TaskId::new(task)),
            pause_requested: false,
            stop_requested: false,
            asked: None,
            job: None,
            jobs_done: 0,
            runs_on: Some(bongos_lanes::HOSTED_PLACE.to_string()),
        };
        let status = LanesStatus {
            phase: None,
            table_commit: None,
            table_wait: None,
            // build-2 holds a task whose record names another lane: no run of build-1's shows.
            lanes: vec![lane(1, "t1"), lane(2, "t1")],
        };
        let now = chrono::DateTime::from_timestamp(read_at as i64 + 4, 0).unwrap();
        let rows =
            bongos_lanes::hosted_rows_of_status(&status, &held, &[], &provenance, now, read_at + 4);
        assert_eq!(
            rows[0].run_url.as_deref(),
            Some("https://example.invalid/runs/77")
        );
        assert!(!rows[0].provenance.is_empty());
        assert_eq!(rows[0].provenance, provenance.label(read_at + 4));
        assert_eq!(rows[1].run_url, None);
    });
}

#[test]
fn a_runs_listing_that_fails_leaves_the_caps_out_and_keeps_the_held_tasks() {
    use bongos_lanes::github_host::desktop_hosted_view;
    use bongos_project_repo_model::authority::Provenance;
    let t1 = RecordKey::Task("t1".into());
    let mut settings = HostedSettings::default();
    settings.caps.total = 0;
    let view = desktop_hosted_view(
        [(&t1, HELD_T1)],
        Err("offline".into()),
        &settings,
        &["build".to_string()],
        Provenance::Live,
    );
    assert!(view.caps.is_empty());
    assert!(
        !view
            .waits
            .iter()
            .any(|wait| matches!(wait, bongos_lanes::HostedWait::CapFull { .. }))
    );
    assert_eq!(view.held.len(), 1);
}

#[test]
fn live_fan_jobs_count_in_the_total_and_in_a_fan_out_usage() {
    use bongos_hosted_model::fan::{FanRequest, IndexState, branch_list, request_record};
    use bongos_hosted_model::note::HostedRun;
    use bongos_lanes::HostedWait;
    use bongos_lanes::github_host::hosted_view_of;

    let items: Vec<serde_json::Value> = (0..3)
        .map(|i| serde_json::json!(format!("item {i}")))
        .collect();
    let request = FanRequest {
        run: "run-one".into(),
        attempt: 1,
        workflow: "ship".into(),
        layer: "project".into(),
        definition_commit: "d".repeat(40),
        fan: "tests".into(),
        node: "each".into(),
        head: "a".repeat(40),
        repository: "app".into(),
        label: "ubuntu-24.04".into(),
        created_at: 1,
        class: bongos_hosted_model::dispatch::WorkClass::Step,
        branch_list: branch_list(&items),
        items,
        inputs: Default::default(),
        upstream: Default::default(),
        indexes: vec![
            IndexState::Dispatched(1),
            IndexState::Dispatched(1),
            IndexState::Requested,
        ],
        driver: HostedRun {
            run_id: "77".into(),
            attempt: 1,
            url: "https://example.invalid/run/77".into(),
        },
        rounds: Vec::new(),
        started_by: String::new(),
        nodes: Vec::new(),
        sides: Vec::new(),
        task: None,
        results: BTreeMap::new(),
        branch: String::new(),
        run_branch: String::new(),
        base_branch: String::new(),
        frozen: BTreeMap::new(),
        files: Default::default(),
    };
    let key = request_record(&request.id());
    let body = request.to_toml_string();
    let mut settings = HostedSettings::default();
    settings.caps.total = 3;
    settings.caps.fan_out = 2;
    settings.caps.kinds.insert("build".into(), 2);
    let kinds = vec!["build".to_string()];
    let runs = vec![lane_run(77, "bongos build-1", "in_progress")];
    let view = hosted_view_of([(&key, body.as_str())], &runs, &settings, &kinds);
    let line = bongos_lanes::caps_line(&view.caps);
    assert_eq!(
        line.as_deref(),
        Some("hosted jobs: total 3 of 3, fan-out 2 of 2, build 1 of 2")
    );
    assert!(view.waits.contains(&HostedWait::CapFull {
        name: "total".into()
    }));
    assert!(view.waits.contains(&HostedWait::FanCapFull {
        name: "fan-out".into()
    }));

    // With no fan request the usage is left out and the total counts lane runs only.
    let view = hosted_view_of(std::iter::empty(), &runs, &settings, &kinds);
    assert_eq!(
        bongos_lanes::caps_line(&view.caps).as_deref(),
        Some("hosted jobs: total 1 of 3, build 1 of 2")
    );
}

fn two_dispatched_fan_request() -> bongos_hosted_model::fan::FanRequest {
    use bongos_hosted_model::fan::{FanRequest, IndexState, branch_list};
    use bongos_hosted_model::note::HostedRun;

    let items: Vec<serde_json::Value> = (0..2)
        .map(|i| serde_json::json!(format!("item {i}")))
        .collect();
    FanRequest {
        run: "run-one".into(),
        attempt: 1,
        workflow: "ship".into(),
        layer: "project".into(),
        definition_commit: "d".repeat(40),
        fan: "tests".into(),
        node: "each".into(),
        head: "a".repeat(40),
        repository: "app".into(),
        label: "ubuntu-24.04".into(),
        created_at: 1,
        class: bongos_hosted_model::dispatch::WorkClass::Step,
        branch_list: branch_list(&items),
        items,
        inputs: Default::default(),
        upstream: Default::default(),
        indexes: vec![IndexState::Dispatched(1), IndexState::Dispatched(1)],
        driver: HostedRun {
            run_id: "77".into(),
            attempt: 1,
            url: "https://example.invalid/run/77".into(),
        },
        rounds: Vec::new(),
        started_by: String::new(),
        nodes: Vec::new(),
        sides: Vec::new(),
        task: None,
        results: BTreeMap::new(),
        branch: String::new(),
        run_branch: String::new(),
        base_branch: String::new(),
        frozen: BTreeMap::new(),
        files: Default::default(),
    }
}

#[test]
fn a_full_fan_out_cap_waits_only_when_an_index_waits() {
    use bongos_hosted_model::fan::request_record;
    use bongos_lanes::HostedWait;
    use bongos_lanes::github_host::hosted_view_of;

    let request = two_dispatched_fan_request();
    let key = request_record(&request.id());
    let body = request.to_toml_string();
    let mut settings = HostedSettings::default();
    settings.caps.fan_out = 2;
    let view = hosted_view_of([(&key, body.as_str())], &[], &settings, &[]);
    assert!(
        view.caps.iter().any(|cap| cap.name == "fan-out"),
        "the usage is shown"
    );
    assert!(
        !view
            .waits
            .iter()
            .any(|wait| matches!(wait, HostedWait::FanCapFull { .. })),
        "nothing waits, so no fan-out wait"
    );
}

#[test]
fn branch_retries_lists_the_branches_given_another_round() {
    use bongos_lanes::github_host::branch_retries;
    use bongos_lanes_model::{BranchState, FanProgress, IndexProgress, LaneId};

    let index = |index: u32, state: BranchState, round: Option<u32>| IndexProgress {
        index,
        item: format!("item {index}"),
        state,
        round,
        run_url: None,
        job_url: None,
        started_at: None,
    };
    let progress = Progress {
        fans: vec![FanProgress {
            request: "f1".into(),
            node: "each".into(),
            indexes: vec![
                index(0, BranchState::Retry, Some(1)),
                index(1, BranchState::Dispatched, Some(2)),
                index(2, BranchState::Running, Some(3)),
                index(3, BranchState::Running, Some(1)),
                index(4, BranchState::Dispatched, Some(1)),
            ],
        }],
        ..Progress::default()
    };
    let retries = branch_retries(&[(LaneId::new("build", 1), progress)]);
    assert_eq!(
        retries,
        std::collections::BTreeMap::from([
            (("f1".to_string(), 0), None),
            (("f1".to_string(), 1), Some(2)),
            (("f1".to_string(), 2), Some(3)),
        ])
    );
}

#[test]
fn a_demand_that_does_not_fit_the_fan_out_cap_whole_names_the_cap() {
    use bongos_hosted_model::fan::{IndexState, branch_list, request_record};
    use bongos_lanes::HostedWait;
    use bongos_lanes::github_host::hosted_view_of;

    let mut request = two_dispatched_fan_request();
    let items: Vec<serde_json::Value> = (0..10)
        .map(|i| serde_json::json!(format!("item {i}")))
        .collect();
    request.branch_list = branch_list(&items);
    request.items = items;
    request.indexes = (0..10)
        .map(|i| {
            if i < 6 {
                IndexState::Dispatched(1)
            } else {
                IndexState::Requested
            }
        })
        .collect();
    let key = request_record(&request.id());
    let body = request.to_toml_string();
    let mut settings = HostedSettings::default();
    settings.caps.fan_out = 8;
    settings.caps.total = 20;
    // Six live under a cap of eight, and four wanted: 6 + 4 passes 8, so it waits whole.
    let view = hosted_view_of([(&key, body.as_str())], &[], &settings, &[]);
    assert!(view.waits.contains(&HostedWait::FanCapFull {
        name: "fan-out".into()
    }));
    // Two wanted fit under the cap, so nothing waits.
    request.indexes[8] = IndexState::Local;
    request.indexes[9] = IndexState::Local;
    let body = request.to_toml_string();
    let view = hosted_view_of([(&key, body.as_str())], &[], &settings, &[]);
    assert!(
        !view
            .waits
            .iter()
            .any(|wait| matches!(wait, HostedWait::FanCapFull { .. }))
    );
}

#[test]
fn a_runs_listing_error_leaves_out_the_fan_out_wait_too() {
    use bongos_hosted_model::fan::{IndexState, request_record};
    use bongos_lanes::HostedWait;
    use bongos_lanes::github_host::desktop_hosted_view;

    let mut request = two_dispatched_fan_request();
    request.indexes.push(IndexState::Requested);
    request.items.push(serde_json::json!("item 2"));
    request.branch_list = bongos_hosted_model::fan::branch_list(&request.items);
    let key = request_record(&request.id());
    let body = request.to_toml_string();
    let mut settings = HostedSettings::default();
    settings.caps.fan_out = 2;
    let view = desktop_hosted_view(
        [(&key, body.as_str())],
        Err("no listing".to_string()),
        &settings,
        &[],
        bongos_project_repo_model::authority::Provenance::Live,
    );
    assert!(!view.waits.iter().any(|wait| matches!(
        wait,
        HostedWait::FanCapFull { .. } | HostedWait::CapFull { .. }
    )));
}

// A desktop read reads the planned lane slots and the fan records with the tasks' records, so the
// lane's progress and its fan branches' links show without waiting for a pass.
#[gpui::test]
fn a_desktop_read_carries_the_lane_progress_and_the_branch_links(cx: &mut TestAppContext) {
    use bongos_hosted_model::fan::request_record;
    use bongos_lanes::github_host::{desktop_hosted_view, remote_records_with_status};
    use bongos_lanes_model::{BranchState, FanProgress, IndexProgress, LaneId};
    use bongos_project_repo_model::authority::Provenance;

    let remote = FakeRemote::default();
    let t1 = RecordKey::Task("t1".into());
    remote.put(t1.clone(), HELD_T1.to_string());
    let request = two_dispatched_fan_request();
    let progress = Progress {
        lifecycle: ProgressLifecycle::Running,
        fans: vec![FanProgress {
            request: request.id(),
            node: "each".into(),
            indexes: vec![
                IndexProgress {
                    index: 0,
                    item: "item 0".into(),
                    state: BranchState::Running,
                    round: Some(1),
                    run_url: Some("https://example.invalid/run/90".into()),
                    job_url: Some("https://example.invalid/job/91".into()),
                    started_at: None,
                },
                IndexProgress {
                    index: 1,
                    item: "item 1".into(),
                    state: BranchState::Dispatched,
                    round: Some(1),
                    run_url: Some("https://example.invalid/run/90".into()),
                    job_url: None,
                    started_at: None,
                },
            ],
        }],
        ..Progress::default()
    };
    let mut lane = toml::Table::new();
    lane.insert("task".into(), "t1".into());
    lane.insert("progress".into(), toml::Value::try_from(&progress).unwrap());
    remote.put(
        RecordKey::Lane {
            engine: EngineId::new("hosted-build-1").unwrap(),
            lane: "build-1".into(),
        },
        toml::to_string(&lane).unwrap(),
    );
    remote.put(request_record(&request.id()), request.to_toml_string());
    let mut settings = HostedSettings::default();
    settings.caps.total = 4;
    settings.caps.fan_out = 2;
    settings.caps.kinds.insert("build".into(), 1);
    let kinds = vec!["build".to_string()];

    let records = block_on(remote_records_with_status(
        &remote,
        vec![t1],
        &[("build".to_string(), 1)],
        2,
        false,
    ))
    .unwrap();
    let view = desktop_hosted_view(
        records
            .iter()
            .map(|(key, stored)| (key, stored.body.as_str())),
        Ok(Vec::new()),
        &settings,
        &kinds,
        Provenance::Remote { at: 1_800_000_000 },
    );
    assert!(
        view.caps
            .iter()
            .any(|cap| cap.name == "fan-out" && cap.live == 2),
        "the fan record is read: {:?}",
        view.caps
    );
    cx.update(|cx| publish_hosted_view("p", view, cx));

    cx.update(|cx| {
        let lanes = bongos_lanes::remote_claims::HostedLaneProgress::get("p", cx);
        assert_eq!(lanes.len(), 1);
        assert_eq!(lanes[0].0, LaneId::new("build", 1));
        assert_eq!(lanes[0].1.fans[0].indexes.len(), 2);
        let links = &cx
            .global::<bongos_workflow::runs_panel::HostedBranchLinks>()
            .0;
        assert_eq!(
            links.get(&(request.id(), 0)).map(String::as_str),
            Some("https://example.invalid/job/91")
        );
        assert_eq!(
            links.get(&(request.id(), 1)).map(String::as_str),
            Some("https://example.invalid/run/90"),
            "a branch whose job is not listed links its round's run"
        );
    });
}

// The pass view's cap waits are the plan's own waits, mapped one to one.
#[test]
fn the_pass_view_shows_the_waits_of_the_plan() {
    use bongos_hosted_model::dispatch::{Wait, WaitReason};
    use bongos_lanes::HostedWait;
    use bongos_lanes::github_host::{hosted_view_of, hosted_view_with, plan_waits};
    let settings = HostedSettings::parse("schema = 1\n").unwrap();
    let kinds = vec!["build".to_string()];
    let waits = vec![
        Wait {
            id: "x".into(),
            kind: Some("build".into()),
            reason: WaitReason::KindCapFull,
        },
        Wait {
            id: "y".into(),
            kind: Some("build".into()),
            reason: WaitReason::LanesRoomFull,
        },
        Wait {
            id: "f".into(),
            kind: None,
            reason: WaitReason::FanOutFull,
        },
    ];
    let expected = vec![
        HostedWait::CapFull {
            name: "build".into(),
        },
        HostedWait::CapFull {
            name: "total".into(),
        },
        HostedWait::FanCapFull {
            name: "fan-out".into(),
        },
    ];
    assert_eq!(plan_waits(&waits), expected);

    let view = hosted_view_with(std::iter::empty(), &[], &settings, &kinds, Some(&waits));
    assert_eq!(view.waits[2..], expected, "after the two switch waits");
    let own = hosted_view_of(std::iter::empty(), &[], &settings, &kinds);
    assert!(own.waits[2..].is_empty(), "no plan, no cap is full");
}

fn view_of(
    task: &str,
    run: &str,
    cap: u32,
    lane: &str,
    at: Option<u64>,
) -> bongos_lanes::github_host::HostedView {
    bongos_lanes::github_host::HostedView {
        caps: vec![bongos_lanes::CapUsage {
            name: "total".into(),
            live: 1,
            cap,
        }],
        held: vec![(
            task.into(),
            bongos_lanes::remote_claims::TaskClaim::default(),
        )],
        runs: [(
            run.to_string(),
            (
                "github".to_string(),
                Some(format!("https://example.invalid/runs/{run}")),
            ),
        )]
        .into(),
        progress: vec![(
            bongos_lanes_model::LaneId::new(lane, 1),
            bongos_lanes_model::Progress::default(),
        )],
        provenance: at.map(|at| bongos_project_repo_model::authority::Provenance::Remote { at }),
        ..bongos_lanes::github_host::HostedView::default()
    }
}

#[gpui::test]
fn two_projects_published_in_turn_each_read_their_own_view(cx: &mut TestAppContext) {
    use bongos_lanes::remote_claims::{HeldTasks, HostedLaneProgress};
    use bongos_lanes::{HostedCapUsage, HostedReadProvenance};
    cx.update(|cx| {
        bongos_lanes::github_host::publish_hosted_view(
            "a",
            view_of("a-task", "1", 4, "build", Some(5)),
            cx,
        );
        bongos_lanes::github_host::publish_hosted_view(
            "b",
            view_of("b-task", "2", 8, "fix", None),
            cx,
        );

        assert_eq!(HostedCapUsage::get("a", cx)[0].cap, 4);
        assert_eq!(HostedCapUsage::get("b", cx)[0].cap, 8);
        assert_eq!(
            HostedReadProvenance::get("a", cx),
            bongos_project_repo_model::authority::Provenance::Remote { at: 5 }
        );
        assert_eq!(
            HostedReadProvenance::get("b", cx),
            bongos_project_repo_model::authority::Provenance::Live
        );
        assert_eq!(HeldTasks::get("a", cx)[0].0, "a-task");
        assert_eq!(HeldTasks::get("b", cx)[0].0, "b-task");
        assert_eq!(
            HostedLaneProgress::get("a", cx)[0].0,
            bongos_lanes_model::LaneId::new("build", 1)
        );
        assert_eq!(
            HostedLaneProgress::get("b", cx)[0].0,
            bongos_lanes_model::LaneId::new("fix", 1)
        );
        let all: Vec<String> = HeldTasks::held_all(cx)
            .into_iter()
            .map(|(t, _)| t)
            .collect();
        assert_eq!(all, ["a-task", "b-task"]);

        // The Runs panel lists both projects' runs.
        let infos = cx.global::<bongos_workflow::runs_panel::HostedRunInfos>();
        assert!(infos.0.contains_key("1") && infos.0.contains_key("2"));

        // One publish replaces one project's entry only.
        bongos_lanes::github_host::publish_hosted_view(
            "a",
            bongos_lanes::github_host::HostedView::default(),
            cx,
        );
        assert!(HostedCapUsage::get("a", cx).is_empty());
        assert_eq!(HostedCapUsage::get("b", cx)[0].cap, 8);
        let infos = cx.global::<bongos_workflow::runs_panel::HostedRunInfos>();
        assert!(!infos.0.contains_key("1") && infos.0.contains_key("2"));
    });
}

#[gpui::test]
fn a_project_never_published_reads_empty_and_live(cx: &mut TestAppContext) {
    use bongos_lanes::{HostedCapUsage, HostedReadProvenance};
    cx.update(|cx| {
        assert!(HostedCapUsage::get("none", cx).is_empty());
        assert_eq!(
            HostedReadProvenance::get("none", cx),
            bongos_project_repo_model::authority::Provenance::Live
        );
        bongos_lanes::github_host::publish_hosted_view(
            "a",
            view_of("t", "1", 4, "build", Some(5)),
            cx,
        );
        assert!(HostedCapUsage::get("none", cx).is_empty());
        assert_eq!(
            HostedReadProvenance::get("none", cx),
            bongos_project_repo_model::authority::Provenance::Live
        );
        assert!(bongos_lanes::remote_claims::HeldTasks::get("none", cx).is_empty());
        assert!(bongos_lanes::HostedWaits::get("none", cx).is_empty());
    });
}

#[test]
fn a_halted_task_gets_a_halted_row_and_no_lane_row() {
    use bongos_lanes::LanesStatus;
    use bongos_lanes::{halted_rows, hosted_rows_of_status};
    use bongos_project_repo_model::authority::Provenance;
    use chrono::{TimeZone as _, Utc};

    let key = RecordKey::Task("task-3".to_string());
    let body = "state = \"halted\"\n".to_string();
    let records = [(&key, body.as_str())];
    let view =
        bongos_lanes::github_host::hosted_view_of(records, &[], &HostedSettings::default(), &[]);
    let rows = halted_rows(&view.halted);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].task, "task-3");
    assert!(rows[0].may_release);
    assert_eq!(rows[0].text(), "task-3  may be released");
    let now = Utc.with_ymd_and_hms(2030, 1, 1, 12, 0, 0).unwrap();
    let status = LanesStatus {
        phase: None,
        table_commit: None,
        table_wait: None,
        lanes: Vec::new(),
    };
    let lanes = hosted_rows_of_status(&status, &view.held, &[], &Provenance::Live, now, 0);
    assert!(lanes.is_empty());
}
