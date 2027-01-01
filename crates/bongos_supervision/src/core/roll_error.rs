//! The typed error of the roll commands, with the texts and the recorded author its messages
//! need. It lives in `core` because the ports return it to heal and roll alike.

use bongos_project_repo_model::author_kind_word;
use bongos_work_model::AuthorKind;

use crate::core::heal_error::HealError;

/// Why an agreement from anywhere but a person at a window is refused.
pub const AGREE_NEEDS_A_WINDOW: &str =
    "agreeing to stop every lane needs a person at a bongos window";

/// What the commands say when the reason is missing.
pub(crate) const REASON_NEEDED: &str = "say why the change is safe to run beside the old version";

/// The author of a change as the project repository recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedAuthor {
    pub kind: AuthorKind,
    pub name: String,
}

impl RecordedAuthor {
    // A row read back from storage is always PersonClaimed, so it is accepted here. The caller
    // only compares it to a person name the host already attested (may_attest_person).
    pub(crate) fn is_person(&self, person: &str) -> bool {
        matches!(self.kind, AuthorKind::Person | AuthorKind::PersonClaimed)
            && !person.trim().is_empty()
            && self.name == person
    }
}

/// What a mark of a change someone else wrote says.
pub(crate) fn not_the_author(author: Option<&RecordedAuthor>) -> String {
    let who = match author {
        Some(author) => format!("{} {}", author_kind_word(author.kind), author.name),
        None => "nobody".to_string(),
    };
    format!(
        "this change was written by {who}; its author sets the mark. It needs every lane \
         stopped, or land a revert"
    )
}

/// Why a roll command could not run.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RollError {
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
    /// The lane state could not be read, with its context chain.
    #[error("{0:#}")]
    LaneCount(#[source] anyhow::Error),
    /// A git command of the roll failed.
    #[error("{0}")]
    Git(#[source] bongos_project_repo::GitError),
    /// The landing history could not be read, with its context chain.
    #[error("{0:#}")]
    History(#[source] anyhow::Error),
    /// Agreeing to a stop needs a person at a bongos window.
    #[error("{}", AGREE_NEEDS_A_WINDOW)]
    #[cfg(test)]
    AgreeNeedsAWindow,
    /// A mark was asked for without a reason.
    #[error("{}", REASON_NEEDED)]
    ReasonNeeded,
    /// The change is marked already.
    #[error("change {seq} is marked already ({mark:?})")]
    MarkedAlready {
        /// The change.
        seq: u64,
        /// The mark it carries.
        mark: bongos_supervision_model::compat::Mark,
    },
    /// Lanes run the change already, so a mark cannot change what they run.
    #[error(
        "change {seq} is taken by {} already; a mark cannot change what a lane runs",
        .lanes.join(", ")
    )]
    TakenAlready {
        /// The change.
        seq: u64,
        /// The lanes whose job commit is at or after the change.
        lanes: Vec<String>,
    },
    /// Someone other than the change's author asked for the mark.
    #[error("{}", not_the_author(.0.as_ref()))]
    NotTheAuthor(Option<RecordedAuthor>),
    /// The change touches a path that is never safe to run beside the old version.
    #[error("{}", crate::compatibility_mark::never_safe_message(.0))]
    NeverSafe(String),
    /// The change rolls without a mark, so it takes none.
    #[error("change {seq} rolls without a mark")]
    RollsWithoutAMark {
        /// The change.
        seq: u64,
    },
}

#[cfg(test)]
mod tests {
    use anyhow::anyhow;
    use bongos_supervision_model::compat::Mark;

    use super::RollError;
    use crate::core::heal_error::HealError;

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
                RollError::LanesUnreadable(Box::new(RollError::LaneCount(anyhow!("db busy")))),
                "the lanes cannot be read: db busy",
            ),
            (
                RollError::LaneCount(anyhow!("busy").context("db")),
                "db: busy",
            ),
            (
                RollError::Git(bongos_project_repo::GitError::GitMissing),
                "git is not installed (needed for project repositories); install git and try again",
            ),
            (
                RollError::History(anyhow!("unreadable").context("history")),
                "history: unreadable",
            ),
            (
                RollError::AgreeNeedsAWindow,
                "agreeing to stop every lane needs a person at a bongos window",
            ),
            (
                RollError::ReasonNeeded,
                "say why the change is safe to run beside the old version",
            ),
            (
                RollError::MarkedAlready {
                    seq: 2,
                    mark: Mark::Safe,
                },
                "change 2 is marked already (Safe)",
            ),
            (
                RollError::TakenAlready {
                    seq: 3,
                    lanes: vec!["lane1".to_string(), "lane2".to_string()],
                },
                "change 3 is taken by lane1, lane2 already; a mark cannot change what a lane runs",
            ),
            (
                RollError::NotTheAuthor(None),
                "this change was written by nobody; its author sets the mark. It needs every lane \
                 stopped, or land a revert",
            ),
            (
                RollError::RollsWithoutAMark { seq: 6 },
                "change 6 rolls without a mark",
            ),
        ];
        for (error, expected) in cases {
            assert_eq!(error.to_string(), expected);
        }
        let files = "lanes/a.toml (lane files)";
        assert_eq!(
            RollError::NeverSafe(files.to_string()).to_string(),
            crate::compatibility_mark::never_safe_message(files)
        );
    }
}
