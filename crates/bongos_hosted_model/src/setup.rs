//! The shared types of the headless hosted setup: what a setup plans to write, how the plan is
//! listed for a person, which protected settings a setup verb changes, and the exit classes of
//! the setup command.
//!
//! Everything here is pure data and formatting; nothing touches a repository or the network.

/// The repository a planned file belongs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// The workflow host (the project repository when it hosts the workflows).
    WorkflowHost,
    /// The project repository, when another repository hosts the workflows.
    ProjectRepository,
}

impl Target {
    /// The word that names the repository in a listing.
    pub fn as_word(self) -> &'static str {
        match self {
            Target::WorkflowHost => "workflow host",
            Target::ProjectRepository => "project repository",
        }
    }
}

/// The words a listing says of a file that is kept and not written.
pub const KEPT_WORDS: &str = "kept; use github: regenerate workflows in a window, or edit by hand";

/// What a setup does with one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileChange {
    /// The file does not exist yet.
    New,
    /// The file exists and its content changes.
    Changed,
    /// The file already holds what the setup writes.
    Unchanged,
    /// The file differs from what the setup writes and its text was changed by hand.
    EditedByHand,
    /// A file bongos no longer writes: it stays unless the person deletes it.
    Kept,
    /// The file could not be read, so what the setup does with it is not known. Carries the error.
    ReadFailed(String),
}

impl FileChange {
    /// The word that states the change in a listing.
    pub fn as_word(&self) -> &'static str {
        match self {
            FileChange::New => "new",
            FileChange::Changed => "changed",
            FileChange::Unchanged => "unchanged",
            FileChange::EditedByHand => "edited by hand",
            FileChange::Kept => KEPT_WORDS,
            FileChange::ReadFailed(_) => "read failed",
        }
    }

    /// The text between the parentheses of a listing line.
    pub fn text(&self) -> String {
        match self {
            FileChange::ReadFailed(error) => format!("read failed: {error}"),
            other => other.as_word().to_string(),
        }
    }
}

/// One file a setup plans to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedWrite {
    pub target: Target,
    /// Relative to the root of the target repository.
    pub path: String,
    pub change: FileChange,
}

/// The line of a listing that says there is nothing to do.
pub const NOTHING_TO_CHANGE: &str = "Nothing to change.";

/// Everything a setup plans to write.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SetupListing {
    pub writes: Vec<PlannedWrite>,
}

impl SetupListing {
    /// Whether the setup would change nothing: no writes, or every write unchanged.
    pub fn nothing_to_change(&self) -> bool {
        self.writes
            .iter()
            .all(|write| write.change == FileChange::Unchanged)
    }

    /// The listing as lines: `Nothing to change.` alone when nothing changes; otherwise one line
    /// per file, `<repository>: <path> (<what happens>)`, with the files grouped by
    /// repository in the order each repository first appears, and in plan order within one.
    pub fn lines(&self) -> Vec<String> {
        if self.nothing_to_change() {
            return vec![NOTHING_TO_CHANGE.to_string()];
        }
        let mut targets: Vec<Target> = Vec::new();
        for write in &self.writes {
            if !targets.contains(&write.target) {
                targets.push(write.target);
            }
        }
        let mut lines = Vec::with_capacity(self.writes.len());
        for target in targets {
            for write in self.writes.iter().filter(|write| write.target == target) {
                lines.push(format!(
                    "{}: {} ({})",
                    target.as_word(),
                    write.path,
                    write.change.text()
                ));
            }
        }
        lines
    }
}

/// The verbs that change protected settings through the setup. Later steps extend it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtectedVerb {
    Enable,
    Disable,
    Regenerate,
}

impl ProtectedVerb {
    pub fn as_word(self) -> &'static str {
        match self {
            ProtectedVerb::Enable => "enable",
            ProtectedVerb::Disable => "disable",
            ProtectedVerb::Regenerate => "regenerate",
        }
    }
}

use bongos_engine_protocol::exit::ExitClass as ProtocolExit;

/// How the setup command ends. Code 4 is taken by the protocol exit of the lanes command line
/// and is not used here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitClass {
    /// The setup finished.
    Done,
    /// The setup was refused or failed.
    Refused,
    /// The command line was wrong.
    Usage,
    /// The host (the forge or the machine) did not answer.
    Host,
    /// The setup waits for a person.
    Pending,
}

impl ExitClass {
    pub fn code(self) -> i32 {
        match self {
            ExitClass::Done => ProtocolExit::Done,
            ExitClass::Refused => ProtocolExit::Refused,
            ExitClass::Usage => ProtocolExit::Usage,
            ExitClass::Host => ProtocolExit::HostStart,
            ExitClass::Pending => ProtocolExit::Pending,
        }
        .code()
    }

    pub fn from_code(code: i32) -> Option<ExitClass> {
        match ProtocolExit::from_code(code)? {
            ProtocolExit::Done => Some(ExitClass::Done),
            ProtocolExit::Refused => Some(ExitClass::Refused),
            ProtocolExit::Usage => Some(ExitClass::Usage),
            ProtocolExit::HostStart => Some(ExitClass::Host),
            ProtocolExit::Pending => Some(ExitClass::Pending),
            ProtocolExit::Protocol => None,
        }
    }
}
