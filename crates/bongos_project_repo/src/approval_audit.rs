//! The approval history walk: every landing of a project judged again from one consistent read
//! of its state store (landed changes, landing records, approval rows, grants and their
//! revocations, when evidence started) and one batched read of the commits they landed.
//!
//! The read is a reader of its own on the store, never the writer, so the walk runs beside a
//! writer of this or another process; a landing that commits after the read is not in it. Each
//! landing is judged at its own landing time, against the trusted approvers' root its evidence
//! names, and classified by [`classify`]. Nothing is written.
//!
//! After the landings, the commits on `main` since evidence started are walked along first
//! parents: each one must be a landing's, or carry an adoption approval; one with neither went
//! around landing and fails. Their entries follow the landings', with no change id.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context as _, Result};
use bongos_approvals_model::{
    ApproverState, AuditInput, AuthorKind as GrantAuthorKind, Basis, ChangeFacts, EVIDENCE_DIFFERS,
    Expected, GRANT_NOT_COVERING, LandedApproval, LandedEvidence, LandingState, RowState,
    SignedApproval, SignedGrant, SignedProtectedChange, TrustedApprovers, UnverifiedReason,
    WeakerReason, claimed, classify, covers, from_trailer, has_format_trailer, parse_trailer_text,
    verify_grant,
};
use bongos_project_repo_model::checks::ApprovalBasis;
use bongos_project_repo_model::hosted_approvals::{UNATTENDED_LINE, unattended_approvals};
use bongos_project_repo_model::parse_trailers;
use chrono::{DateTime, Utc};

use crate::adoption::{ADOPTED_APPROVALS_NAMESPACE, AdoptionRow};
use crate::approval::ApprovalRecord;
use crate::changes::{ChangeRow, ChangeState};
use crate::create::{MAIN_BRANCH, ProjectRepo};
use crate::git::{GitError, ListedCommit};
use crate::grants::{APPROVAL_GRANTS_NAMESPACE, grant_kind, key_retired_by, read_grants};
use crate::integrity::{
    APPROVAL_INTEGRITY_SINCE_KEY, APPROVAL_ROOT_KEY_ID_KEY, root_changed, row_state,
};
use crate::landing::LandingRecord;
use crate::state::{StateRead, StateStore};

/// The failing reason of a landing whose commit could not be read.
pub const COULD_NOT_READ_COMMIT: &str = "could not read the commit";
/// The failing reason of a commit on `main` that neither landed nor was adopted.
pub const NO_LANDING_RECORD: &str = "commit on main with no landing record or approval";
/// The failing reason of the one entry made when `main` could not be listed.
pub const COULD_NOT_READ_MAIN: &str = "could not read main";
/// The failing reason of the one entry made when the trusted approvers' root is not the one the
/// first landing with evidence recorded.
pub const ROOT_CHANGED_SINCE_FIRST_LANDING: &str = "approvers root changed since the first landing";
/// The failing reason of a merge commit whose adoption approval names other parents.
pub const ADOPTED_MERGE_DIFFERS: &str = "merge commit's parents differ from its approval";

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

/// The result of [`ProjectRepo::verify_approvals`]: each landing judged, oldest first, then the
/// entries of the walk of `main` (with an empty change id: a changed root, `main` that could not
/// be read, and each commit that is not a landing's, oldest first), and the counts by state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApprovalAudit {
    pub landings: Vec<AuditedLanding>,
    pub checked: usize,
    pub failing: usize,
    pub weaker: usize,
    pub automatic: usize,
    pub unattended: usize,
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
            LandingState::Unattended => self.unattended += 1,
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
            (self.unattended, "unattended"),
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
    /// Every commit a landing record (current or older) or a landed row names, with what the
    /// record says of it.
    landed_commits: HashMap<String, LandedCommit>,
    /// The adoption approvals by commit; `None` for one that does not read.
    adopted: HashMap<String, Option<AdoptionRow>>,
    /// The landing record (current or older) with the lowest generation whose evidence reads
    /// and names a root: the landing that started evidence.
    first_landing: Option<FirstLanding>,
}

/// The landing that started evidence, from its record.
struct FirstLanding {
    commit: String,
    /// The commit `main` was at before it.
    old: String,
    root_key_id: String,
    generation: u64,
}

/// What a landing record says of the commit it landed.
#[derive(Default)]
struct LandedCommit {
    /// The commit `main` was at before; empty when unknown.
    old: String,
    squash: Option<bool>,
}

/// What the evidence's approval comes to, before classification.
#[derive(Default)]
struct Judged {
    signatures_verified: bool,
    grant_covered: bool,
    /// Why a verified row is weaker; a pairing confirmation is reported over a test key store.
    weaker: Option<WeakerReason>,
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
    let mut records = HashMap::new();
    let mut landed_commits = HashMap::new();
    let mut first_landing: Option<FirstLanding> = None;
    for (change_id, text) in read.landings()? {
        if let Ok(record) = toml::from_str::<LandingRecord>(&text) {
            let root_key_id = record
                .evidence
                .as_deref()
                .and_then(|text| from_trailer(&parse_trailer_text(text)).ok())
                .map(|evidence| evidence.root_key_id)
                .filter(|root| !root.is_empty());
            if let Some(root_key_id) = root_key_id
                && first_landing
                    .as_ref()
                    .is_none_or(|first| record.generation < first.generation)
            {
                first_landing = Some(FirstLanding {
                    commit: record.commit.clone(),
                    old: record.old.clone(),
                    root_key_id,
                    generation: record.generation,
                });
            }
            landed_commits.entry(record.commit).or_insert(LandedCommit {
                old: record.old,
                squash: record.squash,
            });
        }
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
    for landing in &landings {
        if !landing.commit.is_empty() {
            landed_commits.entry(landing.commit.clone()).or_default();
        }
    }
    let adopted = read
        .kv(ADOPTED_APPROVALS_NAMESPACE)
        .scan("")?
        .into_iter()
        .map(|(commit, value)| (commit, value.try_into::<AdoptionRow>().ok()))
        .collect();
    let (grants, revocations) = read_grants(read.kv(APPROVAL_GRANTS_NAMESPACE).scan("")?);
    Ok(AuditSnapshot {
        first_landing,
        landed_commits,
        adopted,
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

/// The land approval of `landing`'s change that carries `line`, a hand-over proof.
fn proof_row<'a>(landing: &'a StoredLanding, line: &str) -> Option<&'a ApprovalRecord> {
    landing
        .approvals
        .iter()
        .find(|row| row.basis == ApprovalBasis::PersonLand && row.signed.as_deref() == Some(line))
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
    /// version's. Then the commits on `main` since evidence started that are not a landing's are
    /// judged, along first parents. `progress` hears (judged, total) every
    /// [`AUDIT_PROGRESS_EVERY`] landings; `cancel`, read between landings and between commits,
    /// stops the walk with what it judged so far. An error means the store could not be read.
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
        // `main` is read before the store: a landing that finishes between the two reads is in
        // the store's read but not on the `main` read, never the other way round.
        let main = self
            .git
            .rev_parse(&self.location.repository, MAIN_BRANCH)
            .await;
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
        if !audit.cancelled {
            self.audit_main(&snapshot, main, trusted.as_deref(), cancel, &mut audit)
                .await;
        }
        Ok(audit)
    }

    /// The walk of `main` (`main`, read once before the store) after the landings. With no
    /// `since` nothing is checked. The root of the trusted approvers is compared with the
    /// project's pinned root (or, with no pin, the first landing's); then `main` is listed along
    /// first parents in one `git rev-list` down to the first landing with evidence (excluded, with
    /// everything before it, or down to the commit `main` was at before it when `main` was read
    /// before that landing), and each commit is judged: a landing's commit (and, for a landing
    /// that did not squash, the commits it brought down to its `old`) is the landing pass's; an
    /// adopted one is judged by its adoption row; every other one fails. Only when no landing
    /// started evidence is a commit's own time used: one committed at or before `since` is then
    /// pre-feature. `cancel` is read between commits.
    async fn audit_main(
        &self,
        snapshot: &AuditSnapshot,
        main: Result<String, GitError>,
        trusted: Option<&dyn TrustedApprovers>,
        cancel: &AtomicBool,
        audit: &mut ApprovalAudit,
    ) {
        let Some(since) = snapshot.since else {
            return;
        };
        let first = snapshot.first_landing.as_ref();
        let failing = |commit: String, at: DateTime<Utc>, reason: &str| AuditedLanding {
            change_id: String::new(),
            commit,
            landed_at: at,
            state: LandingState::Failing {
                claimed: String::new(),
                reason: reason.to_string(),
            },
            approvers: Vec::new(),
        };
        // A re-enrolled root that the project pinned again is the root from then on.
        let expected_root = snapshot
            .pinned_root
            .as_deref()
            .or(first.map(|first| first.root_key_id.as_str()));
        if root_changed(trusted, expected_root) {
            let commit = first.map_or_else(String::new, |first| first.commit.clone());
            let at = snapshot
                .landings
                .iter()
                .find(|landing| !commit.is_empty() && landing.commit == commit)
                .map_or(since, |landing| landing.row.updated);
            audit.push(failing(commit, at, ROOT_CHANGED_SINCE_FIRST_LANDING));
        }
        let repository = &self.location.repository;
        let listed = match main {
            Ok(main) => self.git.rev_list_first_parent(repository, &main).await,
            Err(error) => Err(error),
        };
        let listed = match listed {
            Ok(listed) => listed,
            Err(error) => {
                log::error!("listing main for the approval audit: {error}");
                audit.push(failing(String::new(), since, COULD_NOT_READ_MAIN));
                return;
            }
        };
        // Newest first, down to the first landing with evidence: what lies below it is older.
        // Its `old` stops the walk too, for a `main` read before that landing moved it.
        let is_stop = |id: &str| {
            first.is_some_and(|first| {
                id == first.commit || (!first.old.is_empty() && id == first.old)
            })
        };
        let walked: Vec<&ListedCommit> = listed
            .iter()
            .take_while(|commit| !is_stop(&commit.id))
            .collect();
        let mut covered = HashSet::new();
        // The commit `main` was at before the landing last met, while its own commits are met.
        let mut until: Option<&str> = None;
        for commit in &walked {
            if let Some(landed) = snapshot.landed_commits.get(&commit.id) {
                covered.insert(commit.id.as_str());
                // A squashed landing made one commit; another may have brought several.
                until = (landed.squash != Some(true) && !landed.old.is_empty())
                    .then_some(landed.old.as_str());
                continue;
            }
            match until {
                Some(old) if old == commit.id => until = None,
                Some(_) => {
                    covered.insert(commit.id.as_str());
                }
                None => {}
            }
        }
        for commit in walked.into_iter().rev() {
            if covered.contains(commit.id.as_str()) {
                continue;
            }
            if cancel.load(Ordering::SeqCst) {
                audit.cancelled = true;
                return;
            }
            let committed_at =
                DateTime::from_timestamp(commit.committed_at, 0).unwrap_or(DateTime::UNIX_EPOCH);
            let state = match snapshot.adopted.get(&commit.id) {
                Some(Some(row)) => self.adopted_state(snapshot, commit, row, committed_at, trusted),
                // A commit's time is its author's to choose: once a landing started evidence,
                // every commit walked lies above it and none is pre-feature.
                _ if first.is_none() && committed_at <= since => LandingState::PreFeature,
                _ => LandingState::Failing {
                    claimed: String::new(),
                    reason: NO_LANDING_RECORD.to_string(),
                },
            };
            audit.push(AuditedLanding {
                change_id: String::new(),
                commit: commit.id.clone(),
                landed_at: committed_at,
                state,
                approvers: Vec::new(),
            });
        }
    }

    /// The state of `commit` on `main`, adopted by `row`. The row being there passes: an
    /// adoption records it under the adopted tip and each commit of its range, and a split's
    /// resolution under its merge too, whose parents must then be the row's base and tip. A
    /// signed line must verify for this adoption, as when it was taken; a row with no signed line
    /// fails as "no signature".
    fn adopted_state(
        &self,
        snapshot: &AuditSnapshot,
        commit: &ListedCommit,
        row: &AdoptionRow,
        committed_at: DateTime<Utc>,
        trusted: Option<&dyn TrustedApprovers>,
    ) -> LandingState {
        let failing = |reason: &str| LandingState::Failing {
            claimed: row.name.clone(),
            reason: reason.to_string(),
        };
        let signed = row
            .signed
            .as_deref()
            .and_then(|line| SignedApproval::from_line(line).ok());
        // The split's own merge is a merge outside the adopted range: not the tip and not one of
        // the commits the approval names (an unsigned row names none, so there it is a merge with
        // the tip as a parent). A merge inside an outside range is judged as any adopted commit.
        let split_merge = commit.parents.len() > 1
            && commit.id != row.tip
            && match &signed {
                Some(signed) => !signed.statement.adopted.contains(&commit.id),
                None => commit.parents.contains(&row.tip),
            };
        if split_merge && commit.parents != [row.base.clone(), row.tip.clone()] {
            return failing(ADOPTED_MERGE_DIFFERS);
        }
        let Some(line) = row.signed.as_deref() else {
            return failing(UnverifiedReason::NoSignature.text());
        };
        let expected = Expected {
            project_id: self.location.id.clone(),
            change_id: String::new(),
            author_patch_id: String::new(),
            basis: Basis::Adopt,
        };
        let at = time(&row.at).unwrap_or(committed_at);
        let state = row_state(
            Some(line),
            &row.name,
            "",
            at,
            trusted,
            snapshot.pinned_root.as_deref(),
            &expected,
        );
        let states_this = signed.is_some_and(|signed| {
            let statement = &signed.statement;
            statement.commit == row.tip
                && statement.base.as_deref() == Some(row.base.as_str())
                && (split_merge || statement.adopted.contains(&commit.id))
        });
        match state {
            RowState::Unverified { reason, .. } => failing(reason.text()),
            _ if !states_this => failing(UnverifiedReason::OtherChange.text()),
            RowState::Verified { .. } => LandingState::Ok,
            RowState::Weaker { reason, .. } => LandingState::Weaker {
                reason: reason.text().to_string(),
            },
        }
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
            Some(evidence) => self.judge(snapshot, landing, evidence, trusted).await,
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
        let unattended_setting = match evidence.as_ref().and_then(|e| e.approval.as_ref()) {
            Some(LandedApproval::Automatic { line }) if line.starts_with(UNATTENDED_LINE) => {
                Some(self.unattended_on_at_parent(&landing.commit).await)
            }
            _ => None,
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
            weaker: judged.weaker,
            unattended_setting,
        });
        entry(state, judged.approvers)
    }

    /// Whether unattended approvals were on in the settings file at the first parent of `commit`
    /// (the master the landing started from). A commit with no parent, a file that is missing or
    /// a git read that fails leaves it off.
    async fn unattended_on_at_parent(&self, commit: &str) -> bool {
        let repository = &self.location.repository;
        let Ok(parents) = self.git.parents_of(repository, commit).await else {
            return false;
        };
        let Some(parent) = parents.first() else {
            return false;
        };
        let object = format!("{parent}:definitions/github/github.toml");
        let text = match self.git.cat_file_batch(repository, &[object]).await {
            Ok(mut contents) => contents.pop().flatten(),
            Err(_) => return false,
        };
        let text = text.map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
        unattended_approvals(text.as_deref()).on
    }

    /// Judges the approval `evidence` records for `landing` at its landing time.
    async fn judge(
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
                    let state = if SignedProtectedChange::from_line(line).is_ok() {
                        self.landed_proof_row_state(snapshot, landing, line, trusted, root_moved)
                            .await
                    } else {
                        self.person_row_state(landing, line, trusted, root_moved)
                    };
                    match &state {
                        RowState::Verified { .. } => {}
                        RowState::Weaker { reason, .. } => {
                            if judged.weaker != Some(WeakerReason::Paired) {
                                judged.weaker = Some(*reason);
                            }
                        }
                        RowState::Unverified { .. } => judged.signatures_verified = false,
                    }
                    if let Ok(signed) = SignedApproval::from_line(line) {
                        judged.approved.push((
                            signed.statement.author_patch_id,
                            signed.statement.amend_patch_id,
                        ));
                    } else if let Some(row) = proof_row(landing, line) {
                        judged
                            .approved
                            .push((row.author_patch_id.clone(), row.amend_patch_id.clone()));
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

    /// The state of `line`, a hand-over proof a landing recorded as a person row: it must be the
    /// line of one of the change's land approvals, and verify as that approver's for the change
    /// the landing put on master ([`ProjectRepo::landed_proof_of`]). A git read that fails leaves
    /// it unverified.
    async fn landed_proof_row_state(
        &self,
        snapshot: &AuditSnapshot,
        landing: &StoredLanding,
        line: &str,
        trusted: Option<&dyn TrustedApprovers>,
        root_moved: bool,
    ) -> RowState {
        let row = proof_row(landing, line);
        let claimed_by = row.map_or_else(|| "unknown".to_string(), |row| row.name.clone());
        let unverified = |reason| RowState::Unverified {
            claimed_by: claimed_by.clone(),
            reason,
        };
        if root_moved {
            return unverified(UnverifiedReason::RootChanged);
        }
        if landing.old.is_empty() || landing.commit.is_empty() {
            return unverified(UnverifiedReason::OtherChange);
        }
        match self
            .landed_proof_of(
                (&landing.old, &landing.commit),
                line,
                row.map(|row| row.name.as_str()),
                trusted,
                snapshot.pinned_root.as_deref(),
                landing.row.updated,
            )
            .await
        {
            Ok(state) => state,
            Err(error) => {
                log::error!(
                    "reading the hand-over of {} for the approval audit: {error}",
                    landing.row.change_id
                );
                unverified(UnverifiedReason::OtherChange)
            }
        }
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
            weaker: None,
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
