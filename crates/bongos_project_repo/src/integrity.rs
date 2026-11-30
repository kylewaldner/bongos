//! Signed person approvals: where the signer and the trusted approvers come from, and what an
//! approval row's signature makes of it at the landing check.
//!
//! The engine never signs. A window registers the signer ([`ApprovalSigners`]); a headless host
//! registers none. Verification reads only [`ApprovalVerifiers`]. A project's repository uses
//! these process-wide sources unless something set its own (the tests do).

use std::sync::Arc;

use bongos_approvals_model::{
    ApprovalSigner, ApprovalStatement, ApprovalView, Basis, Expected, KeyLookup, RowState,
    SignedApproval, TrustedApprovers, UnverifiedReason, words,
};
use bongos_project_repo_model::checks::ApprovalBasis;
use chrono::{DateTime, Utc};
use parking_lot::Mutex;

use crate::create::ProjectRepo;

/// The `meta` key of when the project's landings started recording verified approval evidence
/// (RFC 3339). Written once, by the first such landing, and never changed.
pub(crate) const APPROVAL_INTEGRITY_SINCE_KEY: &str = "approval_integrity_since";
/// The `meta` key of the root key id of the trusted approvers, pinned with
/// [`APPROVAL_INTEGRITY_SINCE_KEY`].
pub(crate) const APPROVAL_ROOT_KEY_ID_KEY: &str = "approval_root_key_id";

static GLOBAL_SIGNER: Mutex<Option<Arc<dyn ApprovalSigner>>> = Mutex::new(None);
static GLOBAL_VERIFIERS: Mutex<Option<Arc<dyn TrustedApprovers>>> = Mutex::new(None);

/// The signer of person approvals in this process: registered by a window, never by a headless
/// host.
pub struct ApprovalSigners;

impl ApprovalSigners {
    pub fn set(signer: Arc<dyn ApprovalSigner>) {
        *GLOBAL_SIGNER.lock() = Some(signer);
    }

    pub fn get() -> Option<Arc<dyn ApprovalSigner>> {
        GLOBAL_SIGNER.lock().clone()
    }
}

/// The trusted approvers the landing check verifies approval rows against.
pub struct ApprovalVerifiers;

impl ApprovalVerifiers {
    pub fn set(trusted: Arc<dyn TrustedApprovers>) {
        *GLOBAL_VERIFIERS.lock() = Some(trusted);
    }

    pub fn get() -> Option<Arc<dyn TrustedApprovers>> {
        GLOBAL_VERIFIERS.lock().clone()
    }

    #[cfg(test)]
    pub(crate) fn clear() {
        *GLOBAL_VERIFIERS.lock() = None;
    }
}

/// One project's sources, each `None` while it uses the process-wide one.
#[derive(Default)]
pub(crate) struct IntegritySources {
    /// `Some(None)`: this project has no signer whatever the process registered.
    pub(crate) signer: Option<Option<Arc<dyn ApprovalSigner>>>,
    pub(crate) verifiers: Option<Arc<dyn TrustedApprovers>>,
    /// The `approval_integrity.enforce` setting as the last landing with an app read it.
    pub(crate) enforce_setting: bool,
    /// Overrides the setting.
    pub(crate) enforce: Option<bool>,
}

/// Approving needs a person's signature and this process cannot make one: no signer is
/// registered, or it has no approval key store. No row was written. The statement is what the
/// person would sign, for a caller that gets it signed elsewhere (by pairing).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("approving needs a signature with the person's approval key, and this machine has none")]
pub struct NeedsSignature {
    pub statement: ApprovalStatement,
}

/// The statement basis of a person approval row.
pub(crate) fn statement_basis(basis: ApprovalBasis) -> Basis {
    match basis {
        ApprovalBasis::PersonEdit => Basis::Edit,
        ApprovalBasis::PersonLand => Basis::Land,
        ApprovalBasis::PersonApprove => Basis::Approve,
        ApprovalBasis::Grant => Basis::Grant,
    }
}

/// Whether `signed` is about the same approval as `statement`: project, change, author part,
/// amendments, branch tip, basis and approver.
pub(crate) fn same_approval(signed: &ApprovalStatement, statement: &ApprovalStatement) -> bool {
    signed.project_id == statement.project_id
        && signed.change_id == statement.change_id
        && signed.author_patch_id == statement.author_patch_id
        && signed.amend_patch_id == statement.amend_patch_id
        && signed.commit == statement.commit
        && signed.basis == statement.basis
        && signed.approver == statement.approver
}

/// The state of an approval row: its signed line verified against `trusted`, for `expected` and
/// the row's amendments (`amend_patch_id`, which the signed statement must name too). The row's
/// fields and the statement's own time are not signed or are the signer's choice, so a key
/// retired by `now` (the landing check's clock) does not verify either. Once the project pinned a
/// root key (`pinned_root`), trusted approvers with another root verify nothing: every row is
/// "root changed". With no pin yet there is nothing to compare.
pub(crate) fn row_state(
    line: Option<&str>,
    claimed_by: &str,
    amend_patch_id: &str,
    now: DateTime<Utc>,
    trusted: Option<&dyn TrustedApprovers>,
    pinned_root: Option<&str>,
    expected: &Expected,
) -> RowState {
    if let Some(pinned) = pinned_root {
        let root = trusted.and_then(|trusted| trusted.root_key_id());
        if root.as_deref() != Some(pinned) {
            return RowState::Unverified {
                claimed_by: claimed_by.to_string(),
                reason: UnverifiedReason::RootChanged,
            };
        }
    }
    let Some(trusted) = trusted else {
        return match line {
            None => RowState::unsigned(claimed_by),
            Some(_) => RowState::Unverified {
                claimed_by: claimed_by.to_string(),
                reason: UnverifiedReason::UnknownKey,
            },
        };
    };
    let state = bongos_approvals_model::verify_line(line, claimed_by, trusted, expected);
    if matches!(state, RowState::Unverified { .. }) {
        return state;
    }
    let Some(signed) = line.and_then(|line| SignedApproval::from_line(line).ok()) else {
        return state;
    };
    if signed.statement.amend_patch_id != amend_patch_id {
        return RowState::Unverified {
            claimed_by: claimed_by.to_string(),
            reason: UnverifiedReason::OtherChange,
        };
    }
    match trusted.lookup(&signed.statement.key_id, now) {
        KeyLookup::Retired { retired_at, .. } if retired_at <= now => RowState::Unverified {
            claimed_by: claimed_by.to_string(),
            reason: UnverifiedReason::KeyRetired,
        },
        _ => state,
    }
}

/// The words of a row that does not count, as a waiting reason.
pub(crate) fn not_counted_reason(state: &RowState) -> String {
    match state {
        RowState::Weaker {
            approver, reason, ..
        } => format!(
            "the approval by {approver} has weaker verification ({reason}), which the \
             project's policy refuses"
        ),
        _ => words(&ApprovalView::Row { state }).0,
    }
}

impl ProjectRepo {
    /// The signer person approvals of this project are signed with.
    pub(crate) fn approval_signer(&self) -> Option<Arc<dyn ApprovalSigner>> {
        match &self.engine.integrity.lock().signer {
            Some(signer) => signer.clone(),
            None => ApprovalSigners::get(),
        }
    }

    /// The trusted approvers this project's approval rows are verified against.
    pub(crate) fn approval_verifiers(&self) -> Option<Arc<dyn TrustedApprovers>> {
        let local = self.engine.integrity.lock().verifiers.clone();
        local.or_else(ApprovalVerifiers::get)
    }

    /// Whether only verified approval rows count (`approval_integrity.enforce`).
    pub fn approval_integrity_enforced(&self) -> bool {
        let sources = self.engine.integrity.lock();
        sources.enforce.unwrap_or(sources.enforce_setting)
    }

    /// Makes this project's approvals use `signer` instead of the process's (`None`: no signer).
    pub fn set_approval_signer(&self, signer: Option<Arc<dyn ApprovalSigner>>) {
        self.engine.integrity.lock().signer = Some(signer);
    }

    /// Makes this project's landing check verify against `trusted` instead of the process's.
    pub fn set_approval_verifiers(&self, trusted: Arc<dyn TrustedApprovers>) {
        self.engine.integrity.lock().verifiers = Some(trusted);
    }

    /// Makes this project's landing check verify against the process's trusted approvers again.
    #[cfg(test)]
    pub(crate) fn use_process_verifiers(&self) {
        self.engine.integrity.lock().verifiers = None;
    }

    /// Overrides the `approval_integrity.enforce` setting for this project.
    pub fn set_approval_integrity_enforced(&self, enforce: bool) {
        self.engine.integrity.lock().enforce = Some(enforce);
    }

    /// Reads the `approval_integrity.enforce` setting, when the app has it.
    pub(crate) fn read_integrity_setting(&self, cx: &gpui::App) {
        use ::settings::Settings as _;
        if let Some(settings) = crate::settings::ApprovalIntegritySettings::try_get(cx) {
            self.engine.integrity.lock().enforce_setting = settings.enforce;
        }
    }
}
