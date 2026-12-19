use bongos_hosted_model::note::HostedRun;
use bongos_lanes::LaneId;
use bongos_lanes::remote_claims::TaskClaim;

use crate::graph_mark::worked_on;

#[test]
fn a_local_holder_marks_the_task() {
    let claim = TaskClaim {
        lane: Some(LaneId::new("build", 1)),
        ..TaskClaim::default()
    };
    let mark = worked_on(Some(&claim)).expect("marked");
    assert!(!mark.hosted);
    assert_eq!(mark.text(), "worked on by build-1");
}

#[test]
fn a_hosted_holder_marks_the_task_as_github() {
    let claim = TaskClaim {
        lane: Some(LaneId::new("build", 2)),
        run: Some(HostedRun {
            run_id: "42".to_string(),
            attempt: 1,
            url: "https://example.test/runs/42".to_string(),
        }),
        ..TaskClaim::default()
    };
    let mark = worked_on(Some(&claim)).expect("marked");
    assert!(mark.hosted);
    assert_eq!(mark.text(), "worked on by build-2 (github)");
}

#[test]
fn a_task_nobody_holds_has_no_mark() {
    assert_eq!(worked_on(None), None);
    assert_eq!(worked_on(Some(&TaskClaim::default())), None);
}
