//! Approval grants: a person's signed advance approval of named changes, or of one class of
//! changes, valid until it expires and revocable at any time. A grant lets a change land on a host
//! with no window, where no person can approve it as it waits.
//!
//! A grant is taken (`RepoCommand::AddGrant`) only after it verifies against the trusted approvers,
//! names this project and is valid on the engine's clock; anyone may revoke one
//! (`RepoCommand::RevokeGrant`), which is one write. Both live in the engine's `kv` namespace
//! [`APPROVAL_GRANTS_NAMESPACE`], which no state op or state hook can write. Grants are taken and
//! consulted only while signed approvals are enforced; a revocation is always taken.
//!
//! Check 9, with no person's row that counts, looks for a grant that verifies, is not revoked, is
//! valid at the landing check's time and covers the change ([`ProjectRepo::covering_grant`]), and
//! then writes an unsigned row of basis `Grant` naming it. That row never counts by itself: the
//! check runs again in the queue and reads the grants and revocations again, so a grant that
//! expired or was revoked while the change waited no longer lands it, and the landing's state
//! transaction (step 8) reads its revocation once more, so a revocation committed during the
//! in-queue checks stops it too. The engine never signs.

use std::collections::HashSet;

use anyhow::{Context as _, Result, anyhow, bail};
use bongos_approvals_model::{
    ApprovalGrant, AuthorKind as GrantAuthorKind, ChangeFacts, GrantScope, KeyLookup, SignedGrant,
    TrustedApprovers, covers, verify_grant,
};
use bongos_project_repo_model::checks::{ApprovalBasis, ApprovalOpinion, own_subtree};
use bongos_project_repo_model::{AuthorKind, ChangeSummary, DefinitionTree};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};

use crate::approval::{ApprovalRecord, AuthorPart, SIGNED_LINE_MAX_AGE};
use crate::changes::ChangeRow;
use crate::create::ProjectRepo;
use crate::integrity::APPROVAL_ROOT_KEY_ID_KEY;
use crate::sink::RepoCommand;
use crate::state::{StateTx, StateWriter};

/// The `kv` namespace of the grants and their revocations, keyed by grant id. Only the engine
/// writes it.
pub const APPROVAL_GRANTS_NAMESPACE: &str = "approval-grants";

/// Why a grant is refused while signed approvals are not enforced.
pub const GRANTS_NEED_ENFORCEMENT: &str =
    "approval grants are taken only while approval integrity is enforced";

/// How far past the engine's clock a grant may be created when it is taken: the window that
/// signed it and the host read the clock a moment apart.
const CREATED_SKEW: chrono::Duration = chrono::Duration::minutes(2);

/// One entry of [`APPROVAL_GRANTS_NAMESPACE`]: the signed grant's line, and when it was revoked.
/// A revocation of a grant never taken is kept with no line, so that id is never taken later.
#[derive(Default, Serialize, Deserialize)]
struct GrantEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    line: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    revoked_at: Option<String>,
}

impl GrantEntry {
    fn read(value: toml::Value) -> Result<Self> {
        value.try_into().context("reading an approval grant")
    }

    fn value(&self) -> Result<toml::Value> {
        toml::Value::try_from(self).context("serializing an approval grant")
    }
}

/// The log line of a change approved by `grant`.
pub(crate) fn grant_line(grant: &ApprovalGrant) -> String {
    format!(
        "approved: {} {} (grant {})",
        ApprovalBasis::Grant.words(),
        grant.approver,
        grant.grant_id
    )
}

/// The kind of author a class grant names for a change by an author of `kind`: a person's (a
/// claimed person's too, as a peer sends it) or an automatic author's. An unattributed change is
/// in no class.
pub(crate) fn grant_kind(kind: AuthorKind) -> Option<GrantAuthorKind> {
    match kind {
        // A claimed person is in the person class on purpose: `judge` treats a claimed person's
        // change as a person's, so a grant does too.
        AuthorKind::Person | AuthorKind::PersonClaimed => Some(GrantAuthorKind::Person),
        AuthorKind::Agent | AuthorKind::Workflow | AuthorKind::Healer => {
            Some(GrantAuthorKind::Agent)
        }
        AuthorKind::Unattributed => None,
    }
}

fn time_text(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Whether the trusted approvers say `key_id` was retired by `now`.
pub(crate) fn key_retired_by(
    trusted: &dyn TrustedApprovers,
    key_id: &str,
    now: DateTime<Utc>,
) -> bool {
    matches!(
        trusted.lookup(key_id, now),
        KeyLookup::Retired { retired_at, .. } if retired_at <= now
    )
}

/// Whether the grant `grant_id` no longer stands in `tx`: revoked, or never taken. The landing's
/// step 8 reads it again in its own transaction, so a revocation that committed after the grant
/// was judged stops the landing.
pub(crate) fn grant_withdrawn(tx: &mut StateTx, grant_id: &str) -> Result<bool> {
    Ok(
        match tx.engine_kv(APPROVAL_GRANTS_NAMESPACE).get(grant_id)? {
            Some(value) => GrantEntry::read(value)?.revoked_at.is_some(),
            None => true,
        },
    )
}

/// The grants among the entries of [`APPROVAL_GRANTS_NAMESPACE`] that read, and each revoked id
/// with when it was revoked (`None` when that time does not read, which counts as revoked at any
/// time).
pub(crate) fn read_grants(
    entries: Vec<(String, toml::Value)>,
) -> (Vec<SignedGrant>, Vec<(String, Option<DateTime<Utc>>)>) {
    let mut grants = Vec::new();
    let mut revoked = Vec::new();
    for (id, value) in entries {
        let Ok(entry) = GrantEntry::read(value) else {
            log::error!("approval grant {id} cannot be read; it covers nothing");
            continue;
        };
        if let Some(at) = &entry.revoked_at {
            let at = DateTime::parse_from_rfc3339(at)
                .ok()
                .map(|at| at.with_timezone(&Utc));
            revoked.push((id.clone(), at));
        }
        // An entry's line is taken only under its own id.
        match entry.line.as_deref().map(SignedGrant::from_line) {
            Some(Ok(signed)) if signed.grant.grant_id == id => grants.push(signed),
            Some(_) => log::error!("approval grant {id} cannot be read; it covers nothing"),
            None => {}
        }
    }
    (grants, revoked)
}

impl ProjectRepo {
    /// Takes the signed grant `line` ([`SignedGrant::to_line`]): on this process's writer, or
    /// through the host that holds it. Refused unless it verifies, its key is not retired, it
    /// names this project, was signed within the last few minutes and is valid at the engine's
    /// clock (`now` when none is set), and its id was never taken or revoked.
    pub async fn add_grant(&self, line: &str, now: DateTime<Utc>) -> Result<()> {
        if self.writer_or_error().is_err() && self.sink().is_some() {
            self.send_command(RepoCommand::AddGrant {
                signed: line.to_string(),
            })
            .await?;
            return Ok(());
        }
        self.add_grant_here(line, now).map(drop)
    }

    /// [`Self::add_grant`] on this process's writer. Returns the grant's id.
    pub(crate) fn add_grant_here(&self, line: &str, now: DateTime<Utc>) -> Result<String> {
        let writer = self.writer_or_error()?;
        if !self.approval_integrity_enforced() {
            bail!(GRANTS_NEED_ENFORCEMENT);
        }
        let signed = SignedGrant::from_line(line)
            .map_err(|error| anyhow!("the approval grant does not read: {error}"))?;
        let grant = &signed.grant;
        if grant.project_id != self.location.id {
            bail!(
                "approval grant {} is for another project ({})",
                grant.grant_id,
                grant.project_id
            );
        }
        let trusted = self
            .approval_verifiers()
            .ok_or_else(|| anyhow!("there are no trusted approvers to verify the grant with"))?;
        if let Some(pinned) = self.read_state(|read| read.meta(APPROVAL_ROOT_KEY_ID_KEY))?
            && trusted.root_key_id().as_deref() != Some(pinned.as_str())
        {
            bail!(
                "approval grant {} does not verify: root changed",
                grant.grant_id
            );
        }
        verify_grant(&signed, trusted.as_ref()).map_err(|reason| {
            anyhow!(
                "approval grant {} does not verify: {}",
                grant.grant_id,
                reason
            )
        })?;
        let now = self.engine.clock_or(now);
        if key_retired_by(trusted.as_ref(), &grant.key_id, now) {
            bail!(
                "approval grant {} does not verify: its key is retired",
                grant.grant_id
            );
        }
        if grant.created_at > now + CREATED_SKEW {
            bail!(
                "approval grant {} is dated {}, after the host's clock",
                grant.grant_id,
                grant.created_at
            );
        }
        // A grant is verified at its own date, so one signed long ago could carry a key retired
        // since: it is taken only fresh, as a window's signed approval is.
        if grant.created_at < now - SIGNED_LINE_MAX_AGE {
            bail!(
                "approval grant {} is dated {}, too long before the host's clock; sign it again",
                grant.grant_id,
                grant.created_at
            );
        }
        if grant.expires_at <= now || grant.expires_at <= grant.created_at {
            bail!("approval grant {} has expired", grant.grant_id);
        }
        let id = grant.grant_id.clone();
        let entry = GrantEntry {
            line: Some(signed.to_line()),
            revoked_at: None,
        }
        .value()?;
        writer.transact(|tx| {
            let mut grants = tx.engine_kv(APPROVAL_GRANTS_NAMESPACE);
            if grants.get(&id)?.is_some() {
                bail!("approval grant {id} was already taken or revoked");
            }
            grants.put(&id, entry)
        })?;
        log::info!(
            "took approval grant {id} of {} until {}",
            grant.approver,
            grant.expires_at
        );
        // A landing already waiting for approval is judged again, and may land on the grant.
        self.engine.signal.notify();
        Ok(id)
    }

    /// Stores `signed`, a grant a person signed at a window of this process (a confirmed move's)
    /// that verified when it was signed, unless an entry of its id is there already: the same
    /// grant, or its revocation, which stands. Whether it covers a change is judged again at every
    /// landing check, so storing it again (after a restart) changes nothing.
    pub(crate) fn store_signed_grant(&self, signed: &SignedGrant) -> Result<()> {
        let grant = &signed.grant;
        if grant.project_id != self.location.id {
            bail!(
                "approval grant {} is for another project ({})",
                grant.grant_id,
                grant.project_id
            );
        }
        let writer = self.writer_or_error()?;
        let id = grant.grant_id.clone();
        let entry = GrantEntry {
            line: Some(signed.to_line()),
            revoked_at: None,
        }
        .value()?;
        let added = writer.transact(|tx| {
            let mut grants = tx.engine_kv(APPROVAL_GRANTS_NAMESPACE);
            if grants.get(&id)?.is_some() {
                return Ok(false);
            }
            grants.put(&id, entry)?;
            Ok(true)
        })?;
        if added {
            log::info!(
                "stored approval grant {id} of {} until {}",
                grant.approver,
                grant.expires_at
            );
            self.engine.signal.notify();
        }
        Ok(())
    }

    /// Revokes the grant `grant_id`: on this process's writer, or through the host that holds
    /// it. Anyone may revoke. One write; when it fails the grant stays as it was and the error is
    /// returned.
    pub async fn revoke_grant(&self, grant_id: &str, now: DateTime<Utc>) -> Result<()> {
        if self.writer_or_error().is_err() && self.sink().is_some() {
            self.send_command(RepoCommand::RevokeGrant {
                grant_id: grant_id.to_string(),
            })
            .await?;
            return Ok(());
        }
        self.revoke_grant_here(grant_id, now)
    }

    /// [`Self::revoke_grant`] on this process's writer.
    pub(crate) fn revoke_grant_here(&self, grant_id: &str, now: DateTime<Utc>) -> Result<()> {
        let writer = self.writer_or_error()?;
        if grant_id.is_empty() {
            bail!("an approval grant id is needed");
        }
        let at = time_text(self.engine.clock_or(now));
        writer.transact(|tx| {
            let mut grants = tx.engine_kv(APPROVAL_GRANTS_NAMESPACE);
            let mut entry = match grants.get(grant_id)? {
                Some(value) => GrantEntry::read(value)?,
                None => GrantEntry::default(),
            };
            if entry.revoked_at.is_some() {
                return Ok(());
            }
            entry.revoked_at = Some(at);
            grants.put(grant_id, entry.value()?)
        })?;
        log::info!("revoked approval grant {grant_id}");
        // A landing waiting on the grant is judged again.
        self.engine.signal.notify();
        Ok(())
    }

    /// The ids of the revoked grants.
    pub(crate) fn revoked_grants(&self) -> Result<HashSet<String>> {
        Ok(self.stored_grants()?.1)
    }

    /// The stored grants that read, and the ids of the revoked ones, in one consistent read.
    fn stored_grants(&self) -> Result<(Vec<SignedGrant>, HashSet<String>)> {
        let entries = self.read_state(|read| read.kv(APPROVAL_GRANTS_NAMESPACE).scan(""))?;
        let (grants, revocations) = read_grants(entries);
        Ok((grants, revocations.into_iter().map(|(id, _)| id).collect()))
    }

    /// The first stored grant that covers the change `change_id` by an author of `kind` at `now`
    /// (the landing check's clock): it verifies against the trusted approvers (and their root is
    /// the pinned one), is not revoked, is valid at `now`, and names the change, or names its
    /// author's class and, with a task, the change stays inside that task's subtree (the
    /// `own-subtree` rule over `summary`).
    pub(crate) fn covering_grant(
        &self,
        change_id: &str,
        kind: AuthorKind,
        summary: &ChangeSummary,
        master: &DefinitionTree,
        change: &DefinitionTree,
        now: DateTime<Utc>,
    ) -> Result<Option<SignedGrant>> {
        let (grants, revoked) = self.stored_grants()?;
        if grants.is_empty() {
            return Ok(None);
        }
        let Some(trusted) = self.approval_verifiers() else {
            return Ok(None);
        };
        if let Some(pinned) = self.read_state(|read| read.meta(APPROVAL_ROOT_KEY_ID_KEY))?
            && trusted.root_key_id().as_deref() != Some(pinned.as_str())
        {
            return Ok(None);
        }
        for signed in grants {
            let grant = &signed.grant;
            let (author_kind, task_path) = match &grant.scope {
                GrantScope::Changes(_) => (GrantAuthorKind::Person, Vec::new()),
                GrantScope::Class { within_task, .. } => {
                    let Some(author_kind) = grant_kind(kind) else {
                        continue;
                    };
                    let task_path = match within_task {
                        Some(task) => match own_subtree(Some(task), summary, master, change) {
                            ApprovalOpinion::Approve(_) => vec![task.clone()],
                            _ => Vec::new(),
                        },
                        None => Vec::new(),
                    };
                    (author_kind, task_path)
                }
            };
            let facts = ChangeFacts {
                project_id: self.location.id.clone(),
                change_id: change_id.to_string(),
                author_kind,
                task_path,
            };
            if let Err(reason) = covers(grant, &facts, now, &revoked) {
                log::debug!(
                    "approval grant {} does not cover change {change_id}: {reason}",
                    grant.grant_id
                );
                continue;
            }
            if let Err(reason) = verify_grant(&signed, trusted.as_ref()) {
                log::info!(
                    "approval grant {} does not verify: {}",
                    grant.grant_id,
                    reason
                );
                continue;
            }
            // Verified at its own date; a key retired since covers nothing, as a person's row
            // signed with it counts no more.
            if key_retired_by(trusted.as_ref(), &grant.key_id, now) {
                log::info!(
                    "approval grant {} does not verify: its key is retired",
                    grant.grant_id
                );
                continue;
            }
            return Ok(Some(signed));
        }
        Ok(None)
    }

    /// Writes the unsigned row of basis `Grant` naming `signed` for `row`'s author part `part`
    /// at `tip`, unless one for the same grant and version is there already. Returns the row's
    /// stored text.
    pub(crate) fn record_grant_row(
        &self,
        writer: &StateWriter,
        row: &ChangeRow,
        part: &AuthorPart,
        tip: &str,
        signed: &SignedGrant,
        now: DateTime<Utc>,
    ) -> Result<String> {
        let grant = &signed.grant;
        let same = |record: &ApprovalRecord| {
            record.basis == ApprovalBasis::Grant
                && record.grant.as_deref() == Some(grant.grant_id.as_str())
                && record.author_patch_id == part.patch_id
                && record.amend_patch_id == part.amend_patch_id
                && record.commit == tip
        };
        for text in self.read_state(|read| read.approvals(&row.change_id))? {
            if toml::from_str::<ApprovalRecord>(&text).is_ok_and(|record| same(&record)) {
                return Ok(text);
            }
        }
        let record = ApprovalRecord {
            author_patch_id: part.patch_id.clone(),
            amend_patch_id: part.amend_patch_id.clone(),
            commit: tip.to_string(),
            basis: ApprovalBasis::Grant,
            name: grant.approver.clone(),
            at: time_text(now),
            signed: None,
            grant: Some(grant.grant_id.clone()),
        };
        let text = toml::to_string(&record).context("serializing an approval")?;
        writer.transact(|tx| tx.add_approval(&row.change_id, &text))?;
        log::info!(
            "approved by grant {} of {}: change {} at {}",
            grant.grant_id,
            grant.approver,
            row.change_id,
            crate::approval::short_commit(tip)
        );
        Ok(text)
    }
}
