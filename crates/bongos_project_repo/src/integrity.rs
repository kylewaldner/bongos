//! Signed person approvals: where the signer and the trusted approvers come from, and what an
//! approval row's signature makes of it at the landing check.
//!
//! The engine never signs. A window registers the signer ([`ApprovalSigners`]); a headless host
//! registers none. Verification reads only [`ApprovalVerifiers`]. A project's repository uses
//! these process-wide sources unless something set its own (the tests do).

use std::collections::HashSet;
use std::sync::Arc;

use anyhow::Context as _;
use bongos_approvals_model::{
    ApprovalSigner, ApprovalStatement, ApprovalView, ApproverState, AuditInput,
    AuthorKind as GrantAuthorKind, Basis, ChangeFacts, Expected, KeyLookup, LandedApproval,
    LandingState, NotCovered, OUTSIDE_VERIFIED_PATH, RowState, SignedApproval, SignedGrant,
    SignedProtectedChange, TrustedApprovers, UnverifiedReason, classify, covers, from_trailer,
    parse_trailer_text, verify_grant, words,
};
use bongos_project_repo_model::AuthorKind;
use bongos_project_repo_model::checks::{APPROVAL_CHECK, ApprovalBasis, CheckOutcome};
use chrono::{DateTime, Utc};
use parking_lot::Mutex;

use crate::approval::HandoffProofCheck;
use crate::changes::{ChangeRow, ChangeState};
use crate::create::{MAIN_BRANCH, ProjectRepo};
use crate::landing::LandingRecord;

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

/// Whether the project pinned a root key (`pinned_root`) and `trusted` has another one (or none).
/// With no pin yet there is nothing to compare.
pub(crate) fn root_changed(
    trusted: Option<&dyn TrustedApprovers>,
    pinned_root: Option<&str>,
) -> bool {
    pinned_root.is_some_and(|pinned| {
        trusted.and_then(|trusted| trusted.root_key_id()).as_deref() != Some(pinned)
    })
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
    if root_changed(trusted, pinned_root) {
        return RowState::Unverified {
            claimed_by: claimed_by.to_string(),
            reason: UnverifiedReason::RootChanged,
        };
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

    /// The root key id of the trusted approvers this project pinned with its first landing that
    /// recorded verified approval evidence. `None` before that landing.
    pub fn pinned_approval_root(&self) -> anyhow::Result<Option<String>> {
        self.read_state(|read| read.meta(APPROVAL_ROOT_KEY_ID_KEY))
    }

    /// Pins `root_key_id` as this project's approvers root, as its first landing that recorded
    /// verified approval evidence would.
    #[cfg(feature = "test-support")]
    pub fn pin_approval_root_for_test(&self, root_key_id: &str) -> anyhow::Result<()> {
        let writer = self.writer_or_error()?;
        writer.transact(|tx| tx.set_meta(APPROVAL_ROOT_KEY_ID_KEY, root_key_id))
    }

    /// [`Self::landed_proof_of`] for the landed change `change_id`: the state `line` would have
    /// as `claimed_by`'s land approval of it, checked as the audit checks it.
    #[cfg(feature = "test-support")]
    pub async fn landed_proof_state_for_test(
        &self,
        change_id: &str,
        line: &str,
        claimed_by: &str,
    ) -> anyhow::Result<RowState> {
        let row = self
            .change(change_id)?
            .with_context(|| format!("there is no change {change_id}"))?;
        let landings = self.read_state(|read| read.landings())?;
        let (_, text) = landings
            .iter()
            .find(|(id, _)| id == change_id)
            .context("the change has no landing record")?;
        let record = toml::from_str::<LandingRecord>(text)?;
        let trusted = self.approval_verifiers();
        let pinned_root = self.read_state(|read| read.meta(APPROVAL_ROOT_KEY_ID_KEY))?;
        self.landed_proof_of(
            (&record.old, &record.commit),
            line,
            Some(claimed_by),
            trusted.as_deref(),
            pinned_root.as_deref(),
            row.updated,
        )
        .await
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

    /// What the views show beside `row` about who approved it, read only (nothing is written).
    /// `None` for an abandoned change: there is nothing to show. A waiting change lists the state of
    /// each approval row of its current author part. A landed one lists what its landing record
    /// holds, verified again against the trusted approvers; a landing with no record of evidence
    /// is pre-feature. An error means the state could not be read: show it as unavailable, never
    /// as approved. `now` is the clock a waiting row's key is checked at.
    pub async fn approver_states(
        &self,
        row: &ChangeRow,
        now: DateTime<Utc>,
    ) -> anyhow::Result<Option<Vec<ApproverState>>> {
        let trusted = self.approval_verifiers();
        let pinned_root = self.read_state(|read| read.meta(APPROVAL_ROOT_KEY_ID_KEY))?;
        let project_id = &self.location.id;
        match row.state {
            ChangeState::Abandoned => Ok(None),
            ChangeState::Open | ChangeState::Requested => {
                let repository = &self.location.repository;
                let tip = self.branch_tip(row).await?;
                let master = self.git.rev_parse(repository, MAIN_BRANCH).await?;
                let part = self.author_part(row, &tip, &master).await?;
                let mut states = Vec::new();
                let mut policy = None;
                for approval in self.approvals(&row.change_id)? {
                    // A grant's row is the landing check's own; it is not a person's approval.
                    if approval.author_patch_id != part.patch_id
                        || approval.basis == ApprovalBasis::Grant
                    {
                        continue;
                    }
                    // A land approval carrying a hand-over proof is judged as the landing check
                    // judges it, under master's rule.
                    if let Some(line) = approval.signed.as_deref()
                        && approval.basis == ApprovalBasis::PersonLand
                        && SignedProtectedChange::from_line(line).is_ok()
                    {
                        if policy.is_none() {
                            policy = Some(self.approval_policy_at(&master).await);
                        }
                        states.push(ApproverState::Row(
                            self.handoff_proof_state(
                                row,
                                line,
                                &approval.name,
                                policy.as_ref(),
                                now,
                            )
                            .await?,
                        ));
                        continue;
                    }
                    let expected = Expected {
                        project_id: project_id.clone(),
                        change_id: row.change_id.clone(),
                        author_patch_id: part.patch_id.clone(),
                        basis: statement_basis(approval.basis),
                    };
                    states.push(ApproverState::Row(row_state(
                        approval.signed.as_deref(),
                        &approval.name,
                        &approval.amend_patch_id,
                        now,
                        trusted.as_deref(),
                        pinned_root.as_deref(),
                        &expected,
                    )));
                }
                Ok(Some(states))
            }
            ChangeState::Landed => self
                .landed_approver_states(row, trusted.as_deref(), pinned_root.as_deref())
                .await
                .map(Some),
        }
    }

    /// The approvers of the landed change `row`, from its landing record. Everything a signed
    /// line or grant is checked against comes from this repository, never from the line itself:
    /// the project is this one, the change is `row`'s, the author part and amendments are the
    /// ones the landing's approval check passed on the landed tree, and keys are checked at the
    /// landing time the engine wrote.
    async fn landed_approver_states(
        &self,
        row: &ChangeRow,
        trusted: Option<&dyn TrustedApprovers>,
        pinned_root: Option<&str>,
    ) -> anyhow::Result<Vec<ApproverState>> {
        let landed_at = row.updated;
        let landings = self.read_state(|read| read.landings())?;
        let record = landings
            .iter()
            .find(|(id, _)| *id == row.change_id)
            .map(|(_, text)| {
                toml::from_str::<LandingRecord>(text)
                    .with_context(|| format!("reading the landing {}", row.change_id))
            })
            .transpose()?;
        // No landing record, or one with no evidence text: pre-feature only when it landed
        // before evidence started being recorded, as the audit classifies it. A text that does
        // not read is an error, never "no approval".
        let Some(text) = record.as_ref().and_then(|record| record.evidence.as_ref()) else {
            return Ok(vec![self.without_evidence(landed_at)?]);
        };
        let evidence = from_trailer(&parse_trailer_text(text)).map_err(|error| {
            anyhow::anyhow!(
                "the approval evidence of {} cannot be read: {error}",
                row.change_id
            )
        })?;
        let unverified = |claimed_by: String, reason| {
            ApproverState::Row(RowState::Unverified { claimed_by, reason })
        };
        let outside = |claimed: &str| ApproverState::Unverified {
            claimed: claimed.to_string(),
            reason: OUTSIDE_VERIFIED_PATH.to_string(),
        };
        let mut states = Vec::new();
        match evidence.approval {
            // An automatic approval is the audit's "automatic", not a person's approval: there
            // is no approver to list.
            Some(LandedApproval::Automatic { .. }) => {}
            None => states.push(outside("")),
            Some(LandedApproval::Person { rows }) if rows.is_empty() => states.push(outside("")),
            Some(LandedApproval::Unsigned { names }) => {
                states.extend(
                    names
                        .iter()
                        .map(|name| ApproverState::Row(RowState::unsigned(name))),
                );
            }
            Some(LandedApproval::Person { rows }) => {
                let parts = self.approved_parts(row).await?;
                for line in rows {
                    if SignedProtectedChange::from_line(&line).is_ok() {
                        let record = record.as_ref().context("a landing with evidence")?;
                        states.push(ApproverState::Row(
                            self.landed_proof_state(
                                row,
                                record,
                                &line,
                                &parts,
                                trusted,
                                pinned_root,
                            )
                            .await?,
                        ));
                        continue;
                    }
                    let Ok(signed) = SignedApproval::from_line(&line) else {
                        states.push(unverified(
                            "unknown".to_string(),
                            UnverifiedReason::SignatureMismatch,
                        ));
                        continue;
                    };
                    let statement = &signed.statement;
                    // The statement must name an author part the landing approved; its own
                    // fields choose nothing else.
                    let Some((author_patch_id, amend_patch_id)) =
                        parts.iter().find(|(author, amend)| {
                            *author == statement.author_patch_id
                                && *amend == statement.amend_patch_id
                        })
                    else {
                        states.push(unverified(
                            statement.approver.clone(),
                            UnverifiedReason::OtherChange,
                        ));
                        continue;
                    };
                    let expected = Expected {
                        project_id: self.location.id.clone(),
                        change_id: row.change_id.clone(),
                        author_patch_id: author_patch_id.clone(),
                        basis: statement.basis,
                    };
                    states.push(ApproverState::Row(row_state(
                        Some(&line),
                        &statement.approver,
                        amend_patch_id,
                        landed_at,
                        trusted,
                        pinned_root,
                        &expected,
                    )));
                }
            }
            Some(LandedApproval::Grant { grant, .. }) => {
                states.push(match SignedGrant::from_line(&grant) {
                    Err(_) => {
                        unverified("unknown".to_string(), UnverifiedReason::SignatureMismatch)
                    }
                    Ok(signed) => self.landed_grant_state(row, &signed, trusted, pinned_root),
                });
            }
        }
        Ok(states)
    }

    /// The state of `line`, a hand-over proof the landing `record` of `row` recorded as a person
    /// row: it must be the line of one of the change's land approvals whose author part the
    /// landing approved (`parts`), and verify as that approver's ([`Self::landed_proof_of`]).
    async fn landed_proof_state(
        &self,
        row: &ChangeRow,
        record: &LandingRecord,
        line: &str,
        parts: &[(String, String)],
        trusted: Option<&dyn TrustedApprovers>,
        pinned_root: Option<&str>,
    ) -> anyhow::Result<RowState> {
        let approvals = self.approvals(&row.change_id)?;
        let claimed_by = approvals
            .iter()
            .find(|approval| {
                approval.basis == ApprovalBasis::PersonLand
                    && approval.signed.as_deref() == Some(line)
                    && parts.iter().any(|(author, amend)| {
                        *author == approval.author_patch_id && *amend == approval.amend_patch_id
                    })
            })
            .map(|approval| approval.name.as_str());
        self.landed_proof_of(
            (&record.old, &record.commit),
            line,
            claimed_by,
            trusted,
            pinned_root,
            row.updated,
        )
        .await
    }

    /// The state of `line`, a hand-over proof a landing from `old` to `commit` at `landed_at`
    /// recorded as the land approval of `claimed_by` (`None`: no land approval of the change
    /// carries it, so it is unverified): it must verify as that approver's for the change the
    /// landing put on master, under the `[approval]` rule master had then, with keys checked at
    /// the landing time ([`ProjectRepo::handoff_proof_between`]).
    pub(crate) async fn landed_proof_of(
        &self,
        (old, commit): (&str, &str),
        line: &str,
        claimed_by: Option<&str>,
        trusted: Option<&dyn TrustedApprovers>,
        pinned_root: Option<&str>,
        landed_at: DateTime<Utc>,
    ) -> anyhow::Result<RowState> {
        let Some(claimed_by) = claimed_by else {
            return Ok(RowState::Unverified {
                claimed_by: "unknown".to_string(),
                reason: UnverifiedReason::OtherChange,
            });
        };
        let policy = self.approval_policy_at(old).await;
        self.handoff_proof_between(
            HandoffProofCheck {
                base: old,
                tip: commit,
                line,
                claimed_by,
                trusted,
                pinned_root,
                policy: Some(&policy),
                landed: true,
            },
            landed_at,
        )
        .await
    }

    /// The state of a landing that recorded no evidence at `landed_at`: pre-feature before the
    /// project started recording evidence (or when it never did), else an approval recorded
    /// outside the verified path. The same classification as the audit's.
    fn without_evidence(&self, landed_at: DateTime<Utc>) -> anyhow::Result<ApproverState> {
        let since = self
            .read_state(|read| read.meta(APPROVAL_INTEGRITY_SINCE_KEY))?
            .map(|text| {
                DateTime::parse_from_rfc3339(&text)
                    .map(|since| since.with_timezone(&Utc))
                    .with_context(|| format!("reading when approval evidence started ({text})"))
            })
            .transpose()?;
        let state = classify(&AuditInput {
            evidence: None,
            landed_at,
            since,
            has_format_trailer: false,
            trailer_matches_record: false,
            signatures_verified: false,
            grant_covered_at_landing: false,
            squashed_without_amendments: false,
            patch_id_matches: false,
            weaker: None,
            unattended_setting: None,
        });
        Ok(match state {
            LandingState::PreFeature => ApproverState::PreFeature,
            LandingState::Failing { claimed, reason } => {
                ApproverState::Unverified { claimed, reason }
            }
            // A landing without evidence is never ok; nothing else is classified for it.
            _ => ApproverState::Unverified {
                claimed: String::new(),
                reason: OUTSIDE_VERIFIED_PATH.to_string(),
            },
        })
    }

    /// The author parts (author patch id, amendments' patch id) the approval check of the landed
    /// change `row` passed on the tree that landed; empty when there is none.
    async fn approved_parts(&self, row: &ChangeRow) -> anyhow::Result<Vec<(String, String)>> {
        let Some(commit) = row.commit.as_deref() else {
            return Ok(Vec::new());
        };
        let tree = self.git.tree_of(&self.location.repository, commit).await?;
        Ok(self
            .check_results_on(&row.change_id, &tree)?
            .into_iter()
            .filter(|result| {
                result.check == APPROVAL_CHECK && matches!(result.outcome, CheckOutcome::Pass)
            })
            .filter_map(|result| {
                let mut ids = result.stamp.split_whitespace();
                let author = ids.next()?.to_string();
                let amend = ids.next().unwrap_or_default().to_string();
                Some((author, amend))
            })
            .collect())
    }

    /// The state of the signed grant a landed change `row` recorded: verified only when the
    /// trusted approvers have the pinned root, its signature verifies, its key was not retired
    /// by the landing, and it covered this change of this project when it landed.
    fn landed_grant_state(
        &self,
        row: &ChangeRow,
        signed: &SignedGrant,
        trusted: Option<&dyn TrustedApprovers>,
        pinned_root: Option<&str>,
    ) -> ApproverState {
        let landed_at = row.updated;
        let approver = signed.grant.approver.clone();
        let unverified = |reason| {
            ApproverState::Row(RowState::Unverified {
                claimed_by: approver.clone(),
                reason,
            })
        };
        if root_changed(trusted, pinned_root) {
            return unverified(UnverifiedReason::RootChanged);
        }
        let Some(trusted) = trusted else {
            return unverified(UnverifiedReason::UnknownKey);
        };
        if let Err(reason) = verify_grant(signed, trusted) {
            return unverified(reason);
        }
        if let KeyLookup::Retired { retired_at, .. } =
            trusted.lookup(&signed.grant.key_id, landed_at)
            && retired_at <= landed_at
        {
            return unverified(UnverifiedReason::KeyRetired);
        }
        let not_covered = |reason: &str| ApproverState::Unverified {
            claimed: approver.clone(),
            reason: reason.to_string(),
        };
        // An author of no kind a grant can name is covered by no class grant.
        let author_kind = match row.author.kind() {
            AuthorKind::Person | AuthorKind::PersonClaimed => Some(GrantAuthorKind::Person),
            AuthorKind::Agent | AuthorKind::Workflow | AuthorKind::Healer => {
                Some(GrantAuthorKind::Agent)
            }
            AuthorKind::Unattributed => None,
        };
        let Some(author_kind) = author_kind else {
            return not_covered(NotCovered::OtherAuthorKind.text());
        };
        // The change's task path is not kept with a landed change, so a grant limited to a task
        // covers nothing here; revocations are not recorded yet.
        let facts = ChangeFacts {
            project_id: self.location.id.clone(),
            change_id: row.change_id.clone(),
            author_kind,
            task_path: Vec::new(),
        };
        match covers(&signed.grant, &facts, landed_at, &HashSet::new()) {
            Ok(()) => ApproverState::Grant { approver },
            Err(reason) => not_covered(reason.text()),
        }
    }

    /// Pins `root_key_id` as the project's approvers root, after the person re-enrolled the root
    /// of the trusted approvers from `previous`: only a project whose pin is `previous` (its
    /// first landing with evidence pinned one) is changed, in one state transaction; a project
    /// pinned to any other root keeps it. Returns whether the pin changed. Fails when this
    /// process does not hold the project's writer.
    pub fn repin_approval_root(&self, previous: &str, root_key_id: &str) -> anyhow::Result<bool> {
        let writer = self.writer_or_error()?;
        writer.transact(|tx| match tx.meta(APPROVAL_ROOT_KEY_ID_KEY)? {
            Some(pinned) if pinned == previous && pinned != root_key_id => {
                tx.set_meta(APPROVAL_ROOT_KEY_ID_KEY, root_key_id)?;
                Ok(true)
            }
            _ => Ok(false),
        })
    }
}

#[cfg(test)]
mod pinned_root_tests {
    use bongos_approvals_model::{key_id, public_key};
    use bongos_project_repo_model::Author;
    use futures::executor::block_on;
    use tempfile::TempDir;

    use crate::approval_tests::{commit, engine_request};
    use crate::test_support::{
        add_task, bare_fixture_project, keyboard, landed, new_copy, start, test_key,
    };

    #[test]
    fn the_pinned_approval_root_is_the_first_evidence_landings_root() {
        let root = TempDir::new().unwrap();
        let repo = bare_fixture_project(&root);
        assert_eq!(repo.pinned_approval_root().unwrap(), None);

        let agent = Author::agent("chat 1");
        let copy = new_copy(&repo, "amber-otter-0001", &agent);
        add_task(&copy, "alpha", "alpha-1");
        commit(&repo, &copy, "add alpha");
        block_on(repo.approve(&copy.change_id, keyboard(), start())).unwrap();
        landed(
            block_on(repo.land_now(&copy.change_id, engine_request("land it", &agent), start()))
                .unwrap(),
        );

        let test_root = key_id(&public_key(test_key()).unwrap());
        assert_eq!(repo.pinned_approval_root().unwrap(), Some(test_root));
    }
}
