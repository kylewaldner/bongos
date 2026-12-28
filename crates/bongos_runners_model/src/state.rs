/// Where a run executes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RunSystem {
    /// A hosted run on GitHub.
    Github,
    /// A run on this machine.
    Local,
}

/// The role of a color; the view maps it to a theme color.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ColorRole {
    /// Informational, for live runs.
    Info,
    /// Needs attention.
    Warning,
    /// Finished well.
    Success,
    /// Went wrong.
    Error,
    /// De-emphasized.
    Muted,
    /// Placeholder text, for stale rows.
    Placeholder,
    /// Disabled, for dimmed rows.
    Disabled,
}

/// The state of a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RunState {
    /// The run is working.
    Running,
    /// The run waits for something.
    Waiting,
    /// The run is held.
    Hold,
    /// The run stopped on a problem.
    Halted,
    /// The run finished well.
    Finished,
    /// The run failed.
    Failed,
    /// The run was canceled.
    Canceled,
}

impl RunState {
    /// Every state, in display order.
    pub const ALL: [RunState; 7] = [
        RunState::Running,
        RunState::Waiting,
        RunState::Hold,
        RunState::Halted,
        RunState::Finished,
        RunState::Failed,
        RunState::Canceled,
    ];

    /// The short word shown for the state.
    pub fn tag(self) -> &'static str {
        match self {
            RunState::Running => "run",
            RunState::Waiting => "wait",
            RunState::Hold => "hold",
            RunState::Halted => "halt",
            RunState::Finished => "done",
            RunState::Failed => "fail",
            RunState::Canceled => "cancel",
        }
    }

    /// The character a bar of this state is filled with.
    pub fn fill(self) -> char {
        match self {
            RunState::Running => '=',
            RunState::Waiting => '.',
            RunState::Hold => '?',
            RunState::Halted => '#',
            RunState::Finished => '-',
            RunState::Failed => 'x',
            RunState::Canceled => '/',
        }
    }

    /// The color role of the state.
    pub fn color_role(self) -> ColorRole {
        match self {
            RunState::Running | RunState::Waiting => ColorRole::Info,
            RunState::Hold => ColorRole::Warning,
            RunState::Halted | RunState::Failed => ColorRole::Error,
            RunState::Finished => ColorRole::Success,
            RunState::Canceled => ColorRole::Muted,
        }
    }

    /// Whether the run is still going: running, waiting or on hold.
    pub fn is_live(self) -> bool {
        matches!(self, RunState::Running | RunState::Waiting | RunState::Hold)
    }
}

/// The status of a run as the run ledger reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunStatusFact {
    /// Working.
    Running,
    /// Queued.
    Queued,
    /// Waiting on the user.
    WaitingOnYou,
    /// Paused.
    Paused,
    /// Pausing.
    Pausing,
    /// Halted on a problem.
    Halted,
    /// Succeeded.
    Succeeded,
    /// Failed.
    Failed,
    /// Cancelled.
    Cancelled,
}

/// The state of a lane as the lane status reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaneStateFact {
    /// Working.
    Running,
    /// Waiting for a slot in the pool.
    WaitingPool,
    /// Held back.
    WaitingHeld,
    /// Paused.
    Paused,
}

/// The lifecycle of a job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LifecycleFact {
    /// Queued.
    Queued,
    /// Working.
    Running,
    /// Halted.
    Halted,
    /// Done.
    Done,
    /// Failed.
    Failed,
}

/// The outcome of a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutcomeFact {
    /// Working.
    Running,
    /// Waiting.
    Waiting,
    /// Halted.
    Halted,
    /// Succeeded.
    Succeeded,
    /// Failed.
    Failed,
    /// Cancelled.
    Cancelled,
}

/// What a run needs attention for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttentionFact {
    /// Waiting.
    Waiting,
    /// A prerequisite is missing.
    Prerequisite,
}

impl RunState {
    /// Maps a run status.
    pub fn from_run_status(fact: RunStatusFact) -> Self {
        match fact {
            RunStatusFact::Running => RunState::Running,
            RunStatusFact::Queued => RunState::Waiting,
            RunStatusFact::WaitingOnYou | RunStatusFact::Paused | RunStatusFact::Pausing => {
                RunState::Hold
            }
            RunStatusFact::Halted => RunState::Halted,
            RunStatusFact::Succeeded => RunState::Finished,
            RunStatusFact::Failed => RunState::Failed,
            RunStatusFact::Cancelled => RunState::Canceled,
        }
    }

    /// Maps a lane state.
    pub fn from_lane_state(fact: LaneStateFact) -> Self {
        match fact {
            LaneStateFact::Running => RunState::Running,
            LaneStateFact::WaitingPool | LaneStateFact::WaitingHeld => RunState::Waiting,
            LaneStateFact::Paused => RunState::Hold,
        }
    }

    /// Maps a job lifecycle.
    pub fn from_lifecycle(fact: LifecycleFact) -> Self {
        match fact {
            LifecycleFact::Queued => RunState::Waiting,
            LifecycleFact::Running => RunState::Running,
            LifecycleFact::Halted => RunState::Halted,
            LifecycleFact::Done => RunState::Finished,
            LifecycleFact::Failed => RunState::Failed,
        }
    }

    /// Maps a run outcome.
    pub fn from_outcome(fact: OutcomeFact) -> Self {
        match fact {
            OutcomeFact::Running => RunState::Running,
            OutcomeFact::Waiting => RunState::Hold,
            OutcomeFact::Halted => RunState::Halted,
            OutcomeFact::Succeeded => RunState::Finished,
            OutcomeFact::Failed => RunState::Failed,
            OutcomeFact::Cancelled => RunState::Canceled,
        }
    }

    /// Maps an attention marker.
    pub fn from_attention(fact: AttentionFact) -> Self {
        match fact {
            AttentionFact::Waiting | AttentionFact::Prerequisite => RunState::Waiting,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_facts_map_to_states() {
        use RunState::*;
        let status = [
            (RunStatusFact::Running, Running),
            (RunStatusFact::Queued, Waiting),
            (RunStatusFact::WaitingOnYou, Hold),
            (RunStatusFact::Paused, Hold),
            (RunStatusFact::Pausing, Hold),
            (RunStatusFact::Halted, Halted),
            (RunStatusFact::Succeeded, Finished),
            (RunStatusFact::Failed, Failed),
            (RunStatusFact::Cancelled, Canceled),
        ];
        for (fact, state) in status {
            assert_eq!(RunState::from_run_status(fact), state);
        }
        let lane = [
            (LaneStateFact::Running, Running),
            (LaneStateFact::WaitingPool, Waiting),
            (LaneStateFact::WaitingHeld, Waiting),
            (LaneStateFact::Paused, Hold),
        ];
        for (fact, state) in lane {
            assert_eq!(RunState::from_lane_state(fact), state);
        }
        let lifecycle = [
            (LifecycleFact::Queued, Waiting),
            (LifecycleFact::Running, Running),
            (LifecycleFact::Halted, Halted),
            (LifecycleFact::Done, Finished),
            (LifecycleFact::Failed, Failed),
        ];
        for (fact, state) in lifecycle {
            assert_eq!(RunState::from_lifecycle(fact), state);
        }
        let outcome = [
            (OutcomeFact::Running, Running),
            (OutcomeFact::Waiting, Hold),
            (OutcomeFact::Halted, Halted),
            (OutcomeFact::Succeeded, Finished),
            (OutcomeFact::Failed, Failed),
            (OutcomeFact::Cancelled, Canceled),
        ];
        for (fact, state) in outcome {
            assert_eq!(RunState::from_outcome(fact), state);
        }
        assert_eq!(RunState::from_attention(AttentionFact::Waiting), Waiting);
        assert_eq!(
            RunState::from_attention(AttentionFact::Prerequisite),
            Waiting
        );
    }

    #[test]
    fn tags_and_fills_are_distinct_and_match_the_table() {
        let table = [
            (RunState::Running, "run", '=', ColorRole::Info, true),
            (RunState::Waiting, "wait", '.', ColorRole::Info, true),
            (RunState::Hold, "hold", '?', ColorRole::Warning, true),
            (RunState::Halted, "halt", '#', ColorRole::Error, false),
            (RunState::Finished, "done", '-', ColorRole::Success, false),
            (RunState::Failed, "fail", 'x', ColorRole::Error, false),
            (RunState::Canceled, "cancel", '/', ColorRole::Muted, false),
        ];
        assert_eq!(table.len(), RunState::ALL.len());
        for (index, (state, tag, fill, role, live)) in table.into_iter().enumerate() {
            assert_eq!(RunState::ALL[index], state);
            assert_eq!(state.tag(), tag);
            assert_eq!(state.fill(), fill);
            assert_eq!(state.color_role(), role);
            assert_eq!(state.is_live(), live);
        }
        for (i, a) in RunState::ALL.iter().enumerate() {
            for b in &RunState::ALL[i + 1..] {
                assert_ne!(a.tag(), b.tag());
                assert_ne!(a.fill(), b.fill());
            }
        }
    }
}
