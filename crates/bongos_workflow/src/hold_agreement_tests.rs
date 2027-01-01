//! `RunStatus::of`, read through the hold folds, against the frozen copy of the check it replaced,
//! over every state of `hold_reference`.

use super::RunStatus;
use bongos_workflow_model::hold_reference::{ReferenceStatus, fixture_states, states};

fn expected(status: ReferenceStatus) -> RunStatus {
    match status {
        ReferenceStatus::Queued => RunStatus::Queued,
        ReferenceStatus::Running => RunStatus::Running,
        ReferenceStatus::Pausing => RunStatus::Pausing,
        ReferenceStatus::Paused => RunStatus::Paused,
        ReferenceStatus::Halted => RunStatus::Halted,
        ReferenceStatus::WaitingOnYou => RunStatus::WaitingOnYou,
        ReferenceStatus::Failed => RunStatus::Failed,
        ReferenceStatus::Succeeded => RunStatus::Succeeded,
        ReferenceStatus::Cancelled => RunStatus::Cancelled,
    }
}

#[test]
fn run_status_agrees_with_the_reference_status_over_every_state() {
    for state in states().chain(fixture_states()) {
        assert_eq!(
            RunStatus::of(&state),
            expected(ReferenceStatus::of(&state)),
            "{state:?}"
        );
    }
}
