//! The typed error of the heal commands.

/// Why a heal command could not run.
#[derive(Debug, thiserror::Error)]
pub enum HealError {
    /// The project is not open in this window.
    #[error("project {project} is not open here")]
    NotOpenHere { project: String },
    /// No change of the healer's working copy is known.
    #[error("{}: {}", crate::heal_recovery::NO_WORKING_COPY, .0)]
    NoWorkingCopy(String),
    /// The change could not be abandoned.
    #[error("{0}")]
    Abandon(#[from] bongos_project_repo::AbandonRefused),
    /// A git command failed.
    #[error("{0}")]
    Git(#[from] bongos_project_repo::GitError),
    /// The text is not a node key.
    #[error("{key} is not a node key")]
    NotANodeKey { key: String },
    /// The process does not hold the project's writer.
    #[error("this process does not hold the writer of project {project}")]
    NotTheWriter { project: String },
    /// No workflow engine runs in this process.
    #[error("no workflow engine runs in this process")]
    NoEngine,
    /// The heal run names no project.
    #[error("heal run {run} has no project")]
    RunHasNoProject { run: String },
    /// No engine stops tries in this process.
    #[error("no engine stops tries in this process")]
    NoTryStops,
    /// Editing a workflow definition's `[heal] enabled` is not wired up.
    #[error("editing a workflow definition's [heal] enabled is not available yet")]
    DefinitionEditUnavailable,
    /// No run of that id is known.
    #[error("no run {run}")]
    NoRun { run: String },
    /// The run has no failure to heal.
    #[error("run {run} has no failure to heal")]
    RunHasNoFailure { run: String },
    /// The landing seam has no state of the heal run.
    #[error("the state of heal run {run} cannot be read")]
    RunStateUnreadable { run: String },
    /// The landing seam has no change of the heal.
    #[error("the change of {heal} cannot be read")]
    ChangeUnreadable { heal: String },
    /// Landing is not wired for the change.
    #[error("landing {change} is not available")]
    LandingUnavailable { change: String },
    /// Reviewing the change again is not wired.
    #[error("reviewing {change} again is not available")]
    ReviewAgainUnavailable { change: String },
    /// The engine has no record of the heal run.
    #[error("the heal run {run} has no record here")]
    RunHasNoRecord { run: String },
    /// The heal's working copy has no open change.
    #[error("the working copy of {heal} has no open change")]
    NoOpenChange { heal: String },
    /// The heal workflow cannot start a review alone.
    #[error(
        "the heal workflow has no review-only start, so the rebased change {change} is not reviewed again"
    )]
    NoReviewOnlyStart { change: String },
    /// A refusal that carries its own text (a lower layer still gives it as a string).
    #[error("{0}")]
    Refused(String),
    /// Anything else that went wrong, with its context chain.
    #[error("{0:#}")]
    Failed(#[from] anyhow::Error),
    /// A file or process operation failed.
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

/// Bridge for `?` in modules that still return `String`.
impl From<HealError> for String {
    fn from(error: HealError) -> Self {
        error.to_string()
    }
}

/// Bridge for `?` over a lower layer that still gives its refusal as a string.
impl From<String> for HealError {
    fn from(text: String) -> Self {
        HealError::Refused(text)
    }
}

#[cfg(test)]
mod tests {
    use anyhow::anyhow;

    use super::HealError;

    #[test]
    fn not_open_here_text() {
        let error = HealError::NotOpenHere {
            project: "alpha".to_string(),
        };
        assert_eq!(error.to_string(), "project alpha is not open here");
    }

    #[test]
    fn string_bridge_is_the_display_text() {
        let error = HealError::NotOpenHere {
            project: "alpha".to_string(),
        };
        let text: String = error.into();
        assert_eq!(text, "project alpha is not open here");
    }

    #[test]
    fn failed_renders_the_context_chain() {
        let error = HealError::from(anyhow!("inner").context("outer"));
        assert_eq!(error.to_string(), "outer: inner");
        assert_eq!(String::from(error), "outer: inner");
    }

    #[test]
    fn wiring_variants_keep_their_text() {
        use bongos_project_repo::AbandonRefused;

        let text = |error: HealError| error.to_string();
        assert_eq!(
            text(HealError::NoWorkingCopy("c1".into())),
            format!("{}: c1", crate::heal_recovery::NO_WORKING_COPY)
        );
        assert_eq!(
            text(HealError::Abandon(AbandonRefused::Landing)),
            "the change is being landed"
        );
        assert_eq!(
            text(HealError::Git(bongos_project_repo::GitError::GitMissing)),
            "git is not installed (needed for project repositories); install git and try again"
        );
        assert_eq!(
            text(HealError::NotANodeKey { key: "x".into() }),
            "x is not a node key"
        );
        assert_eq!(
            text(HealError::NotTheWriter {
                project: "alpha".into()
            }),
            "this process does not hold the writer of project alpha"
        );
        assert_eq!(
            text(HealError::NoEngine),
            "no workflow engine runs in this process"
        );
        assert_eq!(
            text(HealError::RunHasNoProject { run: "r1".into() }),
            "heal run r1 has no project"
        );
    }

    #[test]
    fn coordinator_variants_keep_their_text() {
        assert_eq!(
            HealError::NoRun { run: "r1".into() }.to_string(),
            "no run r1"
        );
        assert_eq!(
            HealError::RunHasNoFailure { run: "r1".into() }.to_string(),
            "run r1 has no failure to heal"
        );
    }

    #[test]
    fn landing_seam_variants_keep_their_text() {
        assert_eq!(
            HealError::RunStateUnreadable { run: "r1".into() }.to_string(),
            "the state of heal run r1 cannot be read"
        );
        assert_eq!(
            HealError::ChangeUnreadable { heal: "h1".into() }.to_string(),
            "the change of h1 cannot be read"
        );
        assert_eq!(
            HealError::LandingUnavailable {
                change: "c1".into()
            }
            .to_string(),
            "landing c1 is not available"
        );
        assert_eq!(
            HealError::ReviewAgainUnavailable {
                change: "c1".into()
            }
            .to_string(),
            "reviewing c1 again is not available"
        );
    }

    #[test]
    fn wiring_landing_variants_keep_their_text() {
        assert_eq!(
            HealError::RunHasNoRecord { run: "r1".into() }.to_string(),
            "the heal run r1 has no record here"
        );
        assert_eq!(
            HealError::NoOpenChange { heal: "h1".into() }.to_string(),
            "the working copy of h1 has no open change"
        );
        assert_eq!(
            HealError::NoReviewOnlyStart {
                change: "c1".into()
            }
            .to_string(),
            "the heal workflow has no review-only start, so the rebased change c1 is not reviewed again"
        );
    }

    #[test]
    fn io_renders_the_inner_text() {
        let inner = std::io::Error::other("disk gone");
        let error = HealError::from(inner);
        assert_eq!(error.to_string(), "disk gone");
    }
}
