//! The hold folds against the frozen copies of the checks they stand for, over every state of
//! `hold_reference`.

use crate::hold::{
    Hold, HoldStatus, WaitLists, WaitPrereq, attention_by, held_by, held_on_ask_only_by,
    is_held_by, lifecycle_by, status_holds, wait_lists_by,
};
use crate::hold_reference::{
    self as reference, FIELDS, Field, ReferenceStatus, ReferenceWaits, alpha, beta, fixture_states,
    hold_states, pools, states,
};
use crate::record::{EndState, RunState, WaitAction};

/// Every state to compare on: the million subset and hold states, then the replayed fixtures.
fn every_state() -> impl Iterator<Item = RunState> {
    states().chain(fixture_states())
}

/// `ReferenceStatus::of` rebuilt from [`status_holds`] and the phase branches it leaves out.
fn status_by(state: &RunState) -> ReferenceStatus {
    match status_holds(state) {
        Some(HoldStatus::Cancelled) => ReferenceStatus::Cancelled,
        Some(HoldStatus::Succeeded) => ReferenceStatus::Succeeded,
        Some(HoldStatus::Failed) => ReferenceStatus::Failed,
        Some(HoldStatus::Halted) => ReferenceStatus::Halted,
        Some(HoldStatus::WaitingOnYou) => ReferenceStatus::WaitingOnYou,
        None if state.paused && state.running.is_empty() => ReferenceStatus::Paused,
        None if state.paused => ReferenceStatus::Pausing,
        None if state.running.is_empty() && state.finished.is_empty() => ReferenceStatus::Queued,
        None => ReferenceStatus::Running,
    }
}

fn reference_waits(lists: WaitLists) -> ReferenceWaits {
    ReferenceWaits {
        gates: lists.gates,
        questions: lists.questions,
        stops: lists.stops,
        judge_halt: lists.judge_halt,
        halted: lists.halted,
        prereqs: lists
            .prereqs
            .into_iter()
            .map(|WaitPrereq { target, cannot }| reference::ReferencePrereq { target, cannot })
            .collect(),
    }
}

#[test]
fn default_state_has_no_holds_and_every_fold_agrees() {
    let state = RunState::default();
    assert_eq!(state.holds().count(), 0);
    assert_eq!(status_holds(&state), None);
    assert_eq!(status_by(&state), ReferenceStatus::of(&state));
    assert!(!is_held_by(&state) && !reference::is_held(&state));
    assert!(!held_on_ask_only_by(&state) && !reference::held_on_ask_only(&state));
    assert!(!held_by(&state, &|_| true, true));
    assert_eq!(attention_by(&state), None);
    assert_eq!(lifecycle_by(&state), reference::lifecycle(&state));
    assert_eq!(wait_lists_by(&state), WaitLists::default());
}

#[test]
fn holds_come_cancelled_ended_halted_then_by_attention_precedence() {
    let mut state = RunState::default();
    for field in FIELDS
        .into_iter()
        .filter(|field| *field != Field::PrePassed)
    {
        field.put(&mut state, 0);
    }
    let (a, b) = (alpha(), beta());
    let ask = state.env_waits.get(&Some(a.clone())).unwrap();
    let wait = state.env_waits.get(&None).unwrap();
    assert_eq!(
        (ask.action, wait.action),
        (WaitAction::Ask, WaitAction::Wait)
    );
    let expected = vec![
        Hold::Cancelled,
        Hold::Ended(EndState::Succeeded),
        Hold::Halted,
        Hold::Gate(&a, &state.open_gates[&a]),
        Hold::Gate(&b, &state.open_gates[&b]),
        Hold::Question(&a, &state.questions[&a]),
        Hold::Question(&b, &state.questions[&b]),
        Hold::Blocked(&a, &state.blocked[&a]),
        Hold::Blocked(&b, &state.blocked[&b]),
        Hold::Held(&a, &state.held[&a]),
        Hold::Held(&b, &state.held[&b]),
        Hold::EnvWait(Some(&a), ask),
        Hold::JudgeHalt(state.judged.as_ref().unwrap()),
        Hold::EnvWait(None, wait),
        Hold::Prereq(&a, &state.prereq_waits[&a]),
        Hold::Prereq(&b, &state.prereq_waits[&b]),
        Hold::Interrupted(&a),
        Hold::Interrupted(&b),
        Hold::Ending,
        Hold::ConsentPending,
    ];
    assert_eq!(state.holds().collect::<Vec<_>>(), expected);
}

#[test]
fn hold_predicates_match_is_held_and_waiting_on_you() {
    for state in every_state() {
        assert_eq!(is_held_by(&state), reference::is_held(&state), "{state:?}");
        assert_eq!(
            held_on_ask_only_by(&state),
            reference::held_on_ask_only(&state),
            "{state:?}"
        );
        if !state.cancelled && state.ended.is_none() && !state.halted {
            assert_eq!(
                state.holds().any(|hold| hold.needs_person()),
                ReferenceStatus::of(&state) == ReferenceStatus::WaitingOnYou,
                "{state:?}"
            );
        }
    }
}

#[test]
fn status_holds_with_the_phase_matches_run_status() {
    for state in every_state() {
        assert_eq!(status_by(&state), ReferenceStatus::of(&state), "{state:?}");
    }
}

#[test]
fn attention_and_lifecycle_folds_match_the_copies() {
    for state in every_state() {
        assert_eq!(
            attention_by(&state),
            reference::attention(&state),
            "{state:?}"
        );
        assert_eq!(
            lifecycle_by(&state),
            reference::lifecycle(&state),
            "{state:?}"
        );
        assert_eq!(
            state.attention(),
            reference::attention(&state),
            "{state:?}"
        );
        assert_eq!(
            state.lifecycle(),
            reference::lifecycle(&state),
            "{state:?}"
        );
    }
}

#[test]
fn wait_lists_fold_matches_the_copy() {
    for state in every_state() {
        assert_eq!(
            reference_waits(wait_lists_by(&state)),
            reference::wait_lists(&state),
            "{state:?}"
        );
    }
}

#[test]
fn held_fold_matches_the_copy_across_pools() {
    let pools = pools();
    for state in hold_states().chain(fixture_states()) {
        for pool in &pools {
            let forced = |key: &_| pool.forced(key);
            for any_forced in [false, true] {
                assert_eq!(
                    held_by(&state, &forced, any_forced),
                    reference::held(&state, &forced, any_forced),
                    "{state:?} {pool:?} {any_forced}"
                );
            }
        }
    }
}
