use bongos_lanes_model::{RunSubject, TaskId};
use bongos_work_engine::worktrees_engine::StartRefused;
use bongos_workflow_model::FailureReason;

use crate::dispatch_job::{
    RUNNER_START_TRIES, RunnerStart, RunnerTaskStarts, runner_task_to_start,
    transient_start_refusal,
};

fn refused(message: &str, reason: Option<FailureReason>) -> StartRefused {
    StartRefused {
        message: message.to_string(),
        reason,
    }
}

#[test]
fn only_an_engine_with_a_runner_label_starts_a_tasks_worktree_itself() {
    let task = RunSubject::Task(TaskId::new("t1"));
    let other = RunSubject::Other("a chore".to_string());

    assert_eq!(
        runner_task_to_start(Some("hosted-linux"), &task),
        Some(&TaskId::new("t1"))
    );
    // No runner label: a person starts the task, the lane does nothing.
    assert_eq!(runner_task_to_start(None, &task), None);
    // A job of no task has no task to start, label or not.
    assert_eq!(runner_task_to_start(Some("hosted-linux"), &other), None);
    assert_eq!(runner_task_to_start(None, &other), None);
}

#[test]
fn a_task_started_on_a_runner_is_started_once_per_process() {
    let mut starts = RunnerTaskStarts::default();

    assert_eq!(starts.begin("t1"), RunnerStart::Begin);
    // While it runs, the lane waits for it rather than starting it again.
    assert_eq!(starts.begin("t1"), RunnerStart::Starting);
    // Another task starts on its own.
    assert_eq!(starts.begin("t2"), RunnerStart::Begin);

    assert!(!starts.finish("t1", None), "a success is not tried again");
    assert_eq!(starts.begin("t1"), RunnerStart::Done);
    assert_eq!(starts.begin("t1"), RunnerStart::Done);
    assert_eq!(starts.begin("t2"), RunnerStart::Starting);
}

#[test]
fn a_start_refused_for_now_is_tried_again_and_one_refused_for_good_is_not() {
    let mut starts = RunnerTaskStarts::default();

    // The Work tree still loading: tried again.
    assert_eq!(starts.begin("t1"), RunnerStart::Begin);
    let loading = refused(
        "The Work tree is still loading; try again in a moment",
        None,
    );
    assert!(starts.finish("t1", Some(&loading)));
    assert_eq!(starts.begin("t1"), RunnerStart::Begin);

    // A fetch that failed (an environment reason of the branch sync): tried again.
    let fetch = refused(
        "fetching origin failed",
        Some(FailureReason::RemoteUnreachable),
    );
    assert!(starts.finish("t1", Some(&fetch)));
    assert_eq!(starts.begin("t1"), RunnerStart::Begin);

    // Then it starts: never again in this process.
    assert!(!starts.finish("t1", None));
    assert_eq!(starts.begin("t1"), RunnerStart::Done);

    // A refusal a retry does not fix (a babysit task, diverged branches) is not tried again.
    for (id, refusal) in [
        ("t2", refused("t2 is a babysit task", None)),
        (
            "t3",
            refused("the branches diverged", Some(FailureReason::PushRejected)),
        ),
    ] {
        assert!(!transient_start_refusal(&refusal), "{refusal}");
        assert_eq!(starts.begin(id), RunnerStart::Begin);
        assert!(!starts.finish(id, Some(&refusal)));
        assert_eq!(starts.begin(id), RunnerStart::Done);
    }
}

#[test]
fn a_start_refused_for_good_keeps_its_refusal_and_a_success_keeps_none() {
    let mut starts = RunnerTaskStarts::default();
    let missing = refused(
        "origin of invoicing has no group branch g1",
        Some(FailureReason::GroupBranchMissing),
    );

    assert_eq!(starts.refusal("t1"), None, "nothing was tried yet");
    assert_eq!(starts.begin("t1"), RunnerStart::Begin);
    assert!(!starts.finish("t1", Some(&missing)));
    assert_eq!(starts.begin("t1"), RunnerStart::Done);
    assert_eq!(starts.refusal("t1"), Some(missing.to_string().as_str()));

    assert_eq!(starts.begin("t2"), RunnerStart::Begin);
    assert!(!starts.finish("t2", None));
    assert_eq!(
        starts.refusal("t2"),
        None,
        "a task that started has no refusal"
    );
}

#[test]
fn a_start_refused_for_now_too_often_is_refused_for_good() {
    let mut starts = RunnerTaskStarts::default();
    let fetch = refused(
        "fetching origin failed",
        Some(FailureReason::RemoteUnreachable),
    );

    for _ in 1..RUNNER_START_TRIES {
        assert_eq!(starts.begin("t1"), RunnerStart::Begin);
        assert!(starts.finish("t1", Some(&fetch)), "tried again");
        assert_eq!(starts.refusal("t1"), None);
    }
    assert_eq!(starts.begin("t1"), RunnerStart::Begin);
    assert!(
        !starts.finish("t1", Some(&fetch)),
        "the last try is not tried again"
    );
    assert_eq!(starts.begin("t1"), RunnerStart::Done);
    assert_eq!(starts.refusal("t1"), Some(fetch.to_string().as_str()));

    // Another task's tries are its own.
    assert_eq!(starts.begin("t2"), RunnerStart::Begin);
    assert!(starts.finish("t2", Some(&fetch)));
}
