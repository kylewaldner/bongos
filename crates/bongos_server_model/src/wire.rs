//! Values the instance and its command line client exchange.

use serde::{Deserialize, Serialize};

/// What quitting would lose, shown to the person who asked to quit.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuitSummary {
    /// Names of the buffers with unsaved changes.
    pub unsaved: Vec<String>,
    /// Names of the running chats, which end with the app.
    pub chats: Vec<String>,
    /// Names of the live workflow runs.
    pub runs: Vec<String>,
}

impl QuitSummary {
    /// Whether quitting would lose nothing.
    pub fn is_empty(&self) -> bool {
        self.unsaved.is_empty() && self.chats.is_empty() && self.runs.is_empty()
    }

    /// The list on one line, the kinds that have something separated by `; `: `Unsaved: a.txt,
    /// b.txt; chats: review; runs: build`.
    pub fn text(&self) -> String {
        let mut parts = Vec::new();
        for (label, names) in [
            ("Unsaved", &self.unsaved),
            ("chats", &self.chats),
            ("runs", &self.runs),
        ] {
            if !names.is_empty() {
                parts.push(format!("{label}: {}", names.join(", ")));
            }
        }
        let text = parts.join("; ");
        let mut chars = text.chars();
        match chars.next() {
            Some(first) => first.to_uppercase().chain(chars).collect(),
            None => text,
        }
    }
}

/// The answer to a [`QuitSummary`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum QuitChoice {
    /// Save every unsaved buffer, then quit. A save that fails cancels the quit.
    SaveAll,
    /// Quit, discarding the unsaved changes.
    Discard,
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
    fn quit_summary_text_lists_what_it_has() {
        let summary = QuitSummary {
            unsaved: vec!["a.txt".into(), "b.txt".into()],
            chats: Vec::new(),
            runs: vec!["build".into()],
        };
        assert_eq!(summary.text(), "Unsaved: a.txt, b.txt; runs: build");
        let chats_only = QuitSummary {
            chats: vec!["review".into()],
            ..QuitSummary::default()
        };
        assert_eq!(chats_only.text(), "Chats: review");
        assert!(QuitSummary::default().is_empty());
    }

    #[test]
    fn wait_outcome_exit_codes() {
        assert_eq!(WaitOutcome::Completed.exit_code(), 0);
        assert_eq!(WaitOutcome::Aborted.exit_code(), 1);
        assert_eq!(WaitOutcome::Detached.exit_code(), 2);
        assert_eq!(WaitOutcome::Failed.exit_code(), 3);
    }
}
