//! The typed refusals of the project repository that callers match by type.

/// Why the project repository refused a request. The text is what a person and the host socket see.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RepoError {
    /// `project: approve` and `project: land` refuse without a person.
    #[error("approving needs a person at a bongos window")]
    NeedsWindow,
    /// The request did not come from a verified window.
    #[error(
        "approving needs a person at a bongos window; the request did not come from a verified window"
    )]
    NeedsVerifiedWindow,
    /// The host refuses a window's approval that carries no signed approval it takes.
    #[error("approving over the host socket needs a person's signed approval (approval integrity)")]
    NeedsSignedApproval,
    /// Approvals are given elsewhere under the project's authority.
    #[error("approvals are deferred under github authority; release the task by hand at a window")]
    ApprovalsDeferred,
    /// What was read has changed since.
    #[error("{subject} changed since it was read; try again")]
    StaleSnapshot { subject: String },
    /// A working copy of that name is already there.
    #[error("there is already a working copy named {name}")]
    WorkingCopyExists { name: String },
}

#[cfg(test)]
mod tests {
    use anyhow::Context as _;

    use super::RepoError;

    #[test]
    fn display_texts_are_pinned() {
        assert_eq!(
            RepoError::NeedsWindow.to_string(),
            "approving needs a person at a bongos window"
        );
        assert_eq!(
            RepoError::NeedsVerifiedWindow.to_string(),
            "approving needs a person at a bongos window; the request did not come from a verified window"
        );
        assert_eq!(
            RepoError::NeedsSignedApproval.to_string(),
            "approving over the host socket needs a person's signed approval (approval integrity)"
        );
        assert_eq!(
            RepoError::ApprovalsDeferred.to_string(),
            "approvals are deferred under github authority; release the task by hand at a window"
        );
        assert_eq!(
            RepoError::StaleSnapshot {
                subject: "the project".into()
            }
            .to_string(),
            "the project changed since it was read; try again"
        );
        assert_eq!(
            RepoError::WorkingCopyExists { name: "fix".into() }.to_string(),
            "there is already a working copy named fix"
        );
    }

    #[test]
    fn context_wrapped_error_downcasts() {
        let error = anyhow::Error::from(RepoError::NeedsWindow).context("approving change c1");
        assert_eq!(
            error.downcast_ref::<RepoError>(),
            Some(&RepoError::NeedsWindow)
        );
        let result: anyhow::Result<()> = Err(RepoError::NeedsVerifiedWindow.into());
        let error = result.context("outer").unwrap_err();
        assert_eq!(
            error.downcast_ref::<RepoError>(),
            Some(&RepoError::NeedsVerifiedWindow)
        );
    }
}
