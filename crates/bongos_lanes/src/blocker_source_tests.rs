//! The lane standing of a blocker, read from the lanes state.

use bongos_lanes_model::{LaneId, LaneState, OwnerState, TaskId, WaitReason};

use crate::blocker_source::standing_in;
use crate::test_support::lanes_state;
use crate::wait_text::WaitTextFormatters;

#[test]
fn a_blocker_with_a_job_shows_owner_and_run() {
    let standing = standing_in(
        &lanes_state(),
        &WaitTextFormatters::default(),
        "leaf",
        "feature",
    );
    assert_eq!(standing.owner_lane.as_deref(), Some("build-1"));
    assert_eq!(standing.owner_state.as_deref(), Some("active"));
    assert_eq!(standing.run.as_deref(), Some("run-lane"));
    assert_eq!(standing.picker_reason, None);
}

#[test]
fn a_blocker_with_no_job_shows_the_lane_wait() {
    let mut state = lanes_state();
    let lane = state.lanes.get_mut(&LaneId::new("build", 1)).unwrap();
    lane.job = None;
    lane.state = LaneState::Waiting;
    lane.reason = Some(WaitReason::Dependency {
        on: TaskId::new("other"),
        progress: String::new(),
    });
    let wait = WaitReason::Dependency {
        on: TaskId::new("other"),
        progress: String::new(),
    };
    let standing = standing_in(&state, &WaitTextFormatters::default(), "leaf", "feature");
    assert_eq!(standing.run, None);
    assert_eq!(standing.picker_reason, Some(wait.to_string()));
}

#[test]
fn a_blocker_of_a_halted_owner_shows_the_owner_state() {
    let mut state = lanes_state();
    let owner = state.owners.get_mut(&TaskId::new("feature")).unwrap();
    owner.state = OwnerState::Halted;
    owner.reason = Some("tests failed".to_string());
    state.lanes.get_mut(&LaneId::new("build", 1)).unwrap().job = None;
    let standing = standing_in(&state, &WaitTextFormatters::default(), "leaf", "feature");
    assert_eq!(
        standing.picker_reason.as_deref(),
        Some("owner halted: tests failed")
    );
}
