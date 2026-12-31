//! The rerun seams the heal and roll coordinators share.

/// The commit a lane may take now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RerunCommit {
    /// The lane may take this commit.
    Use(String),
    /// The lane may not take a newer commit yet; why.
    Wait(String),
}

/// What the roll coordinator of a project answers for a rerun (see `roll_coordinator`).
pub(crate) struct RollAnswers {
    /// The commit the job of `lane` may be rerun on now; `None` for a hand-started run, which
    /// takes master.
    pub commit_for_rerun: Box<dyn Fn(&str, Option<&str>) -> RerunCommit + Send + Sync>,
    /// Whether `commit` includes the commit `landed` (it is `landed` or comes after it).
    pub includes: Box<dyn Fn(&str, &str, &str) -> bool + Send + Sync>,
}

/// Why the engine refused a rerun.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryRefusal {
    pub reason: String,
    /// The refusal is the new graph dropping a completed node: a restart is offered.
    pub restart: bool,
}
