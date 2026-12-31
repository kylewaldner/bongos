//! The rerun seams the heal and roll coordinators share.

/// The commit a lane may take now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RerunCommit {
    /// The lane may take this commit.
    Use(String),
    /// The lane may not take a newer commit yet; why.
    Wait(String),
}

/// The roll coordinator's answer for a rerun (see `roll_coordinator`).
pub(crate) trait HealRoll: Send + Sync {
    /// The commit the job of `lane` may be rerun on now; `None` for a hand-started run, which
    /// takes master.
    fn commit_for_rerun(&self, project: &str, lane: Option<&str>) -> RerunCommit;
    /// Whether `commit` includes the commit `landed` (it is `landed` or comes after it).
    fn includes(&self, project: &str, commit: &str, landed: &str) -> bool;
}

/// Why the engine refused a rerun.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryRefusal {
    pub reason: String,
    /// The refusal is the new graph dropping a completed node: a restart is offered.
    pub restart: bool,
}

/// The engine's rerun of a failed node.
pub trait HealRerunEngine: Send + Sync {
    /// Reruns the failed node of `run` whose failure has the same-failure key `failure_key`,
    /// with the definition read fresh at `commit` (which the attempt records). The engine
    /// refuses a run that is not Failed.
    fn retry_fresh_at(
        &self,
        project: &str,
        run: &str,
        failure_key: &str,
        commit: &str,
    ) -> Result<(), RetryRefusal>;
}
