use crate::work_ahead::{DEFAULT_REMOTE_POLL_SECONDS, DEFAULT_SAFE_POINT_WAIT_SECONDS};
use crate::{
    Counters, LaneId, PendingMerge, TaskId, ValidationContext, WaitReason, WorkAheadLine,
    WorkAheadReason, WorkAheadRecord, WorkAheadState, lane_table_warnings_in, parse,
    validate_lane_table,
};

const ALL_REASONS: [WorkAheadReason; 9] = [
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

fn diagnostics(text: &str) -> Vec<(usize, String)> {
    let table = parse(text).expect("parses");
    validate_lane_table(&table, &ValidationContext::default())
        .into_iter()
        .map(|diagnostic| (diagnostic.line, diagnostic.message))
        .collect()
}

#[test]
fn pipeline_table_parses_with_all_keys() {
    let table = parse(
        "schema = 1\n\n[pipeline]\nenabled = true\nsafe_point_wait_seconds = 30\nremote_poll_seconds = 15\n",
    )
    .unwrap();
    assert_eq!(table.pipeline.line, Some(3));
    assert!(table.pipeline.enabled);
    assert_eq!(table.pipeline.safe_point_wait_seconds, 30);
    assert_eq!(table.pipeline.remote_poll_seconds, 15);
    assert!(table.diagnostics.is_empty());
}

#[test]
fn absent_pipeline_table_is_off_with_defaults() {
    let table = parse("schema = 1\n").unwrap();
    assert!(!table.pipeline.enabled);
    assert!(!table.pipeline.is_present());
    assert_eq!(
        table.pipeline.safe_point_wait_seconds,
        DEFAULT_SAFE_POINT_WAIT_SECONDS
    );
    assert_eq!(
        table.pipeline.remote_poll_seconds,
        DEFAULT_REMOTE_POLL_SECONDS
    );
}

#[test]
fn empty_pipeline_table_is_off() {
    let table = parse("schema = 1\n[pipeline]\n").unwrap();
    assert!(table.pipeline.is_present());
    assert!(!table.pipeline.enabled);
}

#[test]
fn unknown_pipeline_key_names_its_line() {
    let found = diagnostics("schema = 1\n[pipeline]\nenabled = true\nspeed = 3\n");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, 4);
    assert!(found[0].1.contains("speed"), "{found:?}");
}

#[test]
fn wrongly_typed_pipeline_keys_name_their_line() {
    let found = diagnostics(
        "schema = 1\n[pipeline]\nenabled = \"yes\"\nsafe_point_wait_seconds = \"soon\"\nremote_poll_seconds = 0\n",
    );
    let lines: Vec<usize> = found.iter().map(|(line, _)| *line).collect();
    assert_eq!(lines, vec![3, 4, 5], "{found:?}");
    assert!(found[0].1.contains("pipeline.enabled"));
    assert!(found[1].1.contains("safe_point_wait_seconds"));
    assert!(found[2].1.contains("remote_poll_seconds"));
}

#[test]
fn ignored_note_appears_only_with_the_table_and_the_setting_off() {
    let with = parse("schema = 1\n\n[pipeline]\nenabled = true\n").unwrap();
    let without = parse("schema = 1\n").unwrap();
    let off = ValidationContext::default();
    let on = ValidationContext {
        pipelining: true,
        ..ValidationContext::default()
    };
    assert!(!off.pipelining);
    let notes = lane_table_warnings_in(&with, &off);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert_eq!(notes[0].line, 3);
    assert!(notes[0].message.contains("lanes.pipelining"));
    assert!(lane_table_warnings_in(&with, &on).is_empty());
    assert!(lane_table_warnings_in(&without, &off).is_empty());
    assert!(validate_lane_table(&with, &off).is_empty());
}

#[test]
fn work_ahead_record_round_trips() {
    let record = WorkAheadRecord {
        child: TaskId::new("0194"),
        parent: TaskId::new("0193"),
        edge: "dependency".to_string(),
        state: WorkAheadState::ParentChanged,
        lane: Some(LaneId::new("build", 2)),
        run_id: Some("run-1".to_string()),
        pending_merge: Some(PendingMerge {
            parent_sha: "abc123".to_string(),
            started_at: "stamp-1".to_string(),
        }),
    };
    let json = serde_json::to_string(&record).unwrap();
    assert_eq!(
        serde_json::from_str::<WorkAheadRecord>(&json).unwrap(),
        record
    );

    let bare = WorkAheadRecord {
        lane: None,
        run_id: None,
        pending_merge: None,
        state: WorkAheadState::Active,
        ..record
    };
    let json = serde_json::to_string(&bare).unwrap();
    assert!(!json.contains("pending_merge"));
    assert_eq!(
        serde_json::from_str::<WorkAheadRecord>(&json).unwrap(),
        bare
    );
}

#[test]
fn line_and_counters_round_trip() {
    let lines = [
        WorkAheadLine::taken(TaskId::new("a")),
        WorkAheadLine::refused(TaskId::new("b"), WorkAheadReason::Area),
    ];
    for line in lines {
        let json = serde_json::to_string(&line).unwrap();
        assert_eq!(serde_json::from_str::<WorkAheadLine>(&json).unwrap(), line);
    }
    let counters = Counters {
        taken: 2,
        ..Counters::default()
    };
    let json = serde_json::to_string(&counters).unwrap();
    assert_eq!(serde_json::from_str::<Counters>(&json).unwrap(), counters);
}

#[test]
fn every_work_ahead_reason_has_wait_text() {
    for reason in ALL_REASONS {
        assert!(!reason.to_string().is_empty(), "{reason:?}");
        let wait = WaitReason::WorkAhead(reason);
        assert!(wait.to_string().contains(&reason.to_string()));
        let json = serde_json::to_string(&wait).unwrap();
        assert_eq!(serde_json::from_str::<WaitReason>(&json).unwrap(), wait);
    }
}

#[test]
fn new_wait_reasons_have_wait_text() {
    let reasons = [
        WaitReason::WorkedAheadBy {
            child: TaskId::new("0194"),
        },
        WaitReason::WaitsForParent {
            parent: TaskId::new("0193"),
        },
        WaitReason::ParentChanged {
            parent: TaskId::new("0193"),
        },
    ];
    for reason in reasons {
        let text = reason.to_string();
        assert!(text.contains("019"), "{text}");
        let json = serde_json::to_string(&reason).unwrap();
        assert_eq!(serde_json::from_str::<WaitReason>(&json).unwrap(), reason);
    }
}
