use bongos_wait_graph_model::{ChainEnd, EdgeKind, ItemRef, Target, WaitArrival, classify};
use bongos_workflow_model::CannotArrive;

use crate::wait_graph_runs::{PrereqInput, RunWaits, facts_of};

fn run_with(prereqs: Vec<PrereqInput>, gates: Vec<&str>) -> RunWaits {
    RunWaits {
        run: "r1".into(),
        label: "run r1".into(),
        gates: gates.into_iter().map(String::from).collect(),
        prereqs,
        ..RunWaits::default()
    }
}

fn prereq(target: &str, known: bool, cannot: Option<CannotArrive>) -> PrereqInput {
    PrereqInput {
        target: target.into(),
        known,
        cannot,
    }
}

#[test]
fn a_run_at_a_gate_is_a_person_terminal() {
    let facts = facts_of(&[run_with(Vec::new(), vec!["review"])]);
    assert_eq!(facts.edges.len(), 1);
    assert_eq!(facts.edges[0].kind, EdgeKind::Gate);
    assert_eq!(
        facts.edges[0].to,
        Target::Person {
            what: "waits at gate review".into()
        }
    );
    let snapshot = classify(&facts, 0, None);
    let verdict = snapshot.get(&ItemRef::Run("r1".into())).expect("verdict");
    assert!(matches!(
        &verdict.arrival,
        WaitArrival::NeedsYou { what, .. } if what == "waits at gate review"
    ));
    assert_eq!(verdict.chain.end, ChainEnd::Person);
}

#[test]
fn a_prerequisite_wait_points_at_its_target_task() {
    let facts = facts_of(&[run_with(vec![prereq("t9", true, None)], vec![])]);
    assert_eq!(facts.edges.len(), 1);
    assert_eq!(facts.edges[0].from, ItemRef::Run("r1".into()));
    assert_eq!(facts.edges[0].to, Target::Item(ItemRef::Task("t9".into())));
    assert_eq!(facts.edges[0].kind, EdgeKind::Prerequisite);
}

#[test]
fn an_unknown_target_is_never() {
    let facts = facts_of(&[run_with(vec![prereq("ghost", false, None)], vec![])]);
    assert!(matches!(facts.edges[0].to, Target::Never { .. }));
    assert_eq!(facts.edges[0].kind, EdgeKind::Prerequisite);
}

#[test]
fn a_latched_other_verdict_is_the_plain_prerequisite_edge() {
    let other = CannotArrive::Other {
        text: "the graph said so".into(),
    };
    let facts = facts_of(&[run_with(vec![prereq("t9", true, Some(other))], vec![])]);
    assert_eq!(facts.edges.len(), 1);
    assert_eq!(facts.edges[0].to, Target::Item(ItemRef::Task("t9".into())));
}

#[test]
fn a_closed_cannot_arrive_variant_is_never() {
    let facts = facts_of(&[run_with(
        vec![prereq("t9", true, Some(CannotArrive::OwnTask))],
        vec![],
    )]);
    assert!(matches!(facts.edges[0].to, Target::Never { .. }));
}

#[test]
fn a_run_with_a_pending_request_points_at_the_pool_request() {
    let host = bongos_pools_model::HostRef { pid: 7, start: 9 };
    let id = bongos_pools_model::RequestId(3);
    let mut waits = run_with(Vec::new(), Vec::new());
    waits.pool_requests = vec![(host, id)];
    let facts = facts_of(&[waits]);
    assert_eq!(facts.edges.len(), 1);
    assert_eq!(facts.edges[0].kind, EdgeKind::Pool);
    assert_eq!(facts.edges[0].from, ItemRef::Run("r1".into()));
    assert_eq!(
        facts.edges[0].to,
        Target::Item(ItemRef::PoolRequest { host, id })
    );
}
