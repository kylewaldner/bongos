//! The typed error of the roll commands.

use crate::heal_error::HealError;

/// Why a roll command could not run.
#[derive(Debug, thiserror::Error)]
pub enum RollError {
    /// A heal step under the roll failed.
    #[error("{0}")]
    Heal(#[from] HealError),
    /// Supervision is off, so no roll command runs.
    #[error("supervision is off")]
    SupervisionOff,
    /// The change asked for no stop.
    #[error("change {seq} asks for no stop")]
    NoStopAsked {
        /// The change.
        seq: u64,
    },
    /// The change has no row.
    #[error("change {seq} is not classified")]
    NotClassified {
        /// The change.
        seq: u64,
    },
    /// The lanes could not be counted; the inner error says why.
    #[error("the lanes cannot be read: {0}")]
    LanesUnreadable(Box<RollError>),
    /// The lane state could not be read.
    #[error("{0}")]
    LaneCount(String),
    /// A git command of the roll failed.
    #[error("{0}")]
    Git(String),
    /// The landing history could not be read.
    #[error("{0}")]
    History(String),
    /// A person-only step or a mark was refused, with the reason it gives.
    #[error("{0}")]
    Refused(String),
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

    #[test]
    fn every_variant_renders_its_message_byte_for_byte() {
        let cases = [
            (RollError::SupervisionOff, "supervision is off"),
            (
                RollError::NoStopAsked { seq: 4 },
                "change 4 asks for no stop",
            ),
            (
                RollError::NotClassified { seq: 5 },
                "change 5 is not classified",
            ),
            (
                RollError::LanesUnreadable(Box::new(RollError::LaneCount("db busy".to_string()))),
                "the lanes cannot be read: db busy",
            ),
            (RollError::LaneCount("db busy".to_string()), "db busy"),
            (
                RollError::Git("fatal: bad object".to_string()),
                "fatal: bad object",
            ),
            (
                RollError::History("history: unreadable".to_string()),
                "history: unreadable",
            ),
            (
                RollError::Refused("Change 2 was marked already".to_string()),
                "Change 2 was marked already",
            ),
        ];
        for (error, expected) in cases {
            assert_eq!(error.to_string(), expected);
        }
    }
}
