//! The area-order exemption shown: under the lane in the dry-run buffer and on the lane's row in
//! the Lanes view, and a registered parked source that lets the conflicting unit in.

use std::collections::BTreeSet;

use bongos_lanes_model::{
    Author, EdgeKind, JobRecord, LaneId, LaneRecord, LaneState, LaneTable, LanesState, OpenTodo,
    OwnerRecord, OwnerState, PickEdge, PickGraph, PickOptions, PickTask, RunSubject, TaskId,
    TaskState, explain, parse,
};
use bongos_work_model::store::WorkTree;
use gpui::TestAppContext;

use bongos_lanes::WaitTextFormatters;
use bongos_lanes::{DispatcherPhase, LaneStatus, LanesStatus};
use bongos_lanes::{DryRunInputs, dry_run_buffer};
use bongos_lanes::{ParkedJobs, live_facts};
use bongos_lanes::{RowFacts, lanes_view_rows};

const EXEMPTION_LINE: &str = "allowed in area `editor`: Modal minibuffer's step 5 waits for it";

fn id(text: &str) -> TaskId {
    TaskId::new(text)
}

fn lane(index: u32) -> LaneId {
    LaneId::new("build", index)
}

fn table() -> LaneTable {
    parse("schema = 1\n[[kind]]\nname = \"build\"\ncount = 2\n").unwrap()
}

fn leaf(name: &str) -> PickTask {
    let mut task = PickTask::leaf(name);
    task.open_todo = Some(OpenTodo {
        index: 0,
        name: "implement".to_string(),
        workflow: Some("w".to_string()),
    });
    task
}

fn editor(mut task: PickTask, name: &str) -> PickTask {
    task.areas = vec!["editor".to_string()];
    task.name = name.to_string();
    task
}

/// T1 "Modal minibuffer": a1 done, a3 "step 5" depends on b1. T2 "Minibuffer history": b1, b2.
/// Both are tagged `editor`; T1 is in flight on build-1.
fn graph(parked: &BTreeSet<TaskId>) -> PickGraph {
    let mut a1 = leaf("a1");
    a1.state = TaskState::Done;
    let mut a3 = leaf("a3");
    a3.name = "step 5".to_string();
    a3.depends_on.push(PickEdge {
        kind: EdgeKind::DependsOn,
        target: id("b1"),
        unblock: "merged".to_string(),
        reached: false,
        progress: "ready; needs merged".to_string(),
    });
    a3.active_run = Some("run-a3".to_string());
    a3.parked = parked.contains(&id("a3"));
    PickGraph::new(
        vec![id("T1"), id("T2")],
        vec![
            editor(PickTask::group("T1", &["a1", "a3"]), "Modal minibuffer"),
            a1,
            a3,
            editor(PickTask::group("T2", &["b1", "b2"]), "Minibuffer history"),
            leaf("b1"),
            leaf("b2"),
        ],
    )
}

/// T1 is in flight on build-1, whose job runs a3.
fn state() -> LanesState {
    let mut state = LanesState::default();
    let mut record = LaneRecord::new(&lane(1), LaneState::Running);
    record.job = Some(JobRecord {
        run_id: "run-a3".to_string(),
        subject: RunSubject::Task(id("a3")),
        workflow: "w".to_string(),
        started: "t0".to_string(),
        definition_commit: None,
        extension: None,
    });
    state.lanes.insert(lane(1), record);
    state
        .lanes
        .insert(lane(2), LaneRecord::new(&lane(2), LaneState::Idle));
    state.owners.insert(
        id("T1"),
        OwnerRecord {
            lane: Some(lane(1)),
            state: OwnerState::Active,
            since: "t0".to_string(),
            by: Author::System,
            reason: None,
            prepared_commit: None,
            refreshed: false,
        },
    );
    state
}

fn parked_a3() -> BTreeSet<TaskId> {
    BTreeSet::from([id("a3")])
}

fn buffer(graph: &PickGraph, state: &LanesState) -> String {
    dry_run_buffer(
        &DryRunInputs {
            project: "p",
            graph,
            state,
            table: &table(),
            options: &PickOptions::default(),
        },
        &[],
        &WaitTextFormatters::default(),
    )
}

fn lane_status(index: u32, state: LaneState) -> LaneStatus {
    LaneStatus {
        id: lane(index),
        state,
        reason: None,
        task: None,
        pause_requested: false,
        stop_requested: false,
        asked: None,
        job: None,
        jobs_done: 0,
        runs_on: None,
    }
}

#[test]
fn the_dry_run_buffer_shows_the_exemption_under_the_lane_it_applies_to() {
    let graph = graph(&parked_a3());
    let text = buffer(&graph, &state());
    let lines: Vec<&str> = text.lines().collect();
    let at = lines
        .iter()
        .position(|line| line.starts_with("build-2 would pick: b1"))
        .unwrap_or_else(|| panic!("{text}"));
    assert_eq!(lines[at + 1], format!("  {EXEMPTION_LINE}"), "{text}");
    assert_eq!(text.matches("allowed in area").count(), 1, "{text}");
}

#[test]
fn the_lanes_view_row_shows_the_exemption() {
    let graph = graph(&parked_a3());
    let dry = explain(&graph, &state(), &table(), &PickOptions::default());
    let status = LanesStatus {
        phase: Some(DispatcherPhase::Running),
        table_commit: None,
        table_wait: None,
        lanes: vec![
            lane_status(1, LaneState::Running),
            lane_status(2, LaneState::Idle),
        ],
    };
    let rows = lanes_view_rows(
        &status,
        &RowFacts {
            goal: &|_| None,
            run_lifecycle: &|_| None,
            exemption: &|exemption| exemption.text(&graph),
            group_record: &|_| None,
        },
        Some(&dry),
        &WaitTextFormatters::default(),
    );
    assert!(rows.rows[0].allowed.is_empty());
    assert_eq!(rows.rows[1].allowed, vec![EXEMPTION_LINE.to_string()]);
}

fn a3_is_parked(_tree: &WorkTree) -> BTreeSet<TaskId> {
    BTreeSet::from([id("a3")])
}

#[gpui::test]
fn a_registered_source_parks_a_leaf_and_the_dry_run_lets_the_unit_in(cx: &mut TestAppContext) {
    // With nothing registered no leaf is parked, and b1 waits behind the live job of a3.
    let tree = WorkTree::default();
    let before = cx.update(|cx| live_facts(&tree, cx));
    assert!(before.parked.is_empty());
    let text = buffer(&graph(&before.parked), &state());
    assert!(text.contains("build-2 would pick: nothing"), "{text}");
    assert!(!text.contains("allowed in area"), "{text}");

    let after = cx.update(|cx| {
        ParkedJobs::register(a3_is_parked, cx);
        live_facts(&tree, cx)
    });
    assert_eq!(after.parked, parked_a3());
    let text = buffer(&graph(&after.parked), &state());
    assert!(text.contains("build-2 would pick: b1"), "{text}");
    assert!(text.contains(EXEMPTION_LINE), "{text}");
}
