use bongos_lanes_model::{
    AssignedWork, Assignment, DryRun, LaneId, PickGraph, PickOutcome, RankKey, TaskId, WaitReason,
    Waiting, WorkAheadLine, WorkAheadReason,
};

use super::{dry_run_text, work_ahead_text};
use crate::wait_text::WaitTextFormatters;

const ALL: [WorkAheadReason; 9] = [
    WorkAheadReason::SwitchOff,
    WorkAheadReason::OptedOut,
    WorkAheadReason::EdgeOnGroup,
    WorkAheadReason::TwoParents,
    WorkAheadReason::ParentNotInReview,
    WorkAheadReason::GrandparentNotComplete,
    WorkAheadReason::WorkAheadUsed,
    WorkAheadReason::NoFreeLane,
    WorkAheadReason::Area,
];

fn dry(
    waiting: Vec<Waiting>,
    work_ahead: Vec<WorkAheadLine>,
    per_lane: Vec<(LaneId, PickOutcome)>,
) -> DryRun {
    DryRun {
        per_lane,
        waiting,
        ready: 0,
        critical_path: 0,
        parallel: 0,
        work_ahead,
    }
}

fn waits(task: &str) -> Waiting {
    Waiting {
        task: TaskId::new(task),
        reason: WaitReason::Other("waits for its parent".into()),
    }
}

fn assignment(task: &str) -> Assignment {
    Assignment {
        work: AssignedWork::Leaf {
            task: TaskId::new(task),
            todo_index: None,
        },
        workflow: "build".into(),
        inputs: Vec::new(),
        rank: RankKey { levels: Vec::new() },
        reason: String::new(),
        owner_change: Vec::new(),
        refresh_first: false,
        refresh: None,
        run_id: None,
        unattended: None,
        exemptions: Vec::new(),
        work_ahead: Some((TaskId::new("parent"), "depends_on".into())),
    }
}

#[test]
fn every_reason_reads_as_no_with_its_words_under_the_waiting_task() {
    let waiting: Vec<Waiting> = (0..ALL.len()).map(|i| waits(&format!("leaf{i}"))).collect();
    let lines: Vec<WorkAheadLine> = ALL
        .iter()
        .enumerate()
        .map(|(i, reason)| WorkAheadLine::refused(TaskId::new(format!("leaf{i}")), *reason))
        .collect();
    let text = dry_run_text(
        &PickGraph::new(Vec::new(), []),
        &dry(waiting, lines, Vec::new()),
        &[],
        &WaitTextFormatters::default(),
    );
    for (i, reason) in ALL.iter().enumerate() {
        let expected = format!("leaf{i}   waits for its parent\n    work ahead: no ({reason})\n");
        assert!(text.contains(&expected), "{reason:?} missing from:\n{text}");
    }
}

#[test]
fn a_leaf_a_lane_would_work_ahead_reads_as_yes_on_that_lane() {
    let lane = LaneId::new("build", 1);
    let run = dry(
        vec![waits("child")],
        vec![WorkAheadLine::taken(TaskId::new("child"))],
        vec![(lane, PickOutcome::Assign(assignment("child")))],
    );
    let line = &run.work_ahead[0];
    assert_eq!(work_ahead_text(&run, line), "work ahead: yes on build-1");
    let text = dry_run_text(
        &PickGraph::new(Vec::new(), []),
        &run,
        &[],
        &WaitTextFormatters::default(),
    );
    assert!(text.contains("build-1 would pick: child"), "{text}");
    assert!(text.contains("  work ahead: yes on build-1\n"), "{text}");
    assert!(text.contains("    work ahead: yes on build-1\n"), "{text}");
}
