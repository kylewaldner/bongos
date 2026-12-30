//! The typed error of the heal commands.

/// Why a heal command could not run.
#[derive(Debug, thiserror::Error)]
pub enum HealError {
    /// The project is not open in this window.
    #[error("project {project} is not open here")]
    NotOpenHere { project: String },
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
    fn io_renders_the_inner_text() {
        let inner = std::io::Error::other("disk gone");
        let error = HealError::from(inner);
        assert_eq!(error.to_string(), "disk gone");
    }
}
