//! The typed error of the roll commands.

use crate::heal_error::HealError;

/// Why a roll command could not run.
#[derive(Debug, thiserror::Error)]
pub enum RollError {
    /// A heal step under the roll failed.
    #[error("{0}")]
    Heal(#[from] HealError),
}

#[cfg(test)]
mod tests {
    use super::RollError;
    use crate::heal_error::HealError;

    #[test]
    fn heal_renders_like_the_inner_error() {
        let inner = HealError::NotOpenHere {
            project: "alpha".to_string(),
        };
        let expected = inner.to_string();
        let error = RollError::from(inner);
        assert_eq!(error.to_string(), expected);
        assert_eq!(error.to_string(), "project alpha is not open here");
    }
}
