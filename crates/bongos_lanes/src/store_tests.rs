//! Tests of the lanes store's `set_job_commit`: the definition commit of a lane's job is set in
//! the caller's transaction, and refused for another run's job.

use bongos_lanes_model::{LaneId, LaneState};
use tempfile::TempDir;

use crate::store::{read_state, set_job_commit, write_state};
use crate::test_support::{lanes_state, writer};

fn build_1() -> LaneId {
    LaneId::new("build", 1)
}

fn job_commit(writer: &bongos_project_repo::StateWriter, lane: &LaneId) -> Option<String> {
    writer
        .read(|read| read_state(read))
        .unwrap()
        .lanes
        .get(lane)
        .and_then(|lane| lane.job.clone())
        .and_then(|job| job.definition_commit)
}

#[test]
fn set_job_commit_records_the_new_commit_on_the_lanes_job() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    writer
        .transact(|tx| write_state(tx, &lanes_state()))
        .unwrap();
    assert_eq!(job_commit(&writer, &build_1()).as_deref(), Some("c1"));

    writer
        .transact(|tx| set_job_commit(tx, &build_1(), "run-lane", "c2"))
        .unwrap();

    assert_eq!(job_commit(&writer, &build_1()).as_deref(), Some("c2"));
    let state = writer.read(|read| read_state(read)).unwrap();
    let lane = &state.lanes[&build_1()];
    assert_eq!(lane.state, LaneState::Running);
    assert_eq!(lane.jobs_done, 2);
    assert_eq!(lane.job.as_ref().unwrap().run_id, "run-lane");
}

#[test]
fn set_job_commit_refuses_another_runs_job_and_a_lane_with_no_job() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    writer
        .transact(|tx| write_state(tx, &lanes_state()))
        .unwrap();

    let error = writer
        .transact(|tx| set_job_commit(tx, &build_1(), "another-run", "c2"))
        .unwrap_err();
    let text = format!("{error:#}");
    assert!(
        text.contains("run-lane") && text.contains("another-run"),
        "{text}"
    );
    assert_eq!(job_commit(&writer, &build_1()).as_deref(), Some("c1"));

    // `docs-1` is idle: it runs no job.
    let docs = LaneId::new("docs", 1);
    let error = writer
        .transact(|tx| set_job_commit(tx, &docs, "run-lane", "c2"))
        .unwrap_err();
    assert!(format!("{error:#}").contains("no job"), "{error:#}");

    // A lane with no record at all.
    let error = writer
        .transact(|tx| set_job_commit(tx, &LaneId::new("build", 9), "run-lane", "c2"))
        .unwrap_err();
    assert!(format!("{error:#}").contains("no record"), "{error:#}");
}
