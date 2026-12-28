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

#[cfg(test)]
mod tests {
    use super::*;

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
