//! Tests of the branch jobs the Runs view lists under a run.

use bongos_workflow_model::{Event, Failure, FailureReason, NodeKey};

use crate::present::runs_panel::{BranchStage, branch_jobs};

fn each(index: u32) -> NodeKey {
    NodeKey::new("each", 1).in_branch("split", index)
}

fn started(key: NodeKey) -> Event {
    Event::NodeStarted {
        key,
        try_number: 1,
        pid: 0,
        pid_start_time: 0,
    }
}

fn finished(key: NodeKey, failure: Option<Failure>) -> Event {
    Event::NodeFinished {
        key,
        try_number: 1,
        result: None,
        failure,
        cost_usd: 0.0,
        turns: None,
        elapsed_ms: 0,
        session_id: None,
        tokens: None,
        stop: Default::default(),
        confinement_refusals: Vec::new(),
    }
}

fn link(request: &str, key: &NodeKey) -> Option<String> {
    Some(format!(
        "https://example.test/{request}/{}",
        key.branch[0].1
    ))
}

#[test]
fn a_run_lists_a_lost_a_retried_a_failed_and_an_inside_branch() {
    let lost_failure = Failure::new(FailureReason::RunnerLost, Some(each(2)), "gone");
    let events = vec![
        Event::FanPlaced {
            fan: NodeKey::new("split", 1),
            request: "f1".to_string(),
            keys: vec![each(0), each(1), each(2), each(3)],
        },
        // Branch 0 was lost and runs again inside the run.
        Event::FanReturned {
            key: each(0),
            reason: "runner lost".to_string(),
            lost: true,
        },
        // Branch 1 came back done; branch 2 failed; branch 3 is still in its hosted job.
        finished(each(1), None),
        finished(each(2), Some(lost_failure)),
    ];
    let jobs = branch_jobs(&events, &link);
    let texts: Vec<String> = jobs.iter().map(|job| job.text()).collect();
    assert_eq!(
        texts,
        vec![
            "branch  each  0  lost, running again (runner lost)  https://example.test/f1/0",
            "branch  each  1  done  https://example.test/f1/1",
            "branch  each  2  failed (runner lost)  https://example.test/f1/2",
            "branch  each  3  running in a hosted job  https://example.test/f1/3",
        ]
    );

    let mut events = events;
    events.push(started(each(0)));
    let jobs = branch_jobs(&events, &|_, _| None);
    assert_eq!(jobs[0].stage, BranchStage::InsideTheRun);
    assert_eq!(jobs[0].text(), "branch  each  0  inside the run");
}

#[test]
fn a_branch_that_hit_the_job_time_limit_names_it() {
    let failure = Failure::new(FailureReason::JobTimeLimit, Some(each(0)), "");
    let events = vec![
        Event::FanPlaced {
            fan: NodeKey::new("split", 1),
            request: "f1".to_string(),
            keys: vec![each(0)],
        },
        finished(each(0), Some(failure)),
    ];
    let jobs = branch_jobs(&events, &|_, _| None);
    assert_eq!(
        jobs[0].text(),
        "branch  each  0  failed (job time limit reached)"
    );
}

#[test]
fn a_given_back_branch_reads_its_reason() {
    let events = vec![
        Event::FanPlaced {
            fan: NodeKey::new("split", 1),
            request: "f1".to_string(),
            keys: vec![each(0)],
        },
        Event::FanReturned {
            key: each(0),
            reason: "the job was cancelled".to_string(),
            lost: false,
        },
    ];
    let jobs = branch_jobs(&events, &|_, _| None);
    assert_eq!(
        jobs[0].text(),
        "branch  each  0  given back, running again (the job was cancelled)"
    );
}

fn row_with(
    branches: Vec<crate::present::runs_panel::BranchJob>,
) -> crate::present::runs_panel::RunRow {
    crate::present::runs_panel::RunRow {
        run: "r1".to_string(),
        task_id: "t1".to_string(),
        task: "task".to_string(),
        project: String::new(),
        workflow: "w".to_string(),
        todo: String::new(),
        status: crate::lifecycle::RunStatus::Running,
        nodes: Vec::new(),
        elapsed_ms: 0,
        cost_usd: 0.0,
        cap_reason: None,
        outcomes: Vec::new(),
        failure_class: None,
        refusal: None,
        env_wait: None,
        unattended: None,
        system: None,
        run_url: None,
        branches,
    }
}

#[test]
fn a_row_draws_its_branch_lines_with_the_links_the_lanes_published() {
    let events = vec![Event::FanPlaced {
        fan: NodeKey::new("split", 1),
        request: "f1".to_string(),
        keys: vec![each(0), each(1)],
    }];
    let row = row_with(branch_jobs(&events, &|_, _| None));
    assert_eq!(
        row.branch_lines(),
        vec![
            "branch  each  0  running in a hosted job",
            "branch  each  1  running in a hosted job",
        ]
    );
    let links = crate::present::runs_panel::HostedBranchLinks(
        [(
            ("f1".to_string(), 1),
            "https://example.test/jobs/1".to_string(),
        )]
        .into(),
    );
    let rows = links.apply(vec![row]);
    assert_eq!(
        rows[0].branch_lines(),
        vec![
            "branch  each  0  running in a hosted job",
            "branch  each  1  running in a hosted job  https://example.test/jobs/1",
        ]
    );
    assert!(row_with(Vec::new()).branch_lines().is_empty());
}

#[test]
fn a_lost_hosted_job_and_its_second_round_show_in_the_branch_lines() {
    let events = vec![Event::FanPlaced {
        fan: NodeKey::new("split", 1),
        request: "f1".to_string(),
        keys: vec![each(0), each(1), each(2)],
    }];
    let row = row_with(branch_jobs(&events, &|_, _| None));
    let retries = crate::present::runs_panel::HostedBranchRetries(
        [
            (("f1".to_string(), 0), None),
            (("f1".to_string(), 1), Some(2)),
        ]
        .into(),
    );
    let rows = retries.apply(vec![row]);
    assert_eq!(
        rows[0].branch_lines(),
        vec![
            "branch  each  0  lost, running again",
            "branch  each  1  lost, running again (round 2)",
            "branch  each  2  running in a hosted job",
        ]
    );
}
