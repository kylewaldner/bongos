use std::collections::BTreeSet;

use bongos_work_model::LandingMode;
use bongos_work_model::Timestamp;
use bongos_work_model::groups::{GroupPolicy, GroupRecord, Phase, UpdateRequest};
use toml::value::{Datetime, Time};

use crate::graph::{EdgeKind, PickEdge};
use crate::group_jobs::*;
use crate::picker::{AssignedWork, ExtensionTree, PickOptions};
use crate::rank::RankKey;
use crate::rank::RankLevel;
use crate::state::*;
use crate::table::{LaneTable, parse};

fn id(text: &str) -> TaskId {
    TaskId::new(text)
}

fn lane(kind: &str, index: u32) -> LaneId {
    LaneId::new(kind, index)
}

/// `offset` seconds after a fixed base, with no calendar date.
fn at(offset: u32) -> Timestamp {
    Datetime {
        date: None,
        time: Some(Time {
            hour: (offset / 3600) as u8,
            minute: (offset / 60 % 60) as u8,
            second: (offset % 60) as u8,
            nanosecond: 0,
        }),
        offset: None,
    }
}

fn table(body: &str) -> LaneTable {
    parse(&format!("schema = 1\n{body}")).unwrap()
}

fn builds() -> LaneTable {
    table("[[kind]]\nname = \"build\"\ncount = 2\n")
}

fn group(name: &str) -> PickGroup {
    PickGroup {
        id: id(name),
        path: vec![id(name)],
        repo: None,
        branch: format!("group/{name}"),
        policy: GroupPolicy {
            landing: LandingMode::Direct,
            retries: 1,
            behind: 10,
        },
        record: GroupRecord::default(),
        behind: None,
        landing_live: false,
        children: Vec::new(),
        edges: Vec::new(),
        held: None,
        areas: BTreeSet::new(),
        active_run: None,
        work_kind: None,
        workflows: GroupWorkflows {
            design: Some("design-group".to_string()),
            update: Some("update-group".to_string()),
            finish: Some("finish-group".to_string()),
        },
        rank: RankKey { levels: vec![] },
    }
}

/// A rank key of one level: a lower `order` is better.
fn ranked(order: u32) -> RankKey {
    RankKey {
        levels: vec![RankLevel {
            task: id("top"),
            started: false,
            chain: 0,
            order,
        }],
    }
}

fn before(pick: &GroupPick) -> Vec<(String, GroupJob)> {
    pick.before_pick()
        .iter()
        .map(|candidate| (candidate.group.0.clone(), candidate.job))
        .collect()
}

fn after(pick: &GroupPick) -> Vec<(String, GroupJob)> {
    pick.after_pick()
        .iter()
        .map(|candidate| (candidate.group.0.clone(), candidate.job))
        .collect()
}

fn pair(name: &str, job: GroupJob) -> (String, GroupJob) {
    (name.to_string(), job)
}

fn child(name: &str, finished: bool, landed: Option<u32>) -> GroupChild {
    GroupChild {
        id: id(name),
        finished,
        landed_at: landed.map(at),
    }
}

/// A group whose children all landed, the last at offset 100.
fn landed_group(name: &str) -> PickGroup {
    let mut group = group(name);
    group.children = vec![
        child(&format!("{name}-a"), true, Some(50)),
        child(&format!("{name}-b"), true, Some(100)),
    ];
    group
}

fn candidates_on(
    groups: &[PickGroup],
    table: &LaneTable,
    on: &LaneId,
    opts: &PickOptions,
    busy: &[BusyUnit],
) -> GroupPick {
    group_candidates(groups, table, &LanesState::default(), on, opts, busy)
}

fn plain(groups: &[PickGroup]) -> GroupPick {
    candidates_on(
        groups,
        &builds(),
        &lane("build", 1),
        &PickOptions::default(),
        &[],
    )
}

fn jobs(pick: &GroupPick) -> Vec<(String, GroupJob)> {
    pick.candidates
        .iter()
        .map(|candidate| (candidate.group.0.clone(), candidate.job))
        .collect()
}

fn wait_of(pick: &GroupPick, group: &str, job: GroupJob) -> Option<GroupWaitReason> {
    pick.waits
        .iter()
        .find(|waiting| waiting.group == id(group) && waiting.job == job)
        .map(|waiting| waiting.reason.clone())
}

#[test]
fn group_jobs_childless_group_with_design_workflow_is_a_candidate() {
    let pick = plain(&[group("g")]);
    assert_eq!(jobs(&pick), vec![("g".to_string(), GroupJob::Design)]);
    assert!(pick.waits.is_empty());
    let candidate = &pick.candidates[0];
    assert_eq!(candidate.workflow, "design-group");
    assert_eq!(
        candidate.work,
        AssignedWork::Extension {
            kind: "task-group".to_string(),
            task: Some(id("g")),
            payload: serde_json::json!({ "job": "design" }),
            tree: Some(ExtensionTree {
                repo: None,
                base: Some("group/g".to_string()),
                merge_into: None,
            }),
        }
    );

    let mut designed = group("g");
    designed.record.design = Phase::Done { created: 0 };
    let pick = plain(&[designed]);
    assert!(pick.candidates.is_empty());
    assert_eq!(
        wait_of(&pick, "g", GroupJob::Design),
        Some(GroupWaitReason::Group(GroupWait::DesignDone))
    );

    let mut no_design = group("g");
    no_design.workflows.design = None;
    let pick = plain(&[no_design]);
    assert!(pick.candidates.is_empty());
    assert_eq!(
        wait_of(&pick, "g", GroupJob::Design),
        Some(GroupWaitReason::Group(GroupWait::NoDesignWorkflow))
    );
}

#[test]
fn group_jobs_group_with_children_is_not_designed() {
    let mut g = group("g");
    g.children = vec![child("a", false, None)];
    let pick = plain(&[g]);
    assert!(
        pick.candidates
            .iter()
            .all(|candidate| candidate.job != GroupJob::Design)
    );
    assert_eq!(wait_of(&pick, "g", GroupJob::Design), None);
}

#[test]
fn group_jobs_finish_waits_child_open_naming_the_open_child() {
    let mut g = group("g");
    g.children = vec![
        child("a", true, Some(10)),
        child("b", false, None),
        child("c", false, None),
    ];
    g.record.last_update_at = Some(at(20));
    let pick = plain(&[g]);
    assert!(pick.candidates.is_empty());
    assert_eq!(
        wait_of(&pick, "g", GroupJob::Finish),
        Some(GroupWaitReason::Group(GroupWait::ChildOpen {
            child: id("b")
        }))
    );
}

#[test]
fn group_jobs_finish_after_landing_yields_update_then_finish() {
    let mut g = landed_group("g");
    g.record.last_update_at = Some(at(80));
    let pick = plain(std::slice::from_ref(&g));
    assert_eq!(jobs(&pick), vec![("g".to_string(), GroupJob::Update)]);
    assert_eq!(pick.candidates[0].workflow, "update-group");
    assert_eq!(
        wait_of(&pick, "g", GroupJob::Finish),
        Some(GroupWaitReason::Group(GroupWait::NotUpdated))
    );

    // The timed behind count never gates the finish.
    g.record.last_update_at = Some(at(120));
    g.behind = Some(BehindFact {
        count: 3,
        at: at(130),
    });
    let pick = plain(std::slice::from_ref(&g));
    assert_eq!(jobs(&pick), vec![("g".to_string(), GroupJob::Finish)]);
    assert_eq!(pick.candidates[0].workflow, "finish-group");
    assert!(pick.waits.is_empty());

    // A landing going on holds an update until it ends.
    let mut behind = group("h");
    behind.children = vec![child("h-a", false, None)];
    behind.behind = Some(BehindFact {
        count: 10,
        at: at(5),
    });
    behind.landing_live = true;
    let pick = plain(std::slice::from_ref(&behind));
    assert_eq!(
        wait_of(&pick, "h", GroupJob::Update),
        Some(GroupWaitReason::Group(GroupWait::Landing))
    );
    behind.landing_live = false;
    assert_eq!(
        jobs(&plain(&[behind])),
        vec![("h".to_string(), GroupJob::Update)]
    );

    let mut requested = landed_group("r");
    requested.record.last_update_at = Some(at(120));
    requested.record.update = Some(UpdateRequest { at: at(125) });
    requested.record.finish = Phase::Running {
        run: bongos_work_model::groups::GroupRunId("run-1".to_string()),
    };
    let pick = plain(&[requested]);
    assert!(pick.candidates.is_empty());
    assert_eq!(
        wait_of(&pick, "r", GroupJob::Update),
        Some(GroupWaitReason::Group(GroupWait::FinishStarted))
    );
    assert_eq!(
        wait_of(&pick, "r", GroupJob::Finish),
        Some(GroupWaitReason::Group(GroupWait::FinishStarted))
    );
}

#[test]
fn group_jobs_failed_leaf_holds_only_its_dependent() {
    // Group `g` has a failed child: its finish waits on it, and `d`, a group with an edge to the
    // failed leaf, waits too. Group `other` is not held.
    let mut g = group("g");
    g.children = vec![child("a", true, Some(10)), child("failed", false, None)];
    g.record.update = Some(UpdateRequest { at: at(15) });
    let mut dependent = landed_group("d");
    dependent.record.last_update_at = Some(at(200));
    dependent.edges.push(PickEdge {
        kind: EdgeKind::After,
        target: id("failed"),
        unblock: "merged".to_string(),
        reached: false,
        progress: "failed".to_string(),
    });
    let mut other = landed_group("other");
    other.record.last_update_at = Some(at(200));

    let pick = plain(&[g, dependent, other]);
    assert_eq!(
        jobs(&pick),
        vec![
            ("g".to_string(), GroupJob::Update),
            ("other".to_string(), GroupJob::Finish),
        ]
    );
    assert_eq!(
        wait_of(&pick, "g", GroupJob::Finish),
        Some(GroupWaitReason::Group(GroupWait::ChildOpen {
            child: id("failed")
        }))
    );
    assert_eq!(
        wait_of(&pick, "d", GroupJob::Finish),
        Some(GroupWaitReason::Pick(WaitReason::Dependency {
            on: id("failed"),
            progress: "failed".to_string(),
        }))
    );
}

#[test]
fn group_jobs_pins_and_areas_apply() {
    let pinned = table(
        "[[kind]]\nname = \"build\"\ncount = 2\n[[kind]]\nname = \"design\"\n[[pin]]\ntask = \"g\"\nkind = \"design\"\n",
    );
    let opts = PickOptions::default();
    let pick = candidates_on(&[group("g")], &pinned, &lane("build", 1), &opts, &[]);
    assert!(pick.candidates.is_empty());
    assert_eq!(
        wait_of(&pick, "g", GroupJob::Design),
        Some(GroupWaitReason::Pick(WaitReason::Pin {
            to: "design".to_string()
        }))
    );
    let pick = candidates_on(&[group("g")], &pinned, &lane("design", 1), &opts, &[]);
    assert_eq!(jobs(&pick), vec![("g".to_string(), GroupJob::Design)]);

    // A pin on an ancestor applies to the group.
    let mut nested = group("g");
    nested.path = vec![id("top"), id("g")];
    let pin_top = table(
        "[[kind]]\nname = \"build\"\ncount = 2\n[[pin]]\ntask = \"top\"\nlane = \"build-2\"\n",
    );
    let pick = candidates_on(&[nested], &pin_top, &lane("build", 1), &opts, &[]);
    assert_eq!(
        wait_of(&pick, "g", GroupJob::Design),
        Some(GroupWaitReason::Pick(WaitReason::Pin {
            to: "build-2".to_string()
        }))
    );

    let mut tagged = group("g");
    tagged.areas = BTreeSet::from(["editor".to_string()]);
    let busy = [BusyUnit {
        task: id("u"),
        areas: BTreeSet::from(["editor".to_string()]),
        lane: Some(lane("build", 2)),
        where_: "in flight on build-2".to_string(),
    }];
    let pick = candidates_on(
        std::slice::from_ref(&tagged),
        &builds(),
        &lane("build", 1),
        &opts,
        &busy,
    );
    assert_eq!(
        wait_of(&pick, "g", GroupJob::Design),
        Some(GroupWaitReason::Pick(WaitReason::Area {
            tag: "editor".to_string(),
            with: id("u"),
            where_: "in flight on build-2".to_string(),
        }))
    );
    // The unit on the lane itself, and a kind with areas off, do not hold it.
    let pick = candidates_on(
        std::slice::from_ref(&tagged),
        &builds(),
        &lane("build", 2),
        &opts,
        &busy,
    );
    assert_eq!(jobs(&pick), vec![("g".to_string(), GroupJob::Design)]);
    let off = table("[[kind]]\nname = \"build\"\ncount = 2\nareas = false\n");
    let pick = candidates_on(&[tagged], &off, &lane("build", 1), &opts, &busy);
    assert_eq!(jobs(&pick), vec![("g".to_string(), GroupJob::Design)]);
}

#[test]
fn group_jobs_hold_on_group_holds_its_finish() {
    let mut g = landed_group("g");
    g.record.last_update_at = Some(at(200));
    let mut opts = PickOptions::default();
    let fix = WaitReason::Fix {
        fix: "fixes#3".to_string(),
        exhausted: false,
        note: None,
    };
    opts.holds.insert(id("g"), fix.clone());
    let pick = candidates_on(
        std::slice::from_ref(&g),
        &builds(),
        &lane("build", 1),
        &opts,
        &[],
    );
    assert!(pick.candidates.is_empty());
    assert_eq!(
        wait_of(&pick, "g", GroupJob::Finish),
        Some(GroupWaitReason::Pick(fix))
    );

    g.held = Some("by hand".to_string());
    let pick = plain(&[g]);
    assert_eq!(
        wait_of(&pick, "g", GroupJob::Finish),
        Some(GroupWaitReason::Pick(WaitReason::Held {
            reason: "by hand".to_string()
        }))
    );
}

#[test]
fn group_jobs_lane_kind_rules_and_missing_workflow() {
    let ruled = table(
        "[[kind]]\nname = \"build\"\nrules = [\"step\"]\n[[kind]]\nname = \"groups\"\n[rules.step]\nwork_kind = \"step\"\nworkflow = \"w\"\n",
    );
    let opts = PickOptions::default();
    let pick = candidates_on(&[group("g")], &ruled, &lane("build", 1), &opts, &[]);
    assert_eq!(
        wait_of(&pick, "g", GroupJob::Design),
        Some(GroupWaitReason::Pick(WaitReason::LaneKind {
            kind: "groups".to_string()
        }))
    );
    let mut step = group("g");
    step.work_kind = Some("step".to_string());
    let pick = candidates_on(&[step], &ruled, &lane("build", 1), &opts, &[]);
    assert_eq!(jobs(&pick), vec![("g".to_string(), GroupJob::Design)]);

    let mut no_finish = landed_group("g");
    no_finish.record.last_update_at = Some(at(200));
    no_finish.workflows.finish = None;
    let pick = plain(&[no_finish]);
    assert_eq!(
        wait_of(&pick, "g", GroupJob::Finish),
        Some(GroupWaitReason::Group(GroupWait::NoWorkflow))
    );
}

#[test]
fn group_jobs_threshold_update_is_after_pick_only() {
    let mut g = group("g");
    g.children = vec![child("g-a", false, None)];
    g.behind = Some(BehindFact {
        count: 10,
        at: at(5),
    });
    let pick = plain(std::slice::from_ref(&g));
    assert_eq!(after(&pick), vec![pair("g", GroupJob::Update)]);
    assert!(before(&pick).is_empty());
    assert!(!pick.after_pick()[0].requested);

    g.landing_live = true;
    let pick = plain(&[g]);
    assert!(before(&pick).is_empty());
    assert!(after(&pick).is_empty());
    assert_eq!(
        wait_of(&pick, "g", GroupJob::Update),
        Some(GroupWaitReason::Group(GroupWait::Landing))
    );
}

#[test]
fn group_jobs_requested_update_and_due_finish_are_before_pick() {
    let mut requested = group("r");
    requested.children = vec![child("r-a", false, None)];
    requested.record.update = Some(UpdateRequest { at: at(5) });
    let mut due = landed_group("d");
    due.record.last_update_at = Some(at(80));
    let pick = plain(&[requested, due]);
    assert!(after(&pick).is_empty());
    assert_eq!(
        before(&pick),
        vec![pair("r", GroupJob::Update), pair("d", GroupJob::Update)]
    );
    assert!(pick.before_pick()[0].requested);
    assert!(!pick.before_pick()[1].requested);

    let mut finishing = landed_group("f");
    finishing.record.last_update_at = Some(at(120));
    let pick = plain(&[finishing]);
    assert_eq!(before(&pick), vec![pair("f", GroupJob::Finish)]);
}

#[test]
fn group_jobs_finish_requested_ranks_first_in_before_pick() {
    let mut asked = landed_group("asked");
    asked.record.last_update_at = Some(at(120));
    asked.record.finish_requested = true;
    asked.rank = ranked(9);
    let mut design = group("design");
    design.rank = ranked(1);
    let mut other = landed_group("other");
    other.record.last_update_at = Some(at(120));
    other.rank = ranked(2);
    let pick = plain(&[design, other, asked]);
    assert_eq!(
        before(&pick),
        vec![
            pair("asked", GroupJob::Finish),
            pair("design", GroupJob::Design),
            pair("other", GroupJob::Finish),
        ]
    );
}

#[test]
fn group_jobs_better_rank_wins_then_job_then_group_id() {
    let mut worse = group("a-worse");
    worse.rank = ranked(5);
    let mut better = group("z-better");
    better.rank = ranked(1);
    // Same rank: the design goes before the finish, then the group id breaks the tie.
    let mut tie_finish = landed_group("m");
    tie_finish.record.last_update_at = Some(at(120));
    tie_finish.rank = ranked(3);
    let mut tie_design_b = group("tb");
    tie_design_b.rank = ranked(3);
    let mut tie_design_a = group("ta");
    tie_design_a.rank = ranked(3);
    let pick = plain(&[worse, tie_finish, tie_design_b, better, tie_design_a]);
    assert_eq!(
        before(&pick),
        vec![
            pair("z-better", GroupJob::Design),
            pair("ta", GroupJob::Design),
            pair("tb", GroupJob::Design),
            pair("m", GroupJob::Finish),
            pair("a-worse", GroupJob::Design),
        ]
    );
}

#[test]
fn group_jobs_requested_update_ranks_before_better_ranked_design() {
    let mut design = group("design");
    design.rank = ranked(1);
    let mut requested = group("r");
    requested.children = vec![child("r-a", false, None)];
    requested.record.update = Some(UpdateRequest { at: at(5) });
    requested.rank = ranked(8);
    let pick = plain(&[design, requested]);
    assert_eq!(
        before(&pick),
        vec![
            pair("r", GroupJob::Update),
            pair("design", GroupJob::Design)
        ]
    );
}
