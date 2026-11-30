//! The approval history walk: every landing of a project judged again from one consistent read
//! of its state store (landed changes, landing records, approval rows, grants and their
//! revocations, when evidence started) and one batched read of the commits they landed.
//!
//! The read is a reader of its own on the store, never the writer, so the walk runs beside a
//! writer of this or another process; a landing that commits after the read is not in it. Each
//! landing is judged at its own landing time, against the trusted approvers' root its evidence
//! names, and classified by [`classify`]. Nothing is written.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context as _, Result};
use bongos_approvals_model::{
    ApproverState, AuditInput, AuthorKind as GrantAuthorKind, ChangeFacts, EVIDENCE_DIFFERS,
    Expected, GRANT_NOT_COVERING, LandedApproval, LandedEvidence, LandingState, RowState,
    SignedApproval, SignedGrant, TrustedApprovers, UnverifiedReason, WeakerReason, claimed,
    classify, covers, from_trailer, has_format_trailer, parse_trailer_text, verify_grant,
};
use bongos_project_repo_model::parse_trailers;
use chrono::{DateTime, Utc};

use crate::approval::ApprovalRecord;
use crate::changes::{ChangeRow, ChangeState};
use crate::create::ProjectRepo;
use crate::grants::{APPROVAL_GRANTS_NAMESPACE, grant_kind, key_retired_by, read_grants};
use crate::integrity::{
    APPROVAL_INTEGRITY_SINCE_KEY, APPROVAL_ROOT_KEY_ID_KEY, root_changed, row_state,
};
use crate::landing::LandingRecord;
use crate::state::{StateRead, StateStore};

/// The failing reason of a landing whose commit could not be read.
pub const COULD_NOT_READ_COMMIT: &str = "could not read the commit";

/// How many landings are judged between two progress reports.
pub const AUDIT_PROGRESS_EVERY: usize = 50;

/// What the walk says about one landing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditedLanding {
    pub change_id: String,
    /// The commit the landing put on `main`; empty when the store names none.
    pub commit: String,
    pub landed_at: DateTime<Utc>,
    pub state: LandingState,
    /// Each approver the evidence lists, with its state, in the evidence's order.
    pub approvers: Vec<ApproverState>,
}

/// The result of [`ProjectRepo::verify_approvals`]: each landing judged, oldest first, and the
/// counts by state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApprovalAudit {
    pub landings: Vec<AuditedLanding>,
    pub checked: usize,
    pub failing: usize,
    pub weaker: usize,
    pub automatic: usize,
    pub pre_feature: usize,
    /// The walk was cancelled before its last landing: `landings` holds those judged before.
    pub cancelled: bool,
}

impl ApprovalAudit {
    fn push(&mut self, landing: AuditedLanding) {
        self.checked += 1;
        match landing.state {
            LandingState::Ok => {}
            LandingState::Weaker { .. } => self.weaker += 1,
            LandingState::Automatic => self.automatic += 1,
            LandingState::PreFeature => self.pre_feature += 1,
            LandingState::Failing { .. } => self.failing += 1,
        }
        self.landings.push(landing);
    }

    /// One line: how many approvals were checked, then each nonzero count.
    pub fn summary(&self) -> String {
        let mut line = format!(
            "checked {} approval{}",
            self.checked,
            if self.checked == 1 { "" } else { "s" }
        );
        for (count, words) in [
            (self.failing, "failing"),
            (self.weaker, "weaker"),
            (self.automatic, "automatic"),
            (self.pre_feature, "pre-feature"),
        ] {
            if count > 0 {
                line.push_str(&format!(", {count} {words}"));
            }
        }
        if self.cancelled {
            line.push_str(" (cancelled)");
        }
        line
    }
}

/// One landing as the store's read holds it.
struct StoredLanding {
    row: ChangeRow,
    commit: String,
    /// The commit `main` was at before the landing; empty when there is no landing record.
    old: String,
    /// `Err` when a landing record or its evidence text is there but does not read.
    evidence: Result<Option<LandedEvidence>, ()>,
    /// Whether the landing record says it squashed; `None` for an older record or none.
    squash: Option<bool>,
    /// The approval rows of the change that read.
    approvals: Vec<ApprovalRecord>,
    generation: u64,
}

/// Everything the walk reads from the store, from one read.
struct AuditSnapshot {
    landings: Vec<StoredLanding>,
    grants: Vec<SignedGrant>,
    /// Revoked grant ids with when they were revoked (`None`: at any time).
    revocations: Vec<(String, Option<DateTime<Utc>>)>,
    since: Option<DateTime<Utc>>,
    pinned_root: Option<String>,
}

/// What the evidence's approval comes to, before classification.
#[derive(Default)]
struct Judged {
    signatures_verified: bool,
    grant_covered: bool,
    paired: bool,
    /// The (author patch id, amendments' patch id) of each approved version the evidence names.
    approved: Vec<(String, String)>,
    approvers: Vec<ApproverState>,
}

fn time(text: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .map(|at| at.with_timezone(&Utc))
        .with_context(|| format!("reading when approval evidence started ({text})"))
}

fn read_snapshot(read: &StateRead) -> Result<AuditSnapshot> {
    // Newest first: the first record of a change is its current one.
    let mut records = std::collections::HashMap::new();
    for (change_id, text) in read.landings()? {
        records.entry(change_id).or_insert(text);
    }
    let mut landings = Vec::new();
    for row in read.changes()? {
        if row.state != ChangeState::Landed {
            continue;
        }
        let record = records
            .get(&row.change_id)
            .map(|text| toml::from_str::<LandingRecord>(text).map_err(drop))
            .transpose();
        let evidence = record.as_ref().map_err(|_| ()).and_then(|record| {
            match record
                .as_ref()
                .and_then(|record| record.evidence.as_deref())
            {
                None => Ok(None),
                Some(text) => from_trailer(&parse_trailer_text(text))
                    .map(Some)
                    .map_err(drop),
            }
        });
        let record = record.ok().flatten();
        let approvals = read
            .approvals(&row.change_id)?
            .iter()
            .filter_map(|text| toml::from_str::<ApprovalRecord>(text).ok())
            .collect();
        landings.push(StoredLanding {
            commit: record
                .as_ref()
                .map(|record| record.commit.clone())
                .or_else(|| row.commit.clone())
                .unwrap_or_default(),
            old: record
                .as_ref()
                .map(|record| record.old.clone())
                .unwrap_or_default(),
            generation: record.as_ref().map_or(0, |record| record.generation),
            squash: record.as_ref().and_then(|record| record.squash),
            evidence,
            approvals,
            row,
        });
    }
    landings.sort_by(|a, b| {
        (a.row.updated, a.generation, &a.row.change_id).cmp(&(
            b.row.updated,
            b.generation,
            &b.row.change_id,
        ))
    });
    let (grants, revocations) = read_grants(read.kv(APPROVAL_GRANTS_NAMESPACE).scan("")?);
    Ok(AuditSnapshot {
        landings,
        grants,
        revocations,
        since: read
            .meta(APPROVAL_INTEGRITY_SINCE_KEY)?
            .as_deref()
            .map(time)
            .transpose()?,
        pinned_root: read.meta(APPROVAL_ROOT_KEY_ID_KEY)?,
    })
}

/// The message of a raw commit object, `None` when it is not one.
fn commit_message(object: Vec<u8>) -> Option<String> {
    let text = String::from_utf8_lossy(&object).into_owned();
    if !text.starts_with("tree ") {
        return None;
    }
    Some(
        text.split_once("\n\n")
            .map(|(_, message)| message.to_string())
            .unwrap_or_default(),
    )
}

impl ProjectRepo {
    /// Walks every landing in the store, oldest first, and judges its approval again: the
    /// evidence its record holds against the trailers its commit carries, the signatures against
    /// the trusted approvers at the landing's time, a grant against the grants and revocations as
    /// they stood when it landed, and a squashed landing's patch id against the approved
    /// version's. `progress` hears (judged, total) every [`AUDIT_PROGRESS_EVERY`] landings;
    /// `cancel`, read between landings, stops the walk with what it judged so far. An error
    /// means the store could not be read.
    pub async fn verify_approvals(
        &self,
        progress: impl FnMut(usize, usize),
        cancel: &AtomicBool,
    ) -> Result<ApprovalAudit> {
        self.verify_approvals_every(AUDIT_PROGRESS_EVERY, progress, cancel)
            .await
    }

    /// [`Self::verify_approvals`], reporting progress every `every` landings.
    pub(crate) async fn verify_approvals_every(
        &self,
        every: usize,
        mut progress: impl FnMut(usize, usize),
        cancel: &AtomicBool,
    ) -> Result<ApprovalAudit> {
        let reader = StateStore::open_reader(&self.location)?;
        let snapshot = reader.read(read_snapshot)?;
        drop(reader);
        let trusted = self.approval_verifiers();
        let commits: Vec<String> = snapshot
            .landings
            .iter()
            .map(|landing| landing.commit.clone())
            .collect();
        // One git call for every landed commit; a commit it cannot read fails its landing only.
        let messages: Vec<Option<String>> = match self
            .git
            .cat_file_batch(&self.location.repository, &commits)
            .await
        {
            Ok(objects) => objects
                .into_iter()
                .map(|object| object.and_then(commit_message))
                .collect(),
            Err(error) => {
                log::error!("reading the landed commits for the approval audit: {error}");
                vec![None; commits.len()]
            }
        };
        let total = snapshot.landings.len();
        let mut audit = ApprovalAudit::default();
        for (index, (landing, message)) in snapshot.landings.iter().zip(messages).enumerate() {
            if cancel.load(Ordering::SeqCst) {
                audit.cancelled = true;
                break;
            }
            let audited = self
                .audit_landing(&snapshot, landing, message.as_deref(), trusted.as_deref())
                .await;
            audit.push(audited);
            if (index + 1) % every.max(1) == 0 {
                progress(index + 1, total);
            }
        }
        Ok(audit)
    }

    async fn audit_landing(
        &self,
        snapshot: &AuditSnapshot,
        landing: &StoredLanding,
        message: Option<&str>,
        trusted: Option<&dyn TrustedApprovers>,
    ) -> AuditedLanding {
        // The landing transaction sets the row's `updated` to the landing time, so the row
        // carries it and the landing record need not.
        let landed_at = landing.row.updated;
        let entry = |state, approvers| AuditedLanding {
            change_id: landing.row.change_id.clone(),
            commit: landing.commit.clone(),
            landed_at,
            state,
            approvers,
        };
        let Ok(evidence) = &landing.evidence else {
            let state = LandingState::Failing {
                claimed: String::new(),
                reason: EVIDENCE_DIFFERS.to_string(),
            };
            return entry(state, Vec::new());
        };
        let could_not_read = || LandingState::Failing {
            claimed: claimed(evidence.as_ref()),
            reason: COULD_NOT_READ_COMMIT.to_string(),
        };
        let Some(message) = message else {
            return entry(could_not_read(), Vec::new());
        };
        let trailers = parse_trailers(message);
        let format_trailer = has_format_trailer(&trailers);
        let matches = |evidence: &LandedEvidence| from_trailer(&trailers).as_ref() == Ok(evidence);
        // Only a squashed landing writes the evidence trailers into the commit it makes, so a
        // record that says it squashed needs them there, matching. A record from before the
        // record said so is told apart by the trailers alone.
        let squashed = landing.squash.unwrap_or(format_trailer);
        let (has_format_trailer, trailer_matches_record) = match (landing.squash, evidence) {
            (Some(true), Some(evidence)) => (format_trailer, matches(evidence)),
            // A landing without squash lands the branch's own commits, which carry no evidence:
            // its record is all there is to judge.
            (Some(false), Some(_)) => (true, true),
            (None, Some(_))
                if !trailers.iter().any(|(key, _)| {
                    key.starts_with("Bongos-Approval") || key.starts_with("Bongos-Approvers")
                }) =>
            {
                (true, true)
            }
            (None, Some(evidence)) => (format_trailer, matches(evidence)),
            (_, None) => (format_trailer, false),
        };
        let judged = match evidence {
            Some(evidence) => self.judge(snapshot, landing, evidence, trusted),
            None => Judged::default(),
        };
        // The patch id is checked again only for a squashed landing: a landing without squash
        // may land several commits, one per approved part, which one patch id of the whole
        // landing cannot be compared with. So an older record without trailers is not checked.
        let squashed_without_amendments = squashed
            && landing.row.amend_commits.is_empty()
            && !judged.approved.is_empty()
            && judged.approved.iter().all(|(_, amend)| amend.is_empty());
        let patch_id_matches = if squashed_without_amendments {
            match self
                .git
                .patch_id(&self.location.repository, &landing.old, &landing.commit)
                .await
            {
                Ok(landed) => judged.approved.iter().all(|(author, _)| *author == landed),
                Err(error) => {
                    log::error!(
                        "reading the patch id of {} for the approval audit: {error}",
                        landing.commit
                    );
                    return entry(could_not_read(), judged.approvers);
                }
            }
        } else {
            true
        };
        let state = classify(&AuditInput {
            evidence: evidence.clone(),
            landed_at,
            since: snapshot.since,
            has_format_trailer,
            trailer_matches_record,
            signatures_verified: judged.signatures_verified,
            grant_covered_at_landing: judged.grant_covered,
            squashed_without_amendments,
            patch_id_matches,
            paired: judged.paired,
        });
        entry(state, judged.approvers)
    }

    /// Judges the approval `evidence` records for `landing` at its landing time.
    fn judge(
        &self,
        snapshot: &AuditSnapshot,
        landing: &StoredLanding,
        evidence: &LandedEvidence,
        trusted: Option<&dyn TrustedApprovers>,
    ) -> Judged {
        // The evidence's root must be the one the project pinned, and the trusted approvers'.
        // Only the root key id is compared: the approvers fingerprint is of the trusted entries
        // as they were at landing, which a later approver added or retired changes, and the
        // entries of that time are not kept to compute it from.
        let root_moved = snapshot
            .pinned_root
            .as_deref()
            .is_some_and(|pinned| pinned != evidence.root_key_id)
            || root_changed(trusted, Some(&evidence.root_key_id));
        match &evidence.approval {
            None => Judged::default(),
            Some(LandedApproval::Automatic { .. }) => Judged {
                // Nothing is signed: there is no signature to fail.
                signatures_verified: true,
                ..Judged::default()
            },
            Some(LandedApproval::Unsigned { names }) => Judged {
                approvers: names
                    .iter()
                    .map(|name| ApproverState::Row(RowState::unsigned(name)))
                    .collect(),
                ..Judged::default()
            },
            Some(LandedApproval::Person { rows }) => {
                let mut judged = Judged {
                    signatures_verified: !rows.is_empty(),
                    ..Judged::default()
                };
                for line in rows {
                    let state = self.person_row_state(landing, line, trusted, root_moved);
                    match &state {
                        RowState::Verified { .. } => {}
                        RowState::Weaker { reason, .. } => {
                            judged.paired |= *reason == WeakerReason::Paired;
                        }
                        RowState::Unverified { .. } => judged.signatures_verified = false,
                    }
                    if let Ok(signed) = SignedApproval::from_line(line) {
                        judged.approved.push((
                            signed.statement.author_patch_id,
                            signed.statement.amend_patch_id,
                        ));
                    }
                    judged.approvers.push(ApproverState::Row(state));
                }
                judged
            }
            Some(LandedApproval::Grant { grant, row }) => {
                let Ok(signed) = SignedGrant::from_line(grant) else {
                    return Judged {
                        approvers: vec![ApproverState::Row(RowState::Unverified {
                            claimed_by: "unknown".to_string(),
                            reason: UnverifiedReason::SignatureMismatch,
                        })],
                        ..Judged::default()
                    };
                };
                self.judge_grant(snapshot, landing, &signed, row, trusted, root_moved)
            }
        }
    }

    /// The state of one signed person line of a landing: it must be the line of one of the
    /// change's own approval rows, and verify for that row's version at the landing time.
    fn person_row_state(
        &self,
        landing: &StoredLanding,
        line: &str,
        trusted: Option<&dyn TrustedApprovers>,
        root_moved: bool,
    ) -> RowState {
        let Ok(signed) = SignedApproval::from_line(line) else {
            return RowState::Unverified {
                claimed_by: "unknown".to_string(),
                reason: UnverifiedReason::SignatureMismatch,
            };
        };
        let statement = &signed.statement;
        let unverified = |reason| RowState::Unverified {
            claimed_by: statement.approver.clone(),
            reason,
        };
        if root_moved {
            return unverified(UnverifiedReason::RootChanged);
        }
        let Some(row) = landing
            .approvals
            .iter()
            .find(|row| row.signed.as_deref() == Some(line))
        else {
            return unverified(UnverifiedReason::OtherChange);
        };
        let expected = Expected {
            project_id: self.location.id.clone(),
            change_id: landing.row.change_id.clone(),
            author_patch_id: row.author_patch_id.clone(),
            basis: statement.basis,
        };
        row_state(
            Some(line),
            &row.name,
            &row.amend_patch_id,
            landing.row.updated,
            trusted,
            None,
            &expected,
        )
    }

    /// Judges a landing's grant: verified against the trusted approvers with its key not retired
    /// by the landing, taken into the store, not revoked by the landing, valid then and covering
    /// the change.
    fn judge_grant(
        &self,
        snapshot: &AuditSnapshot,
        landing: &StoredLanding,
        signed: &SignedGrant,
        row: &str,
        trusted: Option<&dyn TrustedApprovers>,
        root_moved: bool,
    ) -> Judged {
        let landed_at = landing.row.updated;
        let grant = &signed.grant;
        let unverified = |reason| {
            ApproverState::Row(RowState::Unverified {
                claimed_by: grant.approver.clone(),
                reason,
            })
        };
        let failure = match trusted {
            _ if root_moved => Some(UnverifiedReason::RootChanged),
            None => Some(UnverifiedReason::UnknownKey),
            Some(trusted) => match verify_grant(signed, trusted) {
                Err(reason) => Some(reason),
                Ok(()) if key_retired_by(trusted, &grant.key_id, landed_at) => {
                    Some(UnverifiedReason::KeyRetired)
                }
                Ok(()) => None,
            },
        };
        let approved = toml::from_str::<ApprovalRecord>(row)
            .ok()
            .filter(|record| record.grant.as_deref() == Some(grant.grant_id.as_str()))
            .map(|record| (record.author_patch_id, record.amend_patch_id))
            .into_iter()
            .collect();
        if let Some(reason) = failure {
            return Judged {
                approved,
                approvers: vec![unverified(reason)],
                ..Judged::default()
            };
        }
        let taken = snapshot
            .grants
            .iter()
            .any(|stored| stored.to_line() == signed.to_line());
        let revoked: HashSet<String> = snapshot
            .revocations
            .iter()
            .filter(|(_, at)| at.is_none_or(|at| at <= landed_at))
            .map(|(id, _)| id.clone())
            .collect();
        let author_kind = match grant.scope {
            bongos_approvals_model::GrantScope::Changes(_) => Some(GrantAuthorKind::Person),
            bongos_approvals_model::GrantScope::Class { .. } => {
                grant_kind(landing.row.author.kind())
            }
        };
        // The task path of a landed change is not kept, so a grant limited to a task covers
        // nothing here.
        let covered = taken
            && author_kind.is_some_and(|author_kind| {
                let facts = ChangeFacts {
                    project_id: self.location.id.clone(),
                    change_id: landing.row.change_id.clone(),
                    author_kind,
                    task_path: Vec::new(),
                };
                covers(grant, &facts, landed_at, &revoked).is_ok()
            });
        Judged {
            signatures_verified: true,
            grant_covered: covered,
            paired: false,
            approved,
            approvers: vec![if covered {
                ApproverState::Grant {
                    approver: grant.approver.clone(),
                }
            } else {
                ApproverState::Unverified {
                    claimed: grant.approver.clone(),
                    reason: GRANT_NOT_COVERING.to_string(),
                }
            }],
        }
    }
}
