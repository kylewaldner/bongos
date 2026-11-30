//! How a change row and a history entry show who approved it. Pure functions over the approval
//! states already read; nothing here reads a file or touches the UI. The landing view and the
//! history both call [`approver_lines`], so they use one set of words.

use std::collections::HashMap;

use bongos_approvals_model::{ApprovalView, RowState, Tone, words};

/// What was read about one approver of a change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApproverState {
    Row(RowState),
    /// A row written from the person's earlier grant that verified.
    Grant {
        approver: String,
    },
    /// Landed before approvals were signed.
    PreFeature,
}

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
    let Some(read) = read else {
        return String::new();
    };
    let lines = approver_lines(read);
    if lines.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = lines
        .iter()
        .map(|line| {
            if line.check_mark {
                format!("\u{2713} {}", line.text)
            } else {
                line.text.clone()
            }
        })
        .collect();
    format!(" [{}]", parts.join("; "))
}

/// A history entry's label with its approvers, the same words as the landing view.
pub fn history_label_with_approvals(label: &str, read: Option<&ApprovalRead>) -> String {
    format!("{label}{}", approvers_suffix(read))
}

/// Approvals by change id, as read when the listing was built.
pub type ApprovalsByChange = HashMap<String, ApprovalRead>;
