//! Rerun, verify and wall time: a landed fix reruns the failed node (fakes of the engine and
//! the roll coordinator, the fake state store, an injected clock), verify ends or continues
//! healing, and a heal past its `timeout_minutes` is cancelled. The lane's two rows are written
//! in one transaction of a real state writer.

use std::sync::Arc;

use bongos_lanes_model::{JobRecord, LaneId, LaneRecord, LaneState, RunSubject, TaskId};
use bongos_project_repo::{LandingEvent, Location, StateApplyHooks, StateStore};
use bongos_supervision_model::bounds::DEFAULT_SAME_KEY_LIMIT;
use bongos_supervision_model::heal::{KeptCopy, Streak, kept_key, streak_key};
use bongos_supervision_model::roll::{LaneCommit, ROLL_NAMESPACE, RerunRow, lane_key, rerun_key};
use bongos_supervision_model::watchers::To;
use bongos_workflow_model::FailureClass;
use tempfile::TempDir;

use crate::core::heal_store::{HEAL_NAMESPACE, HealOp, HealStore, StateWriterHealStore, json_of};
use crate::core::rerun::{RerunCommit, RetryRefusal};
use crate::heal::heal_coordinator::Outcome;
use crate::heal::heal_coordinator_tests::{Fixture, NOW, alert, facts};
use crate::heal::heal_landing::HealEnd;
use crate::heal::heal_landing_tests::{CHANGE, KEY, event, healing, log_rows, requested, told};
use crate::heal::heal_rerun::RESTART_OFFER;
use crate::heal::heal_seams::RunFacts;

pub(crate) const LANDED: &str = "abc";
pub(crate) const LANE: &str = "build-1";
pub(crate) const OTHER_KEY: &str = "definition:node output invalid:check";

fn lane_id() -> LaneId {
    LaneId::new("build", 1)
}

/// The lanes' record of `build-1`, whose job is `run` on `commit`.
pub(crate) fn lane_record(run: &str, commit: &str) -> LaneRecord {
    let mut record = LaneRecord::new(&lane_id(), LaneState::Halted);
    record.job = Some(JobRecord {
        run_id: run.to_string(),
        subject: RunSubject::Task(TaskId::new("leaf")),
        workflow: "build".to_string(),
        started: "at the start".to_string(),
        definition_commit: Some(commit.to_string()),
        extension: None,
    });
    record
}

/// `r1` is the job of lane `build-1` (or hand-started, with `lane` `None`).
fn run_facts(lane: Option<&str>) -> RunFacts {
    RunFacts {
        failure_key: Some(KEY.into()),
        failure_class: Some(FailureClass::Definition),
        lane: lane.map(str::to_string),
        ..facts("build", "job1")
    }
}

/// A heal whose landing was requested, with `rerun` on and master at `LANDED`; `r1` is the job
/// of lane `build-1` (or hand-started), whose record says it runs on `c0`.
pub(crate) fn landing_with_rerun(lane: Option<&str>) -> (Fixture, String) {
    let (fixture, heal_id) = requested(false);
    *fixture.bounds.rerun.lock().unwrap() = true;
    *fixture.roll.master.lock().unwrap() = Some(LANDED.into());
    fixture.run("r1", run_facts(lane));
    fixture.store.put_lane(&lane_record("r1", "c0"));
    (fixture, heal_id)
}

pub(crate) fn landed(fixture: &Fixture) -> HealEnd {
    event(
        fixture,
        LandingEvent::Landed {
            commit: LANDED.into(),
        },
    )
}

pub(crate) fn roll_lane(fixture: &Fixture) -> Option<LaneCommit> {
    fixture
        .store
        .json(ROLL_NAMESPACE, &lane_key(LANE))
        .map(|json| LaneCommit::from_json(&json).unwrap())
}

pub(crate) fn job_commit(fixture: &Fixture) -> Option<String> {
    fixture.store.lane(LANE)?.job?.definition_commit
}

pub(crate) fn reruns(fixture: &Fixture) -> Vec<String> {
    told(fixture)
        .into_iter()
        .filter(|line| line.starts_with("retry_fresh_at"))
        .collect()
}

fn last_notice(fixture: &Fixture) -> String {
    let inbox = fixture.recorder.inbox.lock().unwrap();
    let last = inbox.last().expect("a notice");
    format!("{}\n{}", last.summary, last.body)
}

/// A heal of `r1` whose fix landed and whose rerun is going.
fn rerunning() -> (Fixture, String) {
    let (fixture, heal_id) = landing_with_rerun(Some(LANE));
    assert_eq!(
        landed(&fixture),
        HealEnd::Rerunning {
            commit: LANDED.into()
        }
    );
    (fixture, heal_id)
}

#[test]
fn heal_rerun_after_landing_reruns_the_node_fresh_and_the_lane_rows_carry_the_new_commit() {
    let (fixture, heal_id) = rerunning();

    assert_eq!(
        reruns(&fixture),
        [format!("retry_fresh_at r1 {KEY} {LANDED}")]
    );
    assert_eq!(
        *fixture.roll.asked.lock().unwrap(),
        [Some(LANE.to_string())]
    );
    assert_eq!(job_commit(&fixture).as_deref(), Some(LANDED));
    assert_eq!(
        roll_lane(&fixture),
        Some(LaneCommit {
            commit: LANDED.into(),
            run: "r1".into(),
            at: NOW,
        })
    );
    // The heal verifies the rerun: still in progress, with the landing counted on the streak.
    let active = fixture.coordinator.active_heal("build").unwrap().unwrap();
    assert_eq!(active.heal_id, heal_id);
    assert_eq!(active.rerun.as_ref().unwrap().commit, LANDED);
    assert_eq!(
        fixture
            .store
            .json(HEAL_NAMESPACE, &streak_key("job1"))
            .map(|json| Streak::from_json(&json).unwrap().count),
        Some(1)
    );
    assert!(log_rows(&fixture).is_empty(), "one log row, at the end");

    // The rerun succeeds: healed, and the streak is reset.
    assert_eq!(
        fixture.coordinator.run_succeeded("r1").unwrap(),
        Some(HealEnd::Healed {
            commit: LANDED.into()
        })
    );
    assert_eq!(fixture.coordinator.active_heal("build").unwrap(), None);
    assert_eq!(fixture.store.get(HEAL_NAMESPACE, &streak_key("job1")), None);
    let rows = log_rows(&fixture);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].outcome, "healed");
    assert_eq!(rows[0].commit.as_deref(), Some(LANDED));
    assert_eq!(rows[0].change_id.as_deref(), Some(CHANGE));
    assert_eq!(fixture.coordinator.run_succeeded("r1").unwrap(), None);
}

#[test]
fn heal_rerun_of_a_hand_started_run_takes_master_and_writes_no_lane_rows() {
    let (fixture, _) = landing_with_rerun(None);
    *fixture.roll.master.lock().unwrap() = Some("m2".into());

    assert_eq!(
        landed(&fixture),
        HealEnd::Rerunning {
            commit: "m2".into()
        }
    );
    assert_eq!(*fixture.roll.asked.lock().unwrap(), [None]);
    assert_eq!(reruns(&fixture), [format!("retry_fresh_at r1 {KEY} m2")]);
    assert_eq!(roll_lane(&fixture), None);
    assert_eq!(job_commit(&fixture).as_deref(), Some("c0"));
}

#[test]
fn heal_rerun_whose_new_graph_drops_a_completed_node_is_refused_and_a_restart_offered() {
    let (fixture, _) = landing_with_rerun(Some(LANE));
    let reason = "the new definition drops node 'plan', which this run completed; restart instead";
    *fixture.recorder.refuse_rerun.lock().unwrap() = Some(RetryRefusal {
        reason: reason.into(),
        restart: true,
    });

    let end = landed(&fixture);
    let HealEnd::Escalated { why, change_id } = end else {
        panic!("{end:?}");
    };
    assert!(why.contains(reason), "{why}");
    assert_eq!(change_id.as_deref(), Some(CHANGE));
    assert_eq!(fixture.coordinator.active_heal("build").unwrap(), None);
    let notice = last_notice(&fixture);
    assert!(notice.contains(reason), "{notice}");
    assert!(notice.contains(RESTART_OFFER), "{notice}");
    assert!(notice.contains("workflow: restart"), "{notice}");
    // The lane records nothing new.
    assert_eq!(job_commit(&fixture).as_deref(), Some("c0"));
    assert_eq!(roll_lane(&fixture), None);
    let rows = log_rows(&fixture);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].outcome, why);
}

#[test]
fn heal_same_key_after_the_fix_ends_healing_at_the_default_limit() {
    let (fixture, heal_id) = landing_with_rerun(Some(LANE));
    *fixture.bounds.same_key_limit.lock().unwrap() = DEFAULT_SAME_KEY_LIMIT;
    landed(&fixture);

    let outcome = fixture.offer(&alert(2, "halt", KEY, "r1", To::Healer));
    let Outcome::Refused { reason } = outcome else {
        panic!("{outcome:?}");
    };
    assert!(reason.contains("came back after a fix"), "{reason}");
    assert_eq!(fixture.coordinator.active_heal("build").unwrap(), None);
    assert_eq!(fixture.would_heal.entries().len(), 1, "no second heal");
    // The heal's row says how verify ended; the person gets it with the reason.
    let rows = log_rows(&fixture);
    let ended = rows
        .iter()
        .find(|row| row.outcome.contains("the rerun failed with the same key"))
        .expect("the heal's row");
    assert_eq!(ended.commit.as_deref(), Some(LANDED));
    let notice = last_notice(&fixture);
    assert!(notice.contains("came back after a fix"), "{notice}");
    assert!(notice.contains(&ended.text()), "{notice}");
    assert!(rows.iter().any(|row| row.action.starts_with("person:")));
    // Healing ended for the run: its later alerts are only shown.
    assert!(!fixture.coordinator.healing_on("r1"));
    assert_eq!(
        fixture.offer(&alert(3, "halt", KEY, "r1", To::Healer)),
        Outcome::Ignored
    );
    let _ = heal_id;
}

#[test]
fn heal_rerun_failing_with_another_key_is_a_new_trigger() {
    let (fixture, heal_id) = rerunning();

    let outcome = fixture.offer(&alert(2, "halt", OTHER_KEY, "r1", To::Healer));
    let Outcome::Started { heal_id: next } = outcome else {
        panic!("{outcome:?}");
    };
    assert_ne!(next, heal_id);
    let active = fixture.coordinator.active_heal("build").unwrap().unwrap();
    assert_eq!(active.key, OTHER_KEY);
    assert_eq!(active.rerun, None);
    // Another key resets the streak.
    assert_eq!(
        fixture
            .store
            .json(HEAL_NAMESPACE, &streak_key("job1"))
            .map(|json| Streak::from_json(&json).unwrap()),
        Some(Streak {
            key: OTHER_KEY.into(),
            count: 0
        })
    );
    assert!(
        log_rows(&fixture)
            .iter()
            .any(|row| row.outcome.contains("another key"))
    );
}

#[test]
fn heal_verify_ends_when_its_rerun_fails_after_healing_was_turned_off_for_the_run() {
    let (fixture, heal_id) = rerunning();
    fixture.run("r2", facts("build", "job2"));
    assert_eq!(
        fixture.offer(&alert(2, "halt", "task:z", "r2", To::Healer)),
        Outcome::Queued
    );
    assert!(!fixture.coordinator.toggle_run("r1").unwrap());

    let outcome = fixture.offer(&alert(3, "halt", OTHER_KEY, "r1", To::Healer));

    assert_eq!(outcome, Outcome::Ignored);
    assert!(
        log_rows(&fixture)
            .iter()
            .any(|row| row.outcome.contains("another key"))
    );
    // The heal ended and the queue moved on to the other run.
    let active = fixture.coordinator.active_heal("build").unwrap().unwrap();
    assert_ne!(active.heal_id, heal_id);
    assert_eq!(active.run, "r2");
}

#[test]
fn heal_verify_ends_when_its_rerun_fails_while_healing_is_paused() {
    let (fixture, _) = rerunning();
    fixture.coordinator.pause().unwrap();

    fixture.offer(&alert(2, "halt", KEY, "r1", To::Healer));

    assert_eq!(fixture.coordinator.active_heal("build").unwrap(), None);
    assert!(
        log_rows(&fixture)
            .iter()
            .any(|row| row.outcome.contains("the rerun failed with the same key"))
    );
}

#[test]
fn heal_past_timeout_minutes_is_cancelled_its_working_copy_kept_and_its_alerts_unmuted() {
    let (fixture, heal_id) = healing();
    *fixture.bounds.timeout_minutes.lock().unwrap() = 30;
    *fixture.landing.going.lock().unwrap() = Some("heal-run-9".into());
    assert_eq!(
        fixture.offer(&alert(2, "halt", KEY, "r1", To::Healer)),
        Outcome::Muted {
            heal_id: heal_id.clone()
        }
    );
    fixture.run("r2", run_facts(None));
    assert_eq!(
        fixture.offer(&alert(3, "halt", OTHER_KEY, "r2", To::Healer)),
        Outcome::Queued
    );
    let deadline = NOW + 30 * 60_000;
    assert_eq!(fixture.coordinator.next_deadline().unwrap(), Some(deadline));

    *fixture.now.lock().unwrap() = deadline - 1;
    assert!(fixture.coordinator.wall_time_pass().unwrap().is_empty());

    *fixture.now.lock().unwrap() = deadline;
    assert_eq!(
        fixture.coordinator.wall_time_pass().unwrap(),
        [(
            heal_id.clone(),
            HealEnd::TimedOut {
                working_copy: heal_id.clone()
            }
        )]
    );
    let told = told(&fixture);
    assert!(
        told.iter()
            .any(|line| line.starts_with("cancel heal-run-9") && line.contains("30 minutes")),
        "{told:?}"
    );
    assert!(
        !told.iter().any(|line| line.starts_with("abandon")),
        "the working copy is kept: {told:?}"
    );
    let kept = fixture
        .store
        .json(HEAL_NAMESPACE, &kept_key(&heal_id))
        .map(|json| KeptCopy::from_json(&json).unwrap())
        .expect("the kept copy is listed");
    assert_eq!(kept.working_copy, heal_id);
    assert_eq!(kept.run, "r1");
    assert_eq!(
        fixture.store.alert(2).state,
        bongos_supervision_model::router::AlertState::Shown
    );
    let notice = last_notice(&fixture);
    assert!(notice.contains("timed out after 30 minutes"), "{notice}");
    assert!(notice.contains("kept"), "{notice}");
    // The heal ended: the queued item of the workflow runs now.
    let next = fixture.coordinator.active_heal("build").unwrap().unwrap();
    assert_eq!(next.run, "r2");
    assert!(
        log_rows(&fixture)
            .iter()
            .any(|row| row.outcome.starts_with("timed out"))
    );
}

#[test]
fn heal_awaiting_rollout_ends_releases_the_queue_and_leaves_its_rerun_row() {
    let (fixture, heal_id) = landing_with_rerun(Some(LANE));
    *fixture.roll.answer.lock().unwrap() = Some(RerunCommit::Wait(
        "a stop-first change waits for the owner".into(),
    ));
    fixture.run("r2", run_facts(None));
    assert_eq!(
        fixture.offer(&alert(3, "halt", OTHER_KEY, "r2", To::Healer)),
        Outcome::Queued
    );

    assert_eq!(
        landed(&fixture),
        HealEnd::AwaitingRollout {
            commit: LANDED.into()
        }
    );
    assert!(reruns(&fixture).is_empty());
    assert_eq!(
        fixture
            .store
            .json(ROLL_NAMESPACE, &rerun_key("r1"))
            .map(|json| RerunRow::from_json(&json).unwrap()),
        Some(RerunRow {
            run: "r1".into(),
            key: KEY.into(),
            heal_id: heal_id.clone(),
            commit: LANDED.into(),
        })
    );
    assert_eq!(job_commit(&fixture).as_deref(), Some("c0"));
    // The workflow's queue moved: r2's heal runs, and the ended heal has no timer left.
    let next = fixture.coordinator.active_heal("build").unwrap().unwrap();
    assert_eq!(next.run, "r2");
    assert_ne!(next.heal_id, heal_id);
    *fixture.now.lock().unwrap() = NOW + 24 * 60 * 60_000;
    let ends = fixture.coordinator.wall_time_pass().unwrap();
    assert!(ends.iter().all(|(id, _)| *id != heal_id), "{ends:?}");
    let rows = log_rows(&fixture);
    assert!(
        rows.iter()
            .any(|row| row.outcome.starts_with("awaiting rollout")
                && row.commit.as_deref() == Some(LANDED))
    );
}

#[test]
fn heal_awaiting_rollout_when_the_lanes_commit_lacks_the_fix() {
    let (fixture, _) = landing_with_rerun(Some(LANE));
    *fixture.roll.answer.lock().unwrap() = Some(RerunCommit::Use("older".into()));
    *fixture.roll.includes.lock().unwrap() = Some(false);

    assert_eq!(
        landed(&fixture),
        HealEnd::AwaitingRollout {
            commit: LANDED.into()
        }
    );
    assert!(reruns(&fixture).is_empty());
    assert!(
        fixture
            .store
            .json(ROLL_NAMESPACE, &rerun_key("r1"))
            .is_some()
    );
    assert_eq!(fixture.coordinator.active_heal("build").unwrap(), None);
}

#[test]
fn heal_with_rerun_off_reruns_nothing_after_landing() {
    let (fixture, _) = landing_with_rerun(Some(LANE));
    *fixture.bounds.rerun.lock().unwrap() = false;

    assert_eq!(
        landed(&fixture),
        HealEnd::Landed {
            commit: LANDED.into()
        }
    );
    assert!(reruns(&fixture).is_empty());
    assert!(fixture.roll.asked.lock().unwrap().is_empty());
    assert_eq!(roll_lane(&fixture), None);
    assert_eq!(job_commit(&fixture).as_deref(), Some("c0"));
    assert_eq!(fixture.coordinator.active_heal("build").unwrap(), None);
    assert_eq!(log_rows(&fixture)[0].outcome, "landed");
}

#[test]
fn heal_rerun_when_the_lanes_job_is_another_run_writes_neither_lane_row() {
    let (fixture, _) = landing_with_rerun(Some(LANE));
    fixture.store.put_lane(&lane_record("r-other", "c0"));

    assert_eq!(
        landed(&fixture),
        HealEnd::Rerunning {
            commit: LANDED.into()
        }
    );
    assert_eq!(job_commit(&fixture).as_deref(), Some("c0"));
    assert_eq!(roll_lane(&fixture), None);
    let active = fixture.coordinator.active_heal("build").unwrap().unwrap();
    assert!(active.rerun.is_some());
    let decisions = active.landing.unwrap().decisions;
    assert!(
        decisions
            .iter()
            .any(|decision| decision.contains("records no new commit")
                && decision.contains("r-other")),
        "{decisions:?}"
    );
    assert!(last_notice(&fixture).contains("r-other"));
}

/// A state writer over a project folder in `root`.
fn writer(root: &TempDir) -> Arc<bongos_project_repo::StateWriter> {
    let folder = root.path().join("project");
    let state = folder.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let location = Location {
        id: "project-1".to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state,
        folder,
        remote: None,
        converted_from: None,
    };
    Arc::new(StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap())
}

fn lane_ops(run: &str, commit: &str) -> Vec<HealOp> {
    vec![
        HealOp::put_roll(
            lane_key(LANE),
            LaneCommit {
                commit: commit.into(),
                run: run.into(),
                at: NOW,
            }
            .to_json(),
        ),
        HealOp::SetJobCommit {
            lane: LANE.into(),
            run: run.into(),
            commit: commit.into(),
        },
    ]
}

#[test]
fn heal_lane_row_and_roll_lane_row_are_written_in_one_writer_transaction() {
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    writer
        .transact(|tx| bongos_lanes::put_lane(tx, &lane_record("r1", "c0")))
        .unwrap();
    let store = StateWriterHealStore(writer.clone());
    let read = |store: &StateWriterHealStore| {
        let roll = store
            .scan(ROLL_NAMESPACE, &lane_key(LANE))
            .unwrap()
            .first()
            .and_then(|(_, value)| json_of(value).map(str::to_string))
            .map(|json| LaneCommit::from_json(&json).unwrap().commit);
        let lane = writer
            .read(|read| bongos_lanes::read_state(read))
            .unwrap()
            .lanes[&lane_id()]
            .job
            .clone()
            .unwrap()
            .definition_commit;
        (roll, lane)
    };

    store.commit(&lane_ops("r1", "c1")).unwrap();
    assert_eq!(read(&store), (Some("c1".into()), Some("c1".into())));

    // The lane's job is another run: the lanes' record refuses, and the roll row of the same
    // transaction is not written either.
    let error = store.commit(&lane_ops("r-other", "c2")).unwrap_err();
    assert!(error.to_string().contains("r-other"), "{error}");
    assert_eq!(read(&store), (Some("c1".into()), Some("c1".into())));
}
