use bongos_lanes_model::{
    LaneId, LaneState, ParentChange, Progress, TaskId, WorkAheadMark, WorkAheadState,
};
use bongos_project_repo_model::authority::Provenance;
use chrono::{TimeZone as _, Utc};

use super::{
    HostedLaneFacts, LaneRow, LanesViewRows, WorkAheadFact, WorkAheadNote, apply_pipeline_counters,
    apply_work_ahead, hosted_rows,
};
use crate::remote_claims::LaneClaim;

fn fact(state: WorkAheadState, merge_pending: bool, unmerged: Option<u32>) -> WorkAheadFact {
    WorkAheadFact {
        child: TaskId::new("child"),
        mark: WorkAheadMark {
            parent: TaskId::new("parent"),
            edge: "depends_on".into(),
            state,
            merged_tip: None,
            merge_pending,
        },
        unmerged,
    }
}

fn no_names(_: &TaskId) -> Option<String> {
    None
}

fn row(task: &str) -> LaneRow {
    LaneRow {
        id: LaneId::new("build", 1),
        kind: "build".into(),
        state: LaneState::Running,
        task: Some(TaskId::new(task)),
        goal: None,
        workflow: None,
        group_job: None,
        run: None,
        run_lifecycle: None,
        job_started: None,
        in_job: None,
        reason: None,
        allowed: Vec::new(),
        runs_on: None,
        work_ahead: None,
    }
}

fn rows(lanes: Vec<LaneRow>) -> LanesViewRows {
    LanesViewRows {
        header: "1 of 1 lanes busy".into(),
        dispatcher: "running",
        table_commit: None,
        rows: lanes,
        needs_you: Vec::new(),
        source_note: None,
        hosted: Vec::new(),
        halted: Vec::new(),
        caps_line: None,
    }
}

#[test]
fn the_marker_says_up_to_date_or_counts_the_commits_not_merged() {
    let up_to_date = WorkAheadNote::of(&fact(WorkAheadState::Active, false, None), &no_names);
    assert_eq!(
        up_to_date.marker,
        "working ahead: child on parent, up to date"
    );
    assert_eq!(up_to_date.waits, "waits for parent before it can ship");
    assert!(!up_to_date.needs_resolution);

    let behind = WorkAheadNote::of(&fact(WorkAheadState::Active, false, Some(3)), &no_names);
    assert_eq!(
        behind.marker,
        "working ahead: child on parent, 3 parent commits not merged yet"
    );
    let pending = WorkAheadNote::of(&fact(WorkAheadState::Active, true, None), &no_names);
    assert_eq!(
        pending.marker,
        "working ahead: child on parent, 1 parent commit not merged yet"
    );
}

#[test]
fn a_parent_changed_or_parked_record_asks_for_resolution() {
    let changed = WorkAheadNote::of(
        &fact(
            WorkAheadState::ParentChanged {
                why: ParentChange::Cancelled,
                since: "2030-01-01T00:00:00Z".into(),
            },
            false,
            None,
        ),
        &no_names,
    );
    assert_eq!(changed.marker, "parent changed: was cancelled");
    assert!(changed.needs_resolution);

    let parked = WorkAheadNote::of(
        &fact(
            WorkAheadState::Parked {
                by: "Ada".into(),
                since: "2030-01-01T00:00:00Z".into(),
            },
            false,
            None,
        ),
        &no_names,
    );
    assert_eq!(parked.marker, "parked by Ada");
    assert!(parked.needs_resolution);
}

#[test]
fn the_row_of_a_worked_ahead_leaf_carries_the_note_and_the_header_the_counts() {
    let mut view = rows(vec![row("child"), row("other")]);
    let facts = [fact(
        WorkAheadState::ParentChanged {
            why: ParentChange::Split,
            since: "2030-01-01T00:00:00Z".into(),
        },
        false,
        None,
    )];
    apply_work_ahead(&mut view, &facts, &no_names);
    assert_eq!(
        view.rows[0].work_ahead.as_ref().map(|n| n.marker.as_str()),
        Some("parent changed: was split")
    );
    assert_eq!(view.rows[1].work_ahead, None);
    assert_eq!(
        view.header,
        "1 of 1 lanes busy, 0 working ahead, 1 parent changed"
    );

    let mut none = rows(vec![row("child")]);
    apply_work_ahead(&mut none, &[], &no_names);
    assert_eq!(none.header, "1 of 1 lanes busy");
    assert_eq!(none.rows[0].work_ahead, None);
}

#[test]
fn the_header_shows_the_pipelining_counters_and_the_reasons_not_possible() {
    let mut counters = bongos_lanes_model::Counters::default();
    counters.possible = 3;
    counters.not_possible.insert("opt_out".to_string(), 2);
    counters.not_possible.insert("no_parent".to_string(), 1);
    let mut view = rows(vec![row("child")]);
    apply_pipeline_counters(&mut view, Some(&counters));
    assert_eq!(
        view.header,
        "1 of 1 lanes busy, pipelining: 3 possible, 3 not possible (no_parent 1, opt_out 2)"
    );

    let mut none = rows(vec![row("child")]);
    apply_pipeline_counters(&mut none, None);
    apply_pipeline_counters(&mut none, Some(&bongos_lanes_model::Counters::default()));
    assert_eq!(none.header, "1 of 1 lanes busy");
}

#[test]
fn a_hosted_row_shows_the_mark_its_claim_publishes_and_none_without_one() {
    let lane = LaneId::new("build", 2);
    let provenance = Provenance::Live;
    let now = Utc.with_ymd_and_hms(2030, 1, 1, 12, 0, 0).unwrap();
    let claim = |work_ahead| LaneClaim {
        task: TaskId::new("child"),
        work_ahead: false,
        runs_on: Some("github".into()),
        progress: Some(Progress {
            work_ahead,
            ..Progress::default()
        }),
    };
    let marked = claim(Some(fact(WorkAheadState::Active, false, None).mark));
    let unmarked = claim(None);
    let facts = |claim: &LaneClaim| {
        hosted_rows(
            &[HostedLaneFacts {
                lane: &lane,
                state: LaneState::Running,
                claim,
                run: None,
                started: None,
                provenance: &provenance,
            }],
            now,
            1_000,
        )
    };
    let with = facts(&marked);
    assert_eq!(
        with[0].work_ahead.as_ref().map(|n| n.marker.as_str()),
        Some("working ahead: child on parent, up to date")
    );
    assert!(
        with[0]
            .lane_text()
            .contains("working ahead: child on parent")
    );
    assert_eq!(facts(&unmarked)[0].work_ahead, None);
}
