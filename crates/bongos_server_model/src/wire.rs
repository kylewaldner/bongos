//! Values the instance and its command line client exchange.

use serde::{Deserialize, Serialize};

/// What quitting would lose, shown to the person who asked to quit.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuitSummary {
    /// Names of buffers with unsaved changes.
    pub unsaved_buffers: Vec<String>,
    /// How many tasks are running.
    pub running_tasks: usize,
    /// How many chats are running.
    pub running_chats: usize,
    /// How many windows are open.
    pub windows: usize,
}

impl QuitSummary {
    /// Whether quitting would lose nothing.
    pub fn is_empty(&self) -> bool {
        self.unsaved_buffers.is_empty() && self.running_tasks == 0 && self.running_chats == 0
    }
}

/// The answer to a [`QuitSummary`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum QuitChoice {
    /// Quit, losing what the summary lists.
    Quit,
    /// Stay running.
    Cancel,
}

/// How waiting for a window or file to close ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WaitOutcome {
    /// The awaited item was finished (saved and closed).
    Completed,
    /// The awaited item was closed without being finished.
    Aborted,
    /// The client stopped waiting and left the item open.
    Detached,
    /// The wait itself failed (for example the instance went away).
    Failed,
}

impl WaitOutcome {
    /// The process exit code of the client: the one place these codes are defined.
    ///
    /// `Completed` is 0, `Aborted` is 1, `Detached` is 2 and `Failed` is 3.
    pub fn exit_code(self) -> i32 {
        match self {
            WaitOutcome::Completed => 0,
            WaitOutcome::Aborted => 1,
            WaitOutcome::Detached => 2,
            WaitOutcome::Failed => 3,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_outcome_exit_codes() {
        assert_eq!(WaitOutcome::Completed.exit_code(), 0);
        assert_eq!(WaitOutcome::Aborted.exit_code(), 1);
        assert_eq!(WaitOutcome::Detached.exit_code(), 2);
        assert_eq!(WaitOutcome::Failed.exit_code(), 3);
    }
}
