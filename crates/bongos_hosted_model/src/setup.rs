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

/// What a setup does with one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileChange {
    /// The file does not exist yet.
    New,
    /// The file exists and its content changes.
    Changed,
    /// The file already holds what the setup writes.
    Unchanged,
}

impl FileChange {
    /// The word that states the change in a listing.
    pub fn as_word(self) -> &'static str {
        match self {
            FileChange::New => "new",
            FileChange::Changed => "changed",
            FileChange::Unchanged => "unchanged",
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
    /// per file, `<repository>: <path> (<new|changed|unchanged>)`, with the files grouped by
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
                    write.change.as_word()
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
            ExitClass::Done => 0,
            ExitClass::Refused => 1,
            ExitClass::Usage => 2,
            ExitClass::Host => 3,
            ExitClass::Pending => 5,
        }
    }

    pub fn from_code(code: i32) -> Option<ExitClass> {
        match code {
            0 => Some(ExitClass::Done),
            1 => Some(ExitClass::Refused),
            2 => Some(ExitClass::Usage),
            3 => Some(ExitClass::Host),
            5 => Some(ExitClass::Pending),
            _ => None,
        }
    }
}
