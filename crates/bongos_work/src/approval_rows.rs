//! How a change row and a history entry show who approved it. The rendering is pure functions
//! over the approval states already read; [`read_approvals`] reads them from the repository
//! (read only). The landing view and the history both call [`approver_lines`], so they use one
//! set of words.

use std::collections::HashMap;

pub use bongos_approvals_model::ApproverState;
use bongos_approvals_model::{ApprovalView, RowState, Tone, words};
use bongos_project_repo::ProjectRepo;
use chrono::{DateTime, Utc};

/// What was read about a change's approvals: the approvers, or that the read failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApprovalRead {
    Approvers(Vec<ApproverState>),
    Unavailable,
}

/// One approver as shown: its words, its tone and whether it carries a check mark.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApproverLine {
    pub text: String,
    pub tone: Tone,
    /// True only for a verified state; never for weaker, unverified or pre-feature.
    pub check_mark: bool,
}

pub const UNAVAILABLE: &str = "approval state unavailable";

fn line_of(state: &ApproverState) -> ApproverLine {
    let (text, tone, check_mark) = match state {
        ApproverState::Row(row) => {
            let (text, tone) = words(&ApprovalView::Row { state: row });
            (text, tone, matches!(row, RowState::Verified { .. }))
        }
        ApproverState::Grant { approver } => {
            let (text, tone) = words(&ApprovalView::Grant { approver });
            (text, tone, true)
        }
        ApproverState::PreFeature => {
            let (text, tone) = words(&ApprovalView::PreFeature);
            (text, tone, false)
        }
        ApproverState::Unverified { claimed, reason } => {
            let (text, tone) = words(&ApprovalView::Unverified { claimed, reason });
            (text, tone, false)
        }
    };
    ApproverLine {
        text,
        tone,
        check_mark,
    }
}

/// One line per approver, in order. A failed read is one muted-error line, never an approval.
pub fn approver_lines(read: &ApprovalRead) -> Vec<ApproverLine> {
    match read {
        ApprovalRead::Approvers(states) => states.iter().map(line_of).collect(),
        ApprovalRead::Unavailable => vec![ApproverLine {
            text: UNAVAILABLE.to_string(),
            tone: Tone::Error,
            check_mark: false,
        }],
    }
}

/// The approvers as one piece of row text, " [a; b]" (check mark first on verified ones), or
/// nothing when there is no approval to show.
pub fn approvers_suffix(read: Option<&ApprovalRead>) -> String {
    match read {
        Some(read) => suffix_of(&approver_lines(read)),
        None => String::new(),
    }
}

/// [`approvers_suffix`] of lines already made.
pub fn suffix_of(lines: &[ApproverLine]) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = lines.iter().map(ApproverLine::shown).collect();
    format!(" [{}]", parts.join("; "))
}

impl ApproverLine {
    /// The line as shown: its words, after a check mark when it has one.
    pub fn shown(&self) -> String {
        if self.check_mark {
            format!("\u{2713} {}", self.text)
        } else {
            self.text.clone()
        }
    }
}

/// A history entry's label with its approvers, the same words as the landing view.
pub fn history_label_with_approvals(label: &str, read: Option<&ApprovalRead>) -> String {
    format!("{label}{}", approvers_suffix(read))
}

/// Approvals by change id, as read when the listing was built.
pub type ApprovalsByChange = HashMap<String, ApprovalRead>;

/// Reads the approvers of each change in `change_ids` from `repo`, read only. A change the
/// repository has nothing to show for (signed approvals not enforced, an abandoned change) has no
/// entry, so its row reads as before. A state that cannot be read is
/// [`ApprovalRead::Unavailable`], never an approval.
pub async fn read_approvals(
    repo: &ProjectRepo,
    change_ids: impl IntoIterator<Item = String>,
    now: DateTime<Utc>,
) -> ApprovalsByChange {
    let mut approvals = ApprovalsByChange::new();
    // Nothing is read while signed approvals are not enforced: every row reads as before.
    if !repo.approval_integrity_enforced() {
        return approvals;
    }
    for change_id in change_ids {
        let read = match repo.change(&change_id) {
            Ok(Some(row)) => match repo.approver_states(&row, now).await {
                Ok(Some(states)) => ApprovalRead::Approvers(states),
                Ok(None) => continue,
                Err(error) => {
                    log::error!("reading the approvals of {change_id}: {error:#}");
                    ApprovalRead::Unavailable
                }
            },
            Ok(None) => continue,
            Err(error) => {
                log::error!("reading the change {change_id}: {error:#}");
                ApprovalRead::Unavailable
            }
        };
        approvals.insert(change_id, read);
    }
    approvals
}
