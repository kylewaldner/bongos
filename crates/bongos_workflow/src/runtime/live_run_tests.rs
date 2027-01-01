use bongos_workflow_model::hold_reference::{self, alpha, beta, fixture_states, states};
use bongos_workflow_model::parse;
use bongos_workflow_model::record_fixtures::key;

use super::*;
use crate::admission::NodeWait;
use crate::runtime_tests::SINGLE;

/// A run with nothing in flight whose pool waits are `forced` (each a forced wait) and `unforced`.
/// Its log is an anonymous temporary file, removed when the run drops; [`LiveRun::held`] never
/// writes to it.
fn bare_run(forced: &[NodeKey], unforced: &[NodeKey]) -> LiveRun {
    let wait = |forced: bool| PoolWait {
        wait: NodeWait {
            text: "waiting for pool gpu".to_string(),
        },
        forced,
    };
    let pool_waiting = forced
        .iter()
        .map(|key| (key.clone(), wait(true)))
        .chain(unforced.iter().map(|key| (key.clone(), wait(false))))
        .collect();
    LiveRun {
        id: "01890a5d-ac96-774b-bcce-b30200000001".to_string(),
        definition: parse(SINGLE).unwrap(),
        log: tempfile::tempfile().unwrap(),
        events: Vec::new(),
        status: Status::Held,
        in_flight: BTreeSet::new(),
        builtins: BTreeMap::new(),
        binding: None,
        loop_bound: 5,
        started_by: StartedBy::Person,
        landing: BTreeMap::new(),
        pool_waiting,
        reported: BTreeSet::new(),
        gate_waits: BTreeMap::new(),
        unattended: None,
        process_pending: None,
        process_running: None,
        process_stops: 0,
        test_mode: None,
        scripts: BTreeMap::new(),
    }
}

#[test]
fn an_empty_run_state_is_not_held() {
    let state = RunState::default();
    assert!(!LiveRun::is_held(&state));
    assert!(!LiveRun::held_on_ask_only(&state));
    assert!(!bare_run(&[], &[]).held(&state));
    assert!(!bare_run(&[alpha(), beta()], &[]).held(&state));
}

#[test]
fn is_held_and_held_on_ask_only_agree_with_the_frozen_copies() {
    for state in states().chain(fixture_states()) {
        assert_eq!(
            LiveRun::is_held(&state),
            hold_reference::is_held(&state),
            "{state:?}"
        );
        assert_eq!(
            LiveRun::held_on_ask_only(&state),
            hold_reference::held_on_ask_only(&state),
            "{state:?}"
        );
    }
}

#[test]
fn held_agrees_with_the_frozen_copy_for_every_forced_set() {
    let gamma = key("gamma");
    let runs = [
        bare_run(&[], &[]),
        bare_run(&[], &[alpha(), beta()]),
        bare_run(&[alpha(), beta()], &[]),
        bare_run(&[alpha()], &[beta()]),
        bare_run(&[beta()], &[]),
        bare_run(&[gamma], &[alpha()]),
    ];
    for state in states().chain(fixture_states()) {
        for run in &runs {
            let any_forced = run.pool_waiting.values().any(|wait| wait.forced);
            assert_eq!(
                run.held(&state),
                hold_reference::held(&state, &|key| run.forced(key), any_forced),
                "forced {:?}: {state:?}",
                run.pool_waiting.keys().collect::<Vec<_>>()
            );
        }
    }
}
