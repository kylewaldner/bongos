//! The adapter that reads a live run for the progress a hosted lane publishes: which run is
//! shown, what its record says, the bounds of an uncounted wait, and the tip of its branch.

use bongos_lanes_model::{ProgressLifecycle, ProgressWait};
use bongos_project_repo::{Git, Identity, MAIN_BRANCH};
use bongos_workflow_model::failure::FailureClass;
use bongos_workflow_model::record::{EnvWait, NodeKey, RunningNode, StartedBy, WaitAction};
use bongos_workflow_model::{FailureReason, RunState};
use futures::executor::block_on;
use tempfile::TempDir;

use crate::hosted_progress::{Candidate, RunFacts, WaitBounds, branch_tip, input_of, pick_run};

fn candidate(id: &str, started_by: StartedBy, parent: Option<&str>) -> Candidate {
    Candidate {
        id: id.to_string(),
        started_by,
        parent: parent.map(str::to_string),
    }
}

fn facts(started_by: StartedBy) -> RunFacts {
    RunFacts {
        started_by,
        created: "2026-01-02T03:04:05Z".to_string(),
        test_mode: false,
    }
}

#[test]
fn a_live_heal_run_of_the_job_is_shown_in_place_of_the_job() {
    let active = [
        candidate("other", StartedBy::Lane, None),
        candidate("job", StartedBy::Lane, None),
        candidate("heal", StartedBy::Healer, Some("job")),
    ];
    assert_eq!(
        pick_run("job", &active).map(|run| run.id.as_str()),
        Some("heal")
    );
    let heal = pick_run("job", &active).unwrap();
    assert_eq!(heal.started_by, StartedBy::Healer);
}

#[test]
fn the_job_itself_is_shown_without_a_heal_run_and_a_foreign_heal_run_is_not_taken() {
    let active = [
        candidate("job", StartedBy::Lane, None),
        candidate("heal-of-another", StartedBy::Healer, Some("another-job")),
        // Started by the healer but not a child of the job: no heal run of it.
        candidate("lost", StartedBy::Healer, None),
    ];
    assert_eq!(
        pick_run("job", &active).map(|run| run.id.as_str()),
        Some("job")
    );
    // A child of the job that the healer did not start is not a heal run.
    let by_tree = [
        candidate("job", StartedBy::Lane, None),
        candidate("child", StartedBy::TreeRun, Some("job")),
    ];
    assert_eq!(
        pick_run("job", &by_tree).map(|run| run.id.as_str()),
        Some("job")
    );
}

#[test]
fn no_live_run_of_the_job_shows_nothing() {
    let active = [candidate(
        "heal-of-another",
        StartedBy::Healer,
        Some("another-job"),
    )];
    assert_eq!(pick_run("job", &active), None);
    assert_eq!(pick_run("job", &[]), None);
}

#[test]
fn the_input_names_who_started_the_run() {
    let state = RunState::default();
    for (started_by, word) in [
        (StartedBy::Healer, "healer"),
        (StartedBy::Lane, "lane"),
        (StartedBy::Person, "person"),
    ] {
        let input = input_of(&facts(started_by), &state, None, WaitBounds::default());
        assert_eq!(input.started_by, word);
    }
}

#[test]
fn the_input_carries_the_start_the_test_mode_and_no_attempt_times_without_an_attempt() {
    let mut run = facts(StartedBy::Lane);
    run.test_mode = true;
    let input = input_of(&run, &RunState::default(), None, WaitBounds::default());
    assert_eq!(input.started_at, Some(1_767_323_045_000));
    assert!(input.test_mode);
    assert_eq!(input.progress_at, None);
    assert_eq!(input.last_event_at, None);
    assert!(!input.checked);
    assert_eq!(input.branch_tip, None);
}

fn waiting_state(reason: FailureReason) -> (RunState, NodeKey) {
    let key = NodeKey::new("work", 1);
    let mut state = RunState {
        created: true,
        ..RunState::default()
    };
    state.running.insert(
        key.clone(),
        RunningNode {
            try_number: 2,
            pid: 1,
            pid_start_time: 1,
        },
    );
    state.env_waits.insert(
        Some(key.clone()),
        EnvWait {
            reason,
            class: FailureClass::Environment,
            action: WaitAction::Wait,
            waits_for: String::new(),
            since: "2026-01-02T03:04:05Z".to_string(),
            next_check: None,
            reading: None,
        },
    );
    (state, key)
}

#[test]
fn an_uncounted_wait_carries_the_bound_of_its_setting() {
    let bounds = WaitBounds {
        cleanup_tries: Some(3),
        max_resumes: Some(12),
    };
    let (mut usage, key) = waiting_state(FailureReason::UsageLimit);
    usage.resumes.insert(key.clone(), 4);
    let input = input_of(&facts(StartedBy::Lane), &usage, None, bounds);
    let node = &input.nodes[0];
    assert_eq!(node.waiting, ProgressWait::Environment);
    assert_eq!(input.lifecycle, ProgressLifecycle::Running);
    let wait = node.uncounted_wait.as_ref().unwrap();
    assert_eq!((wait.count, wait.bound), (Some(4), Some(12)));

    let (mut disk, key) = waiting_state(FailureReason::DiskBelowFloor);
    disk.env_cleanups.insert(Some(key), 1);
    let input = input_of(&facts(StartedBy::Lane), &disk, None, bounds);
    let wait = input.nodes[0].uncounted_wait.as_ref().unwrap();
    assert_eq!((wait.count, wait.bound), (Some(1), Some(3)));

    // Settings that are not there leave the bound out.
    let input = input_of(&facts(StartedBy::Lane), &disk, None, WaitBounds::default());
    assert_eq!(input.nodes[0].uncounted_wait.as_ref().unwrap().bound, None);
}

#[test]
fn the_tip_of_a_run_branch_is_read_from_the_repository_and_none_when_it_cannot_be() {
    let root = TempDir::new().unwrap();
    let repository = root.path().join("repository");
    std::fs::create_dir_all(&repository).unwrap();
    std::fs::write(repository.join("file.txt"), "one").unwrap();
    let git = Git::locate().expect("git is installed").isolated();
    block_on(async {
        git.init_repo(&repository, MAIN_BRANCH).await.unwrap();
        git.commit_all(&repository, "create", &Identity::default())
            .await
            .unwrap();
        git.run(&repository, &["branch", "runs/job-1"])
            .await
            .unwrap();
    });
    let expected = block_on(git.run(&repository, &["rev-parse", "runs/job-1"]))
        .unwrap()
        .trim()
        .to_string();
    assert_eq!(
        block_on(branch_tip(&git, &repository, "runs/job-1")),
        Some(expected)
    );
    assert_eq!(
        block_on(branch_tip(&git, &repository, "runs/missing")),
        None
    );
    assert_eq!(
        block_on(branch_tip(
            &git,
            &root.path().join("no-repository"),
            "runs/job-1"
        )),
        None
    );
}
