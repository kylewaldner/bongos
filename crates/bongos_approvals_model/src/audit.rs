use chrono::{DateTime, Utc};

use crate::{
    LandedApproval, LandedEvidence, SignedApproval, SignedGrant, SignedProtectedChange,
    WeakerReason,
};

/// The already-computed facts about one landed commit that [`classify`] judges.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditInput {
    /// The evidence recorded for the landing, when there is any.
    pub evidence: Option<LandedEvidence>,
    pub landed_at: DateTime<Utc>,
    /// When approvals started being recorded; `None` when the project has not started.
    pub since: Option<DateTime<Utc>>,
    /// Whether the commit carries the approval format trailer.
    pub has_format_trailer: bool,
    /// Whether the commit's trailer evidence equals the recorded evidence.
    pub trailer_matches_record: bool,
    /// Whether the recorded signatures verified against the trusted approvers.
    pub signatures_verified: bool,
    /// For a grant approval: whether the grant covered the change when it landed.
    pub grant_covered_at_landing: bool,
    /// Whether the landing squashed the approved version with no amendments since.
    pub squashed_without_amendments: bool,
    /// Whether the landed patch id equals the approved one.
    pub patch_id_matches: bool,
    /// Why a verified approval is weaker than one signed on the keyring (confirmed by pairing,
    /// or signed from the debug build's test key store); `None` when it is not.
    pub weaker: Option<WeakerReason>,
    /// For an automatic approval whose line is the unattended-approvals line: whether the
    /// landing's master (its first parent) had the setting on. `None` for any other approval.
    pub unattended_setting: Option<bool>,
}

/// What an audit says about one landed commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LandingState {
    Ok,
    Weaker {
        reason: String,
    },
    Automatic,
    /// An automatic approval by the unattended-approvals setting, which was on at the landing.
    Unattended,
    /// Landed before approvals were recorded.
    PreFeature,
    Failing {
        claimed: String,
        reason: String,
    },
}

pub const OUTSIDE_VERIFIED_PATH: &str = "approval recorded outside the verified path";
pub const EVIDENCE_DIFFERS: &str = "evidence differs from the commit's record";
pub const GRANT_NOT_COVERING: &str = "grant expired, revoked or out of scope at landing";
pub const DIFFERENT_VERSION: &str = "approved a different version";
pub const UNATTENDED_WITHOUT_SETTING: &str = "unattended approval without the setting";

/// Who the evidence says approved, for a failing state's words.
pub fn claimed(evidence: Option<&LandedEvidence>) -> String {
    match evidence.and_then(|evidence| evidence.approval.as_ref()) {
        None => String::new(),
        Some(LandedApproval::Person { rows }) => rows
            .iter()
            .map(|row| match SignedApproval::from_line(row) {
                Ok(signed) => signed.statement.approver,
                // A hand-over proof names its key, not its approver.
                Err(_) => match SignedProtectedChange::from_line(row) {
                    Ok(signed) => format!("the holder of key {}", signed.key_id),
                    Err(_) => "unknown".to_string(),
                },
            })
            .collect::<Vec<_>>()
            .join(", "),
        Some(LandedApproval::Grant { grant, .. }) => match SignedGrant::from_line(grant) {
            Ok(signed) => signed.grant.approver,
            Err(_) => "unknown".to_string(),
        },
        Some(LandedApproval::Automatic { .. }) => "automatic".to_string(),
        Some(LandedApproval::Unsigned { names }) => names.join(", "),
    }
}

/// Classifies one landed commit. A pre-feature state is given only to a commit with no evidence
/// and no format trailer that landed before `since` (or with no `since` at all).
pub fn classify(input: &AuditInput) -> LandingState {
    let failing = |reason: &str| LandingState::Failing {
        claimed: claimed(input.evidence.as_ref()),
        reason: reason.to_string(),
    };
    let before_since = input.since.is_none_or(|since| input.landed_at < since);
    let Some(evidence) = &input.evidence else {
        if !input.has_format_trailer && before_since {
            return LandingState::PreFeature;
        }
        return failing(if input.has_format_trailer {
            EVIDENCE_DIFFERS
        } else {
            OUTSIDE_VERIFIED_PATH
        });
    };
    if !input.has_format_trailer || !input.trailer_matches_record {
        return failing(EVIDENCE_DIFFERS);
    }
    match &evidence.approval {
        None | Some(LandedApproval::Unsigned { .. }) => return failing(OUTSIDE_VERIFIED_PATH),
        Some(LandedApproval::Person { rows }) if rows.is_empty() => {
            return failing(OUTSIDE_VERIFIED_PATH);
        }
        Some(_) if !input.signatures_verified => return failing(OUTSIDE_VERIFIED_PATH),
        Some(LandedApproval::Grant { .. }) if !input.grant_covered_at_landing => {
            return failing(GRANT_NOT_COVERING);
        }
        _ => {}
    }
    if input.squashed_without_amendments && !input.patch_id_matches {
        return failing(DIFFERENT_VERSION);
    }
    if let Some(LandedApproval::Automatic { .. }) = &evidence.approval {
        return match input.unattended_setting {
            None => LandingState::Automatic,
            Some(true) => LandingState::Unattended,
            Some(false) => failing(UNATTENDED_WITHOUT_SETTING),
        };
    }
    if let Some(reason) = input.weaker {
        return LandingState::Weaker {
            reason: reason.text().to_string(),
        };
    }
    LandingState::Ok
}
