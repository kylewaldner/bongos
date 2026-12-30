//! Check 9, approval: always on, before the queue, and never skipped by any caller. `land` has no
//! parameter that bypasses it; the only way past "needs a person" is an `approvals` row written
//! from a person's attestation, or an automatic rule of the project's `[approval]` policy.
//!
//! A person approval row is written once, by the process that consumed the person's
//! `PersonAtKeyboard` (or by the host for a verified window, `host_boundary.rs`), against the
//! change id and the `git patch-id` of the author's part: the diff from the change's base to its
//! last author commit, the amend commits the landing engine recorded left out. The check, every
//! time it runs, reads only the rows of the change whose author patch id is the current one, so
//! master moving, a rebase and a bounded amendment keep a person's approval while a different
//! author part needs a new one. It never reads who the change claims to be by to decide that a
//! person approved: a stored or received author is at most a claimed person and approves nothing.
//!
//! The author's kind only selects an automatic rule (an agent's, a workflow's, a healer's), which
//! the approval hooks that implement it decide. Every other hook judges the whole change,
//! amendments included, and a `NeedsPerson` from any of them waits for a person.

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, bail};
use bongos_approvals_model::{
    ApprovalGrant, ApprovalStatement, Expected, GrantScope, LandedApproval, Method, ProofPolicy,
    ProofRefusal, ProofVerb, RowState, SignError, SignedApproval, SignedGrant,
    SignedProtectedChange, TrustedApprovers, UnverifiedReason, WeakerReason,
    WeakerRule as ProofWeakerRule, plan_handoff_digest, verify_grant, verify_person_proof,
};
use bongos_project_repo_model::authority::{AuthorityRecord, GITHUB, LOCAL, parse_handoff_trailer};
use bongos_project_repo_model::checks::{
    APPROVAL_CHECK, ApprovalBasis, ApprovalOpinion, ApprovalPolicy, ApprovalVerdict, AutomaticRule,
    CheckOutcome, Judgment, LiveFacts, PersonApproval, WeakerRule, judge, own_subtree, person_line,
    rollback_opinion,
};
use bongos_project_repo_model::hosted_approvals::{unattended_approvals, unattended_line};
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, GITHUB_DIR, PROJECT_FILE};
use bongos_project_repo_model::{AuthorKind, ChangeMeta, ChangeSummary, DefinitionTree, RelPath};
use bongos_work_model::ProjectFile;
use bongos_work_model::commands::Context as WorkContext;
use chrono::{DateTime, SecondsFormat, SubsecRound as _, Utc};
use serde::{Deserialize, Serialize};

use crate::authority::AUTHORITY_NAMESPACE;
use crate::changes::{ChangeRow, ChangeState};
use crate::check_run::{CheckResult, CheckRun};
use crate::create::ProjectRepo;
use crate::grants::grant_line;
use crate::integrity::{
    APPROVAL_ROOT_KEY_ID_KEY, NeedsSignature, not_counted_reason, root_changed, row_state,
    same_approval, statement_basis,
};
use crate::landing::{LandMode, LandRequest, LandingResult};
use crate::outcome::LandingWait;
use crate::sink::{PersonClaim, RepoCommand, RepoReply};
use crate::state::StateWriter;

/// The `kv` namespace where the move coordinator records the rollbacks it makes, keyed by the
/// rollback's change id. Nothing a caller supplies writes it.
pub const MOVE_ROLLBACK_NAMESPACE: &str = "move-rollback";

/// Why `project: approve` and `project: land` refuse without a person.
pub const NEEDS_A_WINDOW: &str = "approving needs a person at a bongos window";

/// Why the host refuses a window's approval that carries no signed approval it takes.
pub const NEEDS_A_SIGNED_APPROVAL: &str =
    "approving over the host socket needs a person's signed approval (approval integrity)";

/// Why every approve and grant path refuses while the project's authority gives approvals
/// elsewhere ([`crate::AuthoritySystem::approvals_here`] is false): a step that would wait for an
/// approval halts its task for a person, who releases it at a window.
pub const APPROVALS_DEFERRED: &str =
    "approvals are deferred under github authority; release the task by hand at a window";

/// Why [`ProjectRepo::land_handoff_as_person`] refuses a change that is not the definitions
/// change of an authority handoff ([`ProjectRepo::is_handoff_change`]).
pub(crate) const NOT_A_HANDOFF_CHANGE: &str =
    "the change is not the definitions change of an authority handoff";

/// How far past the host's clock a window's signed approval may be dated: the window and the
/// host run on one machine, so this only absorbs the seconds between their two reads of the
/// clock. A line dated later is refused.
pub(crate) const SIGNED_LINE_SKEW: chrono::Duration = chrono::Duration::minutes(2);

/// How old a window's signed approval may be when the host takes it: long enough for a person
/// to answer a keyring prompt between the statement and the approval, short enough that a line
/// captured earlier cannot be replayed later for a change that came back to the same state. An
/// approval grant is taken only as fresh.
pub(crate) const SIGNED_LINE_MAX_AGE: chrono::Duration = chrono::Duration::minutes(10);

/// Why a person's approval signed elsewhere (by pairing) was refused before anything was written
/// or sent.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PresignedRefused {
    /// Dated more than [`SIGNED_LINE_MAX_AGE`] before the clock it is taken at: a new request,
    /// with a new date, has to be signed.
    #[error("the signed approval is dated {at}, too long ago to be taken; ask for a new one")]
    Expired { at: DateTime<Utc> },
    #[error("the signed approval is dated {at}, ahead of this machine's clock")]
    DatedAhead { at: DateTime<Utc> },
    #[error("the signed approval is by {signed}, not by {name}")]
    OtherApprover { signed: String, name: String },
    #[error("the signed approval is not of change {0} as it is now")]
    OtherChange(String),
    #[error("the signed approval does not verify against the trusted approvers: {0}")]
    Unverified(&'static str),
}

/// How long the grant a person signs when confirming a move stands: long enough for both of the
/// move's landings to run, short enough that a move left waiting asks the person again.
pub(crate) const MOVE_GRANT_LIFETIME: chrono::Duration = chrono::Duration::minutes(10);

/// Why a move confirmed by a person cannot be approved by a grant on this machine.
pub const MOVE_NEEDS_A_SIGNATURE: &str =
    "confirming a move needs a signature with the person's approval key, and this machine has none";

/// How a landing's waiting reason starts when it waits for a person's approval.
pub(crate) const APPROVAL_WAIT: &str = "waiting for approval";

/// What a window that approved a landing the host runs is told.
pub(crate) const LANDING_GOES_ON: &str =
    "approved; it lands in the bongos process that holds the project";

/// What a window is told of a landing the host ended without a result this window can read.
pub(crate) const LANDING_ENDED_IN_THE_HOST: &str =
    "the landing ended in the bongos process that holds the project; its landing view says how";

/// What an approval hook reads: the change and the project by id (so a hook can look the change
/// up in its own state instead of trusting the author's claims), the summary, meta and parsed
/// definitions of master and of the full change (amendments included), and both materialized
/// trees, which stay valid while `judge` runs.
pub struct ApprovalInput<'a> {
    pub change_id: &'a str,
    pub project_id: &'a str,
    pub summary: &'a ChangeSummary,
    pub meta: &'a ChangeMeta,
    pub live: &'a LiveFacts,
    pub master: &'a DefinitionTree,
    pub change: &'a DefinitionTree,
    pub master_root: &'a Path,
    pub change_root: &'a Path,
    /// The paths under `definitions/` the landing's amending checks may write besides task files
    /// ([`crate::AmendingCheck::stamp_paths`]).
    pub stamp_paths: &'a [RelPath],
}

/// A rule other features add to check 9. A hook that implements an automatic rule of the policy
/// (`own-subtree`, `declared-scope`, `independent-review`) is consulted only when the policy turns
/// that rule on for the change's author kind, and only such a hook can approve. Every other hook
/// judges every change; its `Approve` counts for nothing and its `NeedsPerson` holds the change
/// for a person. `judge` must be fast and deterministic, and must look the author's claims (run,
/// chat) up in state the author cannot write, answering `NeedsPerson` when that fails.
pub trait ApprovalHook: Send + Sync + 'static {
    fn name(&self) -> &str;

    fn rule(&self) -> Option<AutomaticRule> {
        None
    }

    /// Whether the hook judges only while approvals are given elsewhere
    /// ([`crate::AuthoritySystem::approvals_here`] is false); under a local authority it is not
    /// asked.
    fn deferred_only(&self) -> bool {
        false
    }

    fn judge(&self, input: &ApprovalInput) -> ApprovalOpinion;
}

/// The registry of approval hooks.
pub struct ApprovalHooks;

impl ApprovalHooks {
    pub fn register(hook: Arc<dyn ApprovalHook>, cx: &mut gpui::App) {
        crate::landing_checks::register_approval_hook(hook, cx);
    }
}

/// Which task a chat works on, from the chat index; `None` for a chat it does not know.
pub type ChatTaskLookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// The `own-subtree` rule as a hook: an agent's change is approved inside the task subtree of its
/// chat, whose task comes from the chat index (`lookup`), never from the change. The chat itself
/// is bound only in this process: the host drops the chat of every author a peer sends
/// (`host_boundary.rs`), so a peer's agent change reads as from no chat and waits for a person.
pub struct OwnSubtreeHook {
    lookup: ChatTaskLookup,
}

impl OwnSubtreeHook {
    pub const NAME: &'static str = "own-subtree";

    pub fn new(lookup: ChatTaskLookup) -> Self {
        Self { lookup }
    }
}

impl ApprovalHook for OwnSubtreeHook {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn rule(&self) -> Option<AutomaticRule> {
        Some(AutomaticRule::OwnSubtree)
    }

    fn judge(&self, input: &ApprovalInput) -> ApprovalOpinion {
        let chat_task = input
            .meta
            .author
            .chat
            .as_deref()
            .and_then(|chat| (self.lookup)(chat));
        own_subtree(
            chat_task.as_deref(),
            input.summary,
            input.master,
            input.change,
        )
    }
}

/// Proof that a person, at a window, asks for an approval: built only by consuming a
/// `PersonAtKeyboard` (or a context still holding one), or by the host for a peer it verified.
/// It is neither `Clone` nor serializable, so it is used once.
pub(crate) struct PersonGrant {
    name: String,
    origin: GrantOrigin,
}

#[cfg(test)]
thread_local! {
    /// How many grants with no signed line this thread built, for the tests that check a path
    /// never builds one.
    pub(crate) static UNSIGNED_PEER_GRANTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Where a person's grant came from, which decides how its approval is signed.
pub(crate) enum GrantOrigin {
    /// A person at a window of this process: the approval is signed here, by the registered
    /// signer.
    Attested,
    /// A peer the host verified: the approval carries the line the peer signed, if any, checked
    /// against the statement this process computes.
    Peer { signed: Option<SignedApproval> },
    /// A person proven by `line`, the protected-change proof of an authority handoff they signed
    /// elsewhere, which the caller verified: the land approval of that handoff's definitions
    /// change carries the line, and the landing check verifies it again against the change
    /// ([`ProjectRepo::handoff_proof_state`]). Nothing is signed here.
    HandoffProof { line: String },
}

/// The definitions change of an authority handoff ([`ProjectRepo::handoff_between`]).
struct HandoffSpan {
    /// The commit the change is based on.
    base: String,
    /// The `[authority]` records before and after the change.
    old: AuthorityRecord,
    new: AuthorityRecord,
}

/// What [`ProjectRepo::handoff_proof_between`] checks a hand-over proof line against.
pub(crate) struct HandoffProofCheck<'a> {
    /// The commit the change is based on (master before it lands) and the change's tip (or the
    /// commit it landed as).
    pub(crate) base: &'a str,
    pub(crate) tip: &'a str,
    pub(crate) line: &'a str,
    /// The approver the land approval names.
    pub(crate) claimed_by: &'a str,
    pub(crate) trusted: Option<&'a dyn TrustedApprovers>,
    pub(crate) pinned_root: Option<&'a str>,
    pub(crate) policy: Option<&'a ApprovalPolicy>,
    /// Whether `tip` is the commit the change landed as, not its branch's tip (see
    /// [`ProjectRepo::handoff_between`]).
    pub(crate) landed: bool,
}

impl PersonGrant {
    /// Takes the attestation out of `ctx`; `None` when it has none (a clone, a context built
    /// without a window) or its author is not a person at the keyboard.
    pub(crate) fn from_context(ctx: &mut WorkContext) -> Option<Self> {
        if ctx.author.kind() != AuthorKind::Person {
            return None;
        }
        ctx.take_attestation()?;
        Some(Self {
            name: ctx.author.name.clone(),
            origin: GrantOrigin::Attested,
        })
    }

    /// The grant of a person at a window of this process, whose marker was consumed.
    pub(crate) fn attested(name: String) -> Self {
        Self {
            name,
            origin: GrantOrigin::Attested,
        }
    }

    /// The host's grant for a window it verified (`host_boundary.rs`), with no signed line.
    pub(crate) fn for_verified_peer(name: String) -> Self {
        #[cfg(test)]
        UNSIGNED_PEER_GRANTS.with(|count| count.set(count.get() + 1));
        Self {
            name,
            origin: GrantOrigin::Peer { signed: None },
        }
    }

    /// The host's grant for a window it verified that sent the line it signed.
    pub(crate) fn for_signed_peer(name: String, signed: SignedApproval) -> Self {
        Self {
            name,
            origin: GrantOrigin::Peer {
                signed: Some(signed),
            },
        }
    }

    /// The same person, proven by the hand-over proof `line` instead of signing here.
    pub(crate) fn with_handoff_proof(self, line: String) -> Self {
        Self {
            name: self.name,
            origin: GrantOrigin::HandoffProof { line },
        }
    }

    /// The name of the person, the grant used up: a move confirmed by a person lands both of
    /// its changes as that person's own.
    pub(crate) fn into_name(self) -> String {
        self.name
    }

    /// The name of the person.
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// Where the grant came from, which decides how its approval is signed.
    pub(crate) fn origin(&self) -> &GrantOrigin {
        &self.origin
    }

    #[cfg(test)]
    pub(crate) fn for_test(name: &str) -> Self {
        Self::attested(name.to_string())
    }
}

/// One approval row as the views show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalRow {
    pub change_id: String,
    pub author_patch_id: String,
    pub amend_patch_id: String,
    /// The branch tip the person approved; empty in a row written before it was kept.
    pub commit: String,
    pub basis: ApprovalBasis,
    pub name: String,
    pub at: DateTime<Utc>,
    /// The person's signed approval line; `None` in a row written unsigned or before rows were
    /// signed.
    pub signed: Option<String>,
    /// The id of the grant a row of basis `Grant` was written from; `None` in every other row.
    pub grant: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct ApprovalRecord {
    pub(crate) author_patch_id: String,
    #[serde(default)]
    pub(crate) amend_patch_id: String,
    #[serde(default)]
    pub(crate) commit: String,
    pub(crate) basis: ApprovalBasis,
    pub(crate) name: String,
    pub(crate) at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) signed: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) grant: Option<String>,
}

/// A change's author part: its last author commit (the branch tip without the amend commits the
/// engine recorded), the base it is diffed from, and the patch ids of the author part and of the
/// amendments on top.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AuthorPart {
    pub(crate) last_author: String,
    pub(crate) patch_id: String,
    pub(crate) amend_patch_id: String,
}

impl ProjectRepo {
    /// The author part of `row` with its branch at `tip`, based on `master`.
    pub(crate) async fn author_part(
        &self,
        row: &ChangeRow,
        tip: &str,
        master: &str,
    ) -> Result<AuthorPart> {
        let repository = &self.location.repository;
        let last_author = self.last_author_commit(row, tip).await?;
        let base = self
            .git
            .run(repository, &["merge-base", &last_author, master])
            .await
            .with_context(|| format!("finding the base of change {}", row.change_id))?;
        let patch_id = self.git.patch_id(repository, &base, &last_author).await?;
        let amend_patch_id = if last_author == tip {
            String::new()
        } else {
            self.git.patch_id(repository, &last_author, tip).await?
        };
        Ok(AuthorPart {
            last_author,
            patch_id,
            amend_patch_id,
        })
    }

    /// The last author commit of `row` with its branch at `tip`. Amend commits sit on top of the
    /// author's commits, so the commits from the oldest listed one the branch holds up to `tip`
    /// are amendments only when `tip` is the newest listed one the branch holds and every one of
    /// them is listed; a commit the author stacked on top (or between) makes the whole tip the
    /// author's part, which no earlier approval matches. One listed but not on the branch (a
    /// crash between the record and the branch move) is skipped, as when amendments are dropped.
    /// A commit is an amendment only because the engine listed it, never because of its subject.
    async fn last_author_commit(&self, row: &ChangeRow, tip: &str) -> Result<String> {
        let repository = &self.location.repository;
        let mut on_branch = Vec::new();
        for amend in &row.amend_commits {
            if self.git.is_ancestor(repository, &amend.commit, tip).await {
                on_branch.push(amend.commit.as_str());
            }
        }
        let (Some(oldest), Some(newest)) = (on_branch.first(), on_branch.last()) else {
            return Ok(tip.to_string());
        };
        if *newest != tip {
            return Ok(tip.to_string());
        }
        let author = self
            .git
            .rev_parse(repository, &format!("{oldest}^"))
            .await?;
        let range = self
            .git
            .run(repository, &["rev-list", &format!("{author}..{tip}")])
            .await
            .with_context(|| format!("listing the amendments of change {}", row.change_id))?;
        let all_listed = range
            .lines()
            .all(|commit| row.amend_commits.iter().any(|amend| amend.commit == commit));
        Ok(if all_listed { author } else { tip.to_string() })
    }

    /// The tip of `row`'s branch.
    pub(crate) async fn branch_tip(&self, row: &ChangeRow) -> Result<String> {
        Ok(self
            .git
            .rev_parse(
                &self.location.repository,
                &format!("refs/heads/{}", row.branch),
            )
            .await?)
    }

    /// Every approval row of `change_id`, oldest first.
    pub fn approvals(&self, change_id: &str) -> Result<Vec<ApprovalRow>> {
        let records = self.read_state(|read| read.approvals(change_id))?;
        records
            .iter()
            .map(|record| {
                let stored: ApprovalRecord =
                    toml::from_str(record).context("reading an approval row")?;
                Ok(ApprovalRow {
                    change_id: change_id.to_string(),
                    author_patch_id: stored.author_patch_id,
                    amend_patch_id: stored.amend_patch_id,
                    commit: stored.commit,
                    basis: stored.basis,
                    name: stored.name,
                    at: DateTime::parse_from_rfc3339(&stored.at)
                        .context("reading the time of an approval")?
                        .with_timezone(&Utc),
                    signed: stored.signed,
                    grant: stored.grant,
                })
            })
            .collect()
    }

    /// Writes a person's approval of `row` as its branch is now. The grant is consumed.
    pub(crate) async fn record_person_approval(
        &self,
        writer: &StateWriter,
        row: &ChangeRow,
        basis: ApprovalBasis,
        grant: PersonGrant,
        now: DateTime<Utc>,
    ) -> Result<ApprovalRow> {
        let (text, approval) = self.person_approval(row, basis, grant, now).await?;
        writer.transact(|tx| tx.add_approval(&row.change_id, &text))?;
        self.approval_recorded(&approval, row);
        Ok(approval)
    }

    /// The approval row of `grant` on `row`'s branch tip, and its stored text, without writing
    /// it: a caller adds it in its own transaction, then calls [`Self::approval_recorded`].
    /// Refused with [`APPROVALS_DEFERRED`] while approvals are given elsewhere, unless it is the
    /// land approval of an authority handoff's definitions change
    /// ([`Self::refuse_deferred_person_approval`]).
    pub(crate) async fn person_approval(
        &self,
        row: &ChangeRow,
        basis: ApprovalBasis,
        grant: PersonGrant,
        now: DateTime<Utc>,
    ) -> Result<(String, ApprovalRow)> {
        self.refuse_deferred_person_approval(row, basis).await?;
        let (statement, part) = self
            .approval_statement(row, basis, &grant.name, now)
            .await?;
        let tip = statement.commit.clone();
        let signed = match grant.origin {
            GrantOrigin::Attested => self.sign_approval(statement).await?,
            GrantOrigin::Peer { signed: None } => None,
            GrantOrigin::Peer {
                signed: Some(signed),
            } => {
                if !same_approval(&signed.statement, &statement) {
                    bail!(
                        "the signed approval sent for change {} is not of this change as it is now",
                        row.change_id
                    );
                }
                Some(signed.to_line())
            }
            GrantOrigin::HandoffProof { line } => {
                let state = self
                    .handoff_proof_state(row, &line, &grant.name, None, now)
                    .await?;
                if basis != ApprovalBasis::PersonLand
                    || matches!(state, RowState::Unverified { .. })
                {
                    bail!(
                        "the hand-over proof does not approve change {} as it is now",
                        row.change_id
                    );
                }
                Some(line)
            }
        };
        let record = ApprovalRecord {
            author_patch_id: part.patch_id.clone(),
            amend_patch_id: part.amend_patch_id.clone(),
            commit: tip.clone(),
            basis,
            name: grant.name.clone(),
            at: now.to_rfc3339_opts(SecondsFormat::Secs, true),
            signed: signed.clone(),
            grant: None,
        };
        let text = toml::to_string(&record).context("serializing an approval")?;
        Ok((
            text,
            ApprovalRow {
                change_id: row.change_id.clone(),
                author_patch_id: part.patch_id,
                amend_patch_id: part.amend_patch_id,
                commit: tip,
                basis,
                name: grant.name,
                at: now,
                signed,
                grant: None,
            },
        ))
    }

    /// The statement `approver` signs to approve `row` with `basis` as its branch is now, at
    /// `now`, and the change's author part. Refused when the change is no longer open.
    pub(crate) async fn approval_statement(
        &self,
        row: &ChangeRow,
        basis: ApprovalBasis,
        approver: &str,
        now: DateTime<Utc>,
    ) -> Result<(ApprovalStatement, AuthorPart)> {
        if !matches!(row.state, ChangeState::Open | ChangeState::Requested) {
            bail!("change {} is no longer open", row.change_id);
        }
        let tip = self.branch_tip(row).await?;
        let master = self.shown_commit().await?.0;
        let part = self.author_part(row, &tip, &master).await?;
        let statement = ApprovalStatement {
            project_id: self.location.id.clone(),
            change_id: row.change_id.clone(),
            author_patch_id: part.patch_id.clone(),
            amend_patch_id: part.amend_patch_id.clone(),
            commit: tip,
            base: None,
            adopted: Vec::new(),
            basis: statement_basis(basis),
            approver: approver.to_string(),
            key_id: String::new(),
            method: Method::Keyring,
            at: now.trunc_subsecs(0),
        };
        Ok((statement, part))
    }

    /// Signs `statement` with the registered signer and returns the signed line. With no signer
    /// or no key store this is [`NeedsSignature`]. A failed signing is returned.
    pub(crate) async fn sign_approval(
        &self,
        statement: ApprovalStatement,
    ) -> Result<Option<String>> {
        let Some(signer) = self.approval_signer() else {
            return Err(NeedsSignature { statement }.into());
        };
        match signer.sign(statement.clone()).await {
            Ok(signed) => {
                if !same_approval(&signed.statement, &statement) {
                    bail!("the approval signer signed a different statement");
                }
                Ok(Some(signed.to_line()))
            }
            Err(SignError::NoKeyStore(_)) => Err(NeedsSignature { statement }.into()),
            Err(error @ SignError::Failed(_)) => Err(error.into()),
        }
    }

    /// The one-shot grant `approver`, a person at a window of this process, signs of exactly
    /// `changes` in this project, valid from `now` for [`MOVE_GRANT_LIFETIME`]. Nothing is
    /// written. With no signer, or no key store, this is [`MOVE_NEEDS_A_SIGNATURE`]; a failed
    /// signing is returned; a grant that does not verify against the trusted approvers, which
    /// would approve nothing, is refused.
    pub(crate) async fn sign_changes_grant(
        &self,
        approver: &str,
        changes: &[String],
        now: DateTime<Utc>,
    ) -> Result<SignedGrant> {
        let now = now.trunc_subsecs(0);
        let mut grant = ApprovalGrant {
            grant_id: bongos_work_model::new_id(),
            project_id: self.location.id.clone(),
            approver: approver.to_string(),
            key_id: String::new(),
            scope: GrantScope::Changes(changes.to_vec()),
            created_at: now,
            expires_at: now + MOVE_GRANT_LIFETIME,
        };
        let Some(signer) = self.approval_signer() else {
            bail!(MOVE_NEEDS_A_SIGNATURE);
        };
        let signed = match signer.sign_grant(grant.clone()).await {
            Ok(signed) => signed,
            Err(SignError::NoKeyStore(reason)) => bail!("{MOVE_NEEDS_A_SIGNATURE}: {reason}"),
            Err(error @ SignError::Failed(_)) => return Err(error.into()),
        };
        grant.key_id = signed.grant.key_id.clone();
        if signed.grant != grant {
            bail!("the approval signer signed a different grant");
        }
        let trusted = self
            .approval_verifiers()
            .ok_or_else(|| anyhow!("there are no trusted approvers to verify the grant with"))?;
        verify_grant(&signed, trusted.as_ref()).map_err(|reason| {
            anyhow!(
                "the approval grant of {approver} does not verify: {}",
                reason
            )
        })?;
        Ok(signed)
    }

    /// Logs an approval written and wakes the landings waiting for one.
    pub(crate) fn approval_recorded(&self, approval: &ApprovalRow, row: &ChangeRow) {
        log::info!(
            "approved: {} {} (change {} on {} at {})",
            approval.basis.words(),
            approval.name,
            row.change_id,
            row.branch,
            short_commit(&approval.commit)
        );
        self.engine.signal.notify();
    }

    /// Whether approvals are given on this engine, as the project's opened authority system says
    /// ([`crate::AuthoritySystem::approvals_here`]). Before a system is opened the project is
    /// under its own store, where they are.
    pub fn approvals_here(&self) -> bool {
        self.opened_authority()
            .is_none_or(|system| system.approvals_here())
    }

    /// Refused with [`APPROVALS_DEFERRED`] while approvals are given elsewhere.
    pub fn refuse_deferred_approval(&self) -> Result<()> {
        if self.approvals_here() {
            Ok(())
        } else {
            bail!(APPROVALS_DEFERRED)
        }
    }

    /// [`Self::refuse_deferred_approval`] for a person's approval of `row` with `basis`, except
    /// the land approval of an authority handoff's definitions change
    /// ([`Self::is_handoff_change`]), the one recorded while approvals are given elsewhere:
    /// handing the project back to this engine is how they come back here. The change is read
    /// from the repository, never taken from the caller's word, so the host judges a window's
    /// approval by the change itself.
    pub(crate) async fn refuse_deferred_person_approval(
        &self,
        row: &ChangeRow,
        basis: ApprovalBasis,
    ) -> Result<()> {
        if self.approvals_here() {
            return Ok(());
        }
        if basis == ApprovalBasis::PersonLand {
            match self.is_handoff_change(row).await {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(error) => log::info!(
                    "reading whether change {} is a handoff's definitions change: {error:#}",
                    row.change_id
                ),
            }
        }
        bail!(APPROVALS_DEFERRED)
    }

    /// [`Self::refuse_deferred_person_approval`] of a person's land of `change_id`.
    pub(crate) async fn refuse_deferred_land(&self, change_id: &str) -> Result<()> {
        if self.approvals_here() {
            return Ok(());
        }
        let Some(row) = self.change(change_id)? else {
            bail!(APPROVALS_DEFERRED)
        };
        self.refuse_deferred_person_approval(&row, ApprovalBasis::PersonLand)
            .await
    }

    /// Whether `row`, as its branch is now, is the definitions change of an authority handoff:
    /// since it forked from master its commits change only the project file, only its
    /// `[authority]` table, raise the handoff number by exactly one, and carry a
    /// `Bongos-Handoff` trailer naming the new number.
    pub(crate) async fn is_handoff_change(&self, row: &ChangeRow) -> Result<bool> {
        let (base, tip) = self.handoff_range(row).await?;
        Ok(self.handoff_between(&base, &tip, true).await?.is_some())
    }

    /// The commits `row`'s branch, as it is now, spans: its fork point from master and its tip.
    async fn handoff_range(&self, row: &ChangeRow) -> Result<(String, String)> {
        let tip = self.branch_tip(row).await?;
        let master = self.shown_commit().await?.0;
        let base = self
            .git
            .run(&self.location.repository, &["merge-base", &master, &tip])
            .await?;
        Ok((base.trim().to_string(), tip))
    }

    /// The handoff `base..tip` makes, when it is the definitions change of an authority handoff
    /// ([`Self::is_handoff_change`]); else `None`. With `branch` false, `tip` is the commit a
    /// squashed landing made, whose message the engine wrote without the change's `Bongos-`
    /// trailers, so no `Bongos-Handoff` trailer is asked for: the number the record raises to is.
    async fn handoff_between(
        &self,
        base: &str,
        tip: &str,
        branch: bool,
    ) -> Result<Option<HandoffSpan>> {
        let repository = &self.location.repository;
        let project = format!("{DEFINITIONS_DIR}/{PROJECT_FILE}");
        let changed = self
            .git
            .run(
                repository,
                &["diff", "--name-only", "--no-renames", base, tip, "--"],
            )
            .await?;
        if !changed.lines().eq([project.as_str()]) {
            return Ok(None);
        }
        let messages = self
            .git
            .run(
                repository,
                &["log", "--format=%B%x00", &format!("{base}..{tip}")],
            )
            .await?;
        let trailer = messages.split('\0').find_map(parse_handoff_trailer);
        if branch && trailer.is_none() {
            return Ok(None);
        }
        let mut tables = self
            .git
            .cat_file_batch(
                repository,
                &[format!("{base}:{project}"), format!("{tip}:{project}")],
            )
            .await?
            .into_iter()
            .map(|bytes| {
                std::str::from_utf8(&bytes?)
                    .ok()?
                    .parse::<toml::Table>()
                    .ok()
            });
        let (Some(Some(mut old)), Some(Some(mut new))) = (tables.next(), tables.next()) else {
            return Ok(None);
        };
        let record = |table: Option<toml::Value>| match table {
            None => Some(AuthorityRecord::default()),
            Some(toml::Value::Table(table)) => AuthorityRecord::from_table(&table).ok(),
            Some(_) => None,
        };
        let old_authority = record(old.remove(AUTHORITY_NAMESPACE));
        let new_authority = record(new.remove(AUTHORITY_NAMESPACE));
        if old != new {
            return Ok(None);
        }
        Ok(match (old_authority, new_authority) {
            (Some(old), Some(new))
                if old.handoff.checked_add(1) == Some(new.handoff)
                    && (!branch || trailer == Some(new.handoff)) =>
            {
                Some(HandoffSpan {
                    base: base.to_string(),
                    old,
                    new,
                })
            }
            _ => None,
        })
    }

    /// The `[approval]` rule of the project file at `commit`: the rule the landing check of a
    /// change based on `commit` read from master. A file that is missing or does not read gives
    /// the strict rule.
    pub(crate) async fn approval_policy_at(&self, commit: &str) -> ApprovalPolicy {
        let object = format!("{commit}:{DEFINITIONS_DIR}/{PROJECT_FILE}");
        let text = match self
            .git
            .cat_file_batch(&self.location.repository, &[object])
            .await
        {
            Ok(mut contents) => contents.pop().flatten(),
            Err(_) => None,
        };
        text.and_then(|bytes| String::from_utf8(bytes).ok())
            .and_then(|text| toml::from_str::<ProjectFile>(&text).ok())
            .and_then(|project| ApprovalPolicy::parse(Some(&project)).ok())
            .unwrap_or_else(ApprovalPolicy::strict)
    }

    /// The state of `line`, a protected-change proof carried by `claimed_by`'s land approval of
    /// `row` ([`GrantOrigin::HandoffProof`]), at `now`, with `row` as its branch is now: see
    /// [`Self::handoff_proof_between`], against the trusted approvers and the root this project
    /// pinned. With no `policy` the `[approval]` rule is not asked (the landing check asks it).
    pub(crate) async fn handoff_proof_state(
        &self,
        row: &ChangeRow,
        line: &str,
        claimed_by: &str,
        policy: Option<&ApprovalPolicy>,
        now: DateTime<Utc>,
    ) -> Result<RowState> {
        let (base, tip) = self.handoff_range(row).await?;
        let trusted = self.approval_verifiers();
        let pinned_root = self.read_state(|read| read.meta(APPROVAL_ROOT_KEY_ID_KEY))?;
        self.handoff_proof_between(
            HandoffProofCheck {
                base: &base,
                tip: &tip,
                line,
                claimed_by,
                trusted: trusted.as_deref(),
                pinned_root: pinned_root.as_deref(),
                policy,
                landed: false,
            },
            now,
        )
        .await
    }

    /// The state of `check.line`, a protected-change proof carried by `check.claimed_by`'s land
    /// approval of the change `check.base..check.tip`, at `now`. It counts only while that range
    /// is the definitions change of an authority handoff ([`Self::handoff_between`]) and the
    /// proof is of exactly that handoff: this project, the verb `hand-over`, the handoff number
    /// the change makes, the plan digest of its direction and remote (to github: the new
    /// record's remote; to local: the old one's), and the definitions commit the change is
    /// based on (which fixes what the plan replaces). The proof must then verify against
    /// `check.trusted` and `check.pinned_root` as `check.claimed_by`'s, by a key not retired by
    /// `now`, under `check.policy` (master's `[approval]` rule, agents counted as unconfined, as
    /// the engine host counts them); with no policy the rule is not asked. An accepted proof is
    /// weaker: it was signed on another machine. Anything else is unverified.
    pub(crate) async fn handoff_proof_between(
        &self,
        check: HandoffProofCheck<'_>,
        now: DateTime<Utc>,
    ) -> Result<RowState> {
        let HandoffProofCheck {
            base,
            tip,
            line,
            claimed_by,
            trusted,
            pinned_root,
            policy,
            landed,
        } = check;
        let unverified = |reason| RowState::Unverified {
            claimed_by: claimed_by.to_string(),
            reason,
        };
        let Ok(signed) = SignedProtectedChange::from_line(line) else {
            return Ok(unverified(UnverifiedReason::SignatureMismatch));
        };
        let Some(span) = self.handoff_between(base, tip, !landed).await? else {
            return Ok(unverified(UnverifiedReason::OtherChange));
        };
        let HandoffSpan { base, old, new } = span;
        let (direction, remote) = match new.system.as_str() {
            GITHUB => ("to-github", new.remote.as_deref()),
            LOCAL => ("to-local", old.remote.as_deref()),
            _ => return Ok(unverified(UnverifiedReason::OtherChange)),
        };
        let statement = &signed.statement;
        let binds = remote.is_some_and(|remote| {
            statement.plan_digest == plan_handoff_digest(direction, new.handoff, remote)
        }) && statement.project_id == self.location.id
            && statement.verb == ProofVerb::HandOver
            && statement.handoff == Some(new.handoff)
            && statement.definitions_commit == base;
        if !binds {
            return Ok(unverified(UnverifiedReason::OtherChange));
        }
        if root_changed(trusted, pinned_root) {
            return Ok(unverified(UnverifiedReason::RootChanged));
        }
        let Some(trusted) = trusted else {
            return Ok(unverified(UnverifiedReason::UnknownKey));
        };
        let proof_policy = match policy {
            Some(policy) => ProofPolicy {
                weaker: match policy.weaker {
                    WeakerRule::Count => ProofWeakerRule::Count,
                    WeakerRule::Refuse => ProofWeakerRule::Refuse,
                },
                require_confined_agents: policy.require_confined_agents,
                paired_key_ids: policy.paired_key_ids.clone(),
                agents_confined: false,
            },
            // Confined agents make the rule accept every trusted key.
            None => ProofPolicy {
                weaker: ProofWeakerRule::Count,
                require_confined_agents: false,
                paired_key_ids: Vec::new(),
                agents_confined: true,
            },
        };
        let verified =
            match verify_person_proof(line, statement, trusted, pinned_root, &proof_policy, now) {
                Ok(verified) => verified,
                Err(refusal) => {
                    return Ok(unverified(match refusal {
                        ProofRefusal::NoProjectPin | ProofRefusal::PinMismatch { .. } => {
                            UnverifiedReason::RootChanged
                        }
                        ProofRefusal::NoApproversChain => UnverifiedReason::NoValidChain,
                        ProofRefusal::RetiredKey { .. } => UnverifiedReason::KeyRetired,
                        ProofRefusal::BadSignature | ProofRefusal::NotAProof => {
                            UnverifiedReason::SignatureMismatch
                        }
                        ProofRefusal::StatementDiffers => UnverifiedReason::OtherChange,
                        ProofRefusal::UntrustedKey { .. }
                        | ProofRefusal::NotAPairedKey { .. }
                        | ProofRefusal::WeakerRefused { .. } => UnverifiedReason::UnknownKey,
                    }));
                }
            };
        if verified.approver() != claimed_by {
            return Ok(unverified(UnverifiedReason::ApproverMismatch));
        }
        Ok(RowState::Weaker {
            approver: claimed_by.to_string(),
            method: Method::Paired {
                requested_on: String::new(),
            },
            reason: WeakerReason::Paired,
        })
    }

    /// `project: approve` of `change_id` by the person whose context `ctx` is: refused unless the
    /// context still holds the attestation of a person at a window (a clone holds none). The
    /// approval is of the change as its branch is now; a landing waiting for it goes on. Refused
    /// with [`APPROVALS_DEFERRED`] while approvals are given elsewhere.
    pub async fn approve(
        &self,
        change_id: &str,
        mut ctx: WorkContext,
        now: DateTime<Utc>,
    ) -> Result<ApprovalRow> {
        self.refuse_deferred_approval()?;
        let grant = PersonGrant::from_context(&mut ctx).ok_or_else(|| anyhow!(NEEDS_A_WINDOW))?;
        if self.writer_or_error().is_ok() || self.sink().is_none() {
            return self.approve_with(change_id, grant, now).await;
        }
        // Another process holds the writer: the approval travels to it signed here, with this
        // window's claim of the person, which it takes from a verified window alone, and the
        // row it wrote is read back from this process's reader.
        let name = grant.name.clone();
        self.approve_through_host(change_id, ApprovalBasis::PersonApprove, grant, now)
            .await?;
        self.approvals(change_id)?
            .into_iter()
            .rev()
            .find(|row| row.name == name && row.basis == ApprovalBasis::PersonApprove)
            .ok_or_else(|| anyhow!("the writer recorded no approval of {change_id}"))
    }

    /// `project: approve` of `change_id` by the person whose context `ctx` is, with `signed`, an
    /// approval that person signed elsewhere (on another machine, by pairing). Refused unless the
    /// context still holds the attestation of a person at a window, `signed` names that person,
    /// and it is taken here as the host takes a window's line ([`Self::signed_line_refusal`]): it
    /// states the approval as the change is now, is dated within the window around `now` and
    /// verifies against the trusted approvers. A
    /// refusal is a [`PresignedRefused`]. It then goes where [`Self::approve`]'s signed line goes:
    /// the row is written by this process when it holds the writer, else the line is sent to the
    /// process that does. Nothing is written or sent before the line is accepted.
    pub async fn approve_presigned(
        &self,
        change_id: &str,
        mut ctx: WorkContext,
        signed: SignedApproval,
        now: DateTime<Utc>,
    ) -> Result<ApprovalRow> {
        self.refuse_deferred_approval()?;
        let grant = PersonGrant::from_context(&mut ctx).ok_or_else(|| anyhow!(NEEDS_A_WINDOW))?;
        let name = grant.into_name();
        if signed.statement.approver != name {
            return Err(PresignedRefused::OtherApprover {
                signed: signed.statement.approver.clone(),
                name,
            }
            .into());
        }
        let row = self
            .change(change_id)?
            .ok_or_else(|| anyhow!("there is no change {change_id}"))?;
        let line = signed.to_line();
        let refused = self
            .signed_line_refusal(
                &row,
                ApprovalBasis::PersonApprove,
                &name,
                &signed,
                &line,
                now,
            )
            .await?;
        if let Some(refused) = refused {
            return Err(refused.into());
        }
        if self.writer_or_error().is_ok() || self.sink().is_none() {
            let grant = PersonGrant::for_signed_peer(name, signed);
            return self.approve_with(change_id, grant, now).await;
        }
        self.approve_through_host_with(
            change_id,
            ApprovalBasis::PersonApprove,
            name.clone(),
            Some(signed),
            now,
        )
        .await?;
        self.approvals(change_id)?
            .into_iter()
            .rev()
            .find(|row| row.name == name && row.basis == ApprovalBasis::PersonApprove)
            .ok_or_else(|| anyhow!("the writer recorded no approval of {change_id}"))
    }

    pub(crate) async fn approve_with(
        &self,
        change_id: &str,
        grant: PersonGrant,
        now: DateTime<Utc>,
    ) -> Result<ApprovalRow> {
        let writer = self.writer_or_error()?;
        let row = self
            .change(change_id)?
            .ok_or_else(|| anyhow!("there is no change {change_id}"))?;
        self.record_person_approval(&writer, &row, ApprovalBasis::PersonApprove, grant, now)
            .await
    }

    /// The host's side of a verified window's [`RepoCommand::Approve`]: `name`'s approval of
    /// `change_id` with `basis`, signed by the window as `line`.
    ///
    /// A line is taken only when it reads, states the approval the host computes now (project,
    /// change, author part, amendments, branch tip, basis and approver), verifies against the
    /// trusted approvers, and is dated near `now` ([`Self::peer_line`]); the row then carries it.
    /// Anything else is refused with [`NEEDS_A_SIGNED_APPROVAL`], and the claim is kept as an
    /// unsigned row, which counts for nothing. While approvals are given elsewhere every claim is
    /// refused with [`APPROVALS_DEFERRED`] and nothing is written, except the land approval of
    /// a change the host reads as an authority handoff's definitions change
    /// ([`Self::refuse_deferred_person_approval`]).
    pub(crate) async fn approve_for_peer(
        &self,
        change_id: &str,
        name: String,
        basis: ApprovalBasis,
        line: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<()> {
        if !self.approvals_here() && basis != ApprovalBasis::PersonLand {
            bail!(APPROVALS_DEFERRED);
        }
        let writer = self.writer_or_error()?;
        let row = self
            .change(change_id)?
            .ok_or_else(|| anyhow!("there is no change {change_id}"))?;
        self.refuse_deferred_person_approval(&row, basis).await?;
        if basis == ApprovalBasis::PersonEdit {
            bail!("a quick edit's approval travels with the edit");
        }
        if basis == ApprovalBasis::Grant {
            bail!("a grant's row is written only by the landing check");
        }
        let grant = match line {
            Some(line) => self
                .peer_line(&row, basis, &name, line, now)
                .await?
                .map(|signed| PersonGrant::for_signed_peer(name.clone(), signed)),
            None => None,
        };
        if let Some(grant) = grant {
            return self
                .record_peer_approval(&writer, &row, basis, grant, now)
                .await;
        }
        log::info!(
            "keeping the unverified approval claim of {name} on change {change_id}: it carries no signed approval the host accepts"
        );
        self.record_peer_approval(
            &writer,
            &row,
            basis,
            PersonGrant::for_verified_peer(name),
            now,
        )
        .await?;
        bail!(NEEDS_A_SIGNED_APPROVAL)
    }

    async fn record_peer_approval(
        &self,
        writer: &StateWriter,
        row: &ChangeRow,
        basis: ApprovalBasis,
        grant: PersonGrant,
        now: DateTime<Utc>,
    ) -> Result<()> {
        match basis {
            ApprovalBasis::PersonLand => self.record_land_approval(writer, row, grant, now).await,
            basis => self
                .record_person_approval(writer, row, basis, grant, now)
                .await
                .map(drop),
        }
    }

    /// `line` read as a signed approval, when it states `name`'s approval of `row` with `basis`
    /// as the change is now, is dated within [`SIGNED_LINE_SKEW`] after and [`SIGNED_LINE_MAX_AGE`]
    /// before `now` (the host's clock) and verifies; else `None`.
    async fn peer_line(
        &self,
        row: &ChangeRow,
        basis: ApprovalBasis,
        name: &str,
        line: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<SignedApproval>> {
        let Ok(signed) = SignedApproval::from_line(line) else {
            log::info!(
                "the signed approval sent for change {} does not read",
                row.change_id
            );
            return Ok(None);
        };
        let refused = self
            .signed_line_refusal(row, basis, name, &signed, line, now)
            .await?;
        if let Some(refused) = refused {
            log::info!(
                "the signed approval sent for change {} at the host's {now} is refused: {refused}",
                row.change_id
            );
            return Ok(None);
        }
        Ok(Some(signed))
    }

    /// Why `signed` (read from `line`), `name`'s approval of `row` with `basis`, is not taken at
    /// `now`: dated more than [`SIGNED_LINE_SKEW`] after or [`SIGNED_LINE_MAX_AGE`] before `now`,
    /// not of the change as it is now, or not verifying against the trusted
    /// approvers as `name`'s. `None` when it is taken.
    pub(crate) async fn signed_line_refusal(
        &self,
        row: &ChangeRow,
        basis: ApprovalBasis,
        name: &str,
        signed: &SignedApproval,
        line: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<PresignedRefused>> {
        let at = signed.statement.at;
        if at > now + SIGNED_LINE_SKEW {
            return Ok(Some(PresignedRefused::DatedAhead { at }));
        }
        if at < now - SIGNED_LINE_MAX_AGE {
            return Ok(Some(PresignedRefused::Expired { at }));
        }
        let (statement, part) = self.approval_statement(row, basis, name, now).await?;
        if !same_approval(&signed.statement, &statement) {
            return Ok(Some(PresignedRefused::OtherChange(row.change_id.clone())));
        }
        let expected = Expected {
            project_id: statement.project_id.clone(),
            change_id: statement.change_id.clone(),
            author_patch_id: part.patch_id.clone(),
            basis: statement.basis,
        };
        let pinned_root = self.read_state(|read| read.meta(APPROVAL_ROOT_KEY_ID_KEY))?;
        let state = row_state(
            Some(line),
            name,
            &part.amend_patch_id,
            now,
            self.approval_verifiers().as_deref(),
            pinned_root.as_deref(),
            &expected,
        );
        if let RowState::Unverified { reason, .. } = state {
            return Ok(Some(PresignedRefused::Unverified(reason.text())));
        }
        Ok(None)
    }

    /// Approves `change_id` with `basis` from a window of this process that does not hold the
    /// writer: the statement the host computes is checked against this process's own view of
    /// the change, signed here by the registered signer and sent with the person's claim. With
    /// no signer or no key store this is [`NeedsSignature`].
    /// The grant is consumed.
    pub(crate) async fn approve_through_host(
        &self,
        change_id: &str,
        basis: ApprovalBasis,
        grant: PersonGrant,
        now: DateTime<Utc>,
    ) -> Result<()> {
        self.approve_through_host_with(change_id, basis, grant.into_name(), None, now)
            .await
    }

    /// [`Self::approve_through_host`] for `name`, with `presigned` as the signed approval when the
    /// person signed it elsewhere, else signed here.
    async fn approve_through_host_with(
        &self,
        change_id: &str,
        basis: ApprovalBasis,
        name: String,
        presigned: Option<SignedApproval>,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let reply = self
            .send_command(RepoCommand::ApprovalStatement {
                change_id: change_id.to_string(),
                basis,
            })
            .await?;
        let RepoReply::ApprovalStatement { statement: sent } = reply else {
            bail!("unexpected answer to an approval statement: {reply:?}");
        };
        let mut sent = ApprovalStatement::from_signing_bytes(sent.as_bytes())
            .context("reading the host's approval statement")?;
        sent.approver = name.clone();
        let row = self
            .change(change_id)?
            .ok_or_else(|| anyhow!("there is no change {change_id}"))?;
        let (statement, _) = self.approval_statement(&row, basis, &name, now).await?;
        if !same_approval(&sent, &statement) {
            bail!(
                "the host's statement of change {change_id} is not the change as this window sees it; try again"
            );
        }
        let signed = match presigned {
            Some(signed) => {
                if !same_approval(&signed.statement, &statement) {
                    bail!(
                        "the signed approval of change {change_id} is not of this change as it is now"
                    );
                }
                Some(signed.to_line())
            }
            None => self.sign_approval(statement).await?,
        };
        self.send_command(RepoCommand::Approve {
            change_id: change_id.to_string(),
            person: PersonClaim { name },
            basis,
            signed,
        })
        .await?;
        Ok(())
    }

    /// The `PersonLand` approval of a landing the host runs, from a window of this process,
    /// written only when the change is the person's own (anyone else's still needs `project:
    /// approve`). A change that ended before the approval reached the host needs none.
    async fn approve_landing_through_host(
        &self,
        change_id: &str,
        grant: PersonGrant,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let row = self
            .change(change_id)?
            .ok_or_else(|| anyhow!("there is no change {change_id}"))?;
        let own = matches!(
            row.author.kind(),
            AuthorKind::Person | AuthorKind::PersonClaimed
        ) && row.author.name == grant.name;
        if !own {
            log::info!(
                "{} landed change {change_id} of {}; it needs project: approve",
                grant.name,
                row.author.name
            );
            return Ok(false);
        }
        match self
            .approve_through_host(change_id, ApprovalBasis::PersonLand, grant, now)
            .await
        {
            Ok(()) => Ok(true),
            Err(error) => match self.change(change_id)?.map(|row| row.state) {
                Some(ChangeState::Open | ChangeState::Requested) | None => Err(error),
                Some(_) => Ok(false),
            },
        }
    }

    /// `project: land` by a person, from a window of this process that does not hold the
    /// writer: the host lands with no person's claim, and once it answers that the landing waits
    /// for approval, the person's own change is approved through the host
    /// ([`Self::approve_through_host`], `PersonLand`), so the landing goes on there. Returns the
    /// landing's end when the host reached it, else that it waits.
    pub(crate) async fn land_through_host(
        &self,
        change_id: &str,
        request: LandRequest,
        grant: PersonGrant,
        now: DateTime<Utc>,
    ) -> Result<LandingResult> {
        let mode = request.mode;
        let reply = self
            .send_command(RepoCommand::Land {
                change_id: change_id.to_string(),
                request,
                person: None,
            })
            .await?;
        let reason = match reply {
            RepoReply::Done => None,
            RepoReply::Waiting { reason, .. } => {
                let wait = LandingWait::relayed(reason);
                if mode == LandMode::Land
                    && matches!(wait, LandingWait::Approval { .. })
                    && self
                        .approve_landing_through_host(change_id, grant, now)
                        .await?
                {
                    Some(LandingWait::LandingGoesOn)
                } else {
                    Some(wait)
                }
            }
            other => bail!("unexpected answer to a landing: {other:?}"),
        };
        if let Some(result) = self.landing_result(change_id)? {
            return Ok(result);
        }
        Ok(LandingResult::NoVerdict {
            reason: reason.unwrap_or(LandingWait::EndedInTheHost),
        })
    }

    /// `project: revert` of the landed change `change_id` by the person whose context `ctx`
    /// is, from a window of this process that does not hold the writer: the host makes the
    /// revert and lands it, and this window approves that landing as the person's own when
    /// `ctx` holds a person at the keyboard. Returns the revert's change id.
    pub async fn revert_through_host(
        &self,
        change_id: &str,
        mut ctx: WorkContext,
        now: DateTime<Utc>,
    ) -> Result<String> {
        let grant = PersonGrant::from_context(&mut ctx);
        let reply = self
            .send_command(RepoCommand::Revert {
                change_id: change_id.to_string(),
                author: ctx.author.clone(),
                person: None,
            })
            .await?;
        let RepoReply::Started {
            change_id: revert_id,
        } = reply
        else {
            bail!("unexpected answer to a revert: {reply:?}");
        };
        if let Some(grant) = grant {
            self.approve_landing_through_host(&revert_id, grant, now)
                .await?;
        }
        Ok(revert_id)
    }

    /// The person approval of `project: land` (a `PersonLand` row), written only when the change
    /// is the person's own; a person landing someone else's change still needs `project: approve`.
    /// Refused with [`APPROVALS_DEFERRED`] while approvals are given elsewhere, unless the change
    /// is an authority handoff's definitions change ([`Self::refuse_deferred_person_approval`]).
    pub(crate) async fn record_land_approval(
        &self,
        writer: &StateWriter,
        row: &ChangeRow,
        grant: PersonGrant,
        now: DateTime<Utc>,
    ) -> Result<()> {
        self.refuse_deferred_person_approval(row, ApprovalBasis::PersonLand)
            .await?;
        let own = matches!(
            row.author.kind(),
            AuthorKind::Person | AuthorKind::PersonClaimed
        ) && row.author.name == grant.name;
        if own {
            self.record_person_approval(writer, row, ApprovalBasis::PersonLand, grant, now)
                .await?;
        } else {
            log::info!(
                "{} landed change {} of {}; it needs project: approve",
                grant.name,
                row.change_id,
                row.author.name
            );
        }
        Ok(())
    }

    /// The opinion of the move rollback rule, when the coordinator recorded `row` as a rollback.
    async fn rollback(
        &self,
        row: &ChangeRow,
        part: &AuthorPart,
        master: &str,
    ) -> Result<Option<ApprovalOpinion>> {
        #[derive(Deserialize)]
        struct Rollback {
            move_id: String,
            target_commit: String,
            #[serde(default)]
            target_approved: bool,
        }
        let Some(value) =
            self.read_state(|read| read.kv(MOVE_ROLLBACK_NAMESPACE).get(&row.change_id))?
        else {
            return Ok(None);
        };
        let Ok(record) = value.try_into::<Rollback>() else {
            return Ok(Some(ApprovalOpinion::NeedsPerson(
                "the move's record of this rollback cannot be read".to_string(),
            )));
        };
        let repository = &self.location.repository;
        let author_tree = self.git.tree_of(repository, &part.last_author).await?;
        let revert = self
            .git
            .revert_tree(repository, &record.target_commit, master)
            .await?;
        Ok(Some(rollback_opinion(
            &record.move_id,
            record.target_approved,
            &author_tree,
            revert.as_deref(),
        )))
    }

    /// The approval rows of `row`'s current author part that count, and the waiting reason of
    /// each one that does not. A row counts only when its signature verifies against the trusted
    /// approvers, a weaker one unless the policy refuses weaker ones, and its signed statement
    /// names the row's amendments. Once the project pinned a root key, a
    /// trusted approvers file with another root verifies no row. `now` is the landing check's
    /// clock. The second list holds each counted row's signed line, in the same order. A land
    /// approval that carries a hand-over proof instead of a signed approval is verified by
    /// [`Self::handoff_proof_state`] under `policy`.
    async fn counted_rows(
        &self,
        row: &ChangeRow,
        part: &AuthorPart,
        policy: &ApprovalPolicy,
        now: DateTime<Utc>,
    ) -> Result<(Vec<PersonApproval>, Vec<Option<String>>, Vec<String>)> {
        let trusted = self.approval_verifiers();
        let pinned_root = self.read_state(|read| read.meta(APPROVAL_ROOT_KEY_ID_KEY))?;
        let mut counted = Vec::new();
        let mut signed = Vec::new();
        let mut not_counted = Vec::new();
        for approval in self.approvals(&row.change_id)? {
            // A grant's row never counts by itself: the grant is judged again every time.
            if approval.author_patch_id != part.patch_id || approval.basis == ApprovalBasis::Grant {
                continue;
            }
            let expected = Expected {
                project_id: self.location.id.clone(),
                change_id: row.change_id.clone(),
                author_patch_id: part.patch_id.clone(),
                basis: statement_basis(approval.basis),
            };
            let state = match approval.signed.as_deref() {
                Some(line)
                    if approval.basis == ApprovalBasis::PersonLand
                        && SignedProtectedChange::from_line(line).is_ok() =>
                {
                    self.handoff_proof_state(row, line, &approval.name, Some(policy), now)
                        .await?
                }
                line => row_state(
                    line,
                    &approval.name,
                    &approval.amend_patch_id,
                    now,
                    trusted.as_deref(),
                    pinned_root.as_deref(),
                    &expected,
                ),
            };
            let counts = match &state {
                RowState::Verified { .. } => true,
                RowState::Weaker { .. } => policy.weaker == WeakerRule::Count,
                RowState::Unverified { .. } => false,
            };
            if !counts {
                not_counted.push(not_counted_reason(&state));
                continue;
            }
            counted.push(PersonApproval {
                basis: approval.basis,
                name: approval.name,
                amend_patch_id: approval.amend_patch_id,
            });
            signed.push(approval.signed);
        }
        Ok((counted, signed, not_counted))
    }

    /// Check 9 on the change `row` whose branch is at `tip`, checked by `run`: its result (stored
    /// under the author patch id), the verdict, and what approved it as a landing records it
    /// (`None` unless approved), at `now`. A check-only run (`check_only`) writes no grant's row
    /// and records nothing of what approved it.
    pub(crate) async fn judge_approval(
        &self,
        writer: &StateWriter,
        row: &ChangeRow,
        run: &mut CheckRun,
        tip: &str,
        now: DateTime<Utc>,
        check_only: bool,
    ) -> Result<(ApprovalVerdict, CheckResult, Option<LandedApproval>)> {
        let master = run.facts.master_commit.clone();
        let part = self.author_part(row, tip, &master).await?;
        let master_project = run
            .facts
            .master
            .definitions
            .as_ref()
            .ok()
            .and_then(|tree| tree.project.as_ref());
        let policy = ApprovalPolicy::parse(master_project).unwrap_or_else(|problems| {
            log::error!(
                "master's approval policy cannot be read ({}); every change needs a person",
                problems.join("; ")
            );
            ApprovalPolicy::strict()
        });
        let (rows, signed, not_counted) = self.counted_rows(row, &part, &policy, now).await?;
        let kind = row.author.kind();
        let active = policy.rule_for(kind);
        let mut rule_opinions = Vec::new();
        let mut hook_opinions = Vec::new();
        let mut granted = None;
        let verdict = match (&run.facts.master.definitions, &run.facts.new.definitions) {
            (Ok(master_tree), Ok(change_tree)) => {
                let (master_tree, change_tree) = (master_tree.clone(), change_tree.clone());
                self.pin(run).await?;
                // The hooks see the change's stored author, the one whose kind chose the rule,
                // whatever author the landing request named.
                let mut meta = run.meta.clone();
                meta.author = row.author.clone();
                let check_input = run.input();
                let stamp_paths: Vec<RelPath> = run
                    .registry
                    .amending
                    .iter()
                    .flat_map(|check| check.stamp_paths())
                    .collect();
                let input = ApprovalInput {
                    change_id: &row.change_id,
                    project_id: &self.location.id,
                    summary: &run.facts.summary,
                    meta: &meta,
                    live: &run.live,
                    master: &master_tree,
                    change: &change_tree,
                    master_root: check_input.master_root,
                    change_root: check_input.root,
                    stamp_paths: &stamp_paths,
                };
                let approvals_here = self.approvals_here();
                for hook in &run.registry.approval_hooks {
                    if hook.deferred_only() && approvals_here {
                        continue;
                    }
                    match hook.rule() {
                        None => hook_opinions.push((hook.name().to_string(), hook.judge(&input))),
                        Some(rule) if Some(rule) == active => {
                            rule_opinions.push((hook.name().to_string(), hook.judge(&input)))
                        }
                        Some(_) => {}
                    }
                }
                let rollback = self.rollback(row, &part, &master).await?;
                // A hook that implements no rule, or the move rollback rule, holding the change
                // for a person is satisfied by a person's row alone, never by a grant.
                let held = hook_opinions
                    .iter()
                    .map(|(_, opinion)| opinion)
                    .chain(rollback.as_ref())
                    .any(|opinion| matches!(opinion, ApprovalOpinion::NeedsPerson(_)));
                let verdict = judge(&Judgment {
                    policy: &policy,
                    author_kind: kind,
                    rows: &rows,
                    amend_patch_id: &part.amend_patch_id,
                    rule_opinions: &rule_opinions,
                    hook_opinions: &hook_opinions,
                    rollback,
                });
                // With no person's row that counts, a person's earlier grant may stand in for
                // one, but only while approvals are given here: a grant recorded before the
                // authority moved them elsewhere is not honored. While they are given elsewhere,
                // master's unattended-approvals setting may approve a job's change instead.
                match verdict {
                    ApprovalVerdict::NeedsPerson { reasons } if !held && !approvals_here => {
                        match unattended_approval(
                            check_input.master_root,
                            &master,
                            kind,
                            &rule_opinions,
                        ) {
                            Some(line) => ApprovalVerdict::Approved { line },
                            None => ApprovalVerdict::NeedsPerson {
                                reasons: reasons
                                    .into_iter()
                                    .chain([APPROVALS_DEFERRED.to_string()])
                                    .collect(),
                            },
                        }
                    }
                    ApprovalVerdict::NeedsPerson { reasons } if !held => {
                        match self.covering_grant(
                            &row.change_id,
                            kind,
                            &run.facts.summary,
                            &master_tree,
                            &change_tree,
                            now,
                        )? {
                            Some(signed) => {
                                let line = grant_line(&signed.grant);
                                granted = Some(signed);
                                ApprovalVerdict::Approved { line }
                            }
                            None => ApprovalVerdict::NeedsPerson { reasons },
                        }
                    }
                    verdict => verdict,
                }
            }
            _ => ApprovalVerdict::NeedsPerson {
                reasons: vec!["the definitions do not parse".to_string()],
            },
        };
        // A row that does not count says why, before what the judgment still waits for.
        let verdict = match verdict {
            ApprovalVerdict::NeedsPerson { reasons } if !not_counted.is_empty() => {
                ApprovalVerdict::NeedsPerson {
                    reasons: not_counted.into_iter().chain(reasons).collect(),
                }
            }
            verdict => verdict,
        };
        let outcome = match verdict.waiting_reason() {
            None => CheckOutcome::Pass,
            Some(reason) => CheckOutcome::no_verdict(reason),
        };
        let result = CheckResult {
            check: APPROVAL_CHECK.to_string(),
            tree: run.tree().to_string(),
            stamp: format!("{} {}", part.patch_id, part.amend_patch_id)
                .trim()
                .to_string(),
            outcome,
            ran_on: None,
        };
        self.store_result(writer, &row.change_id, &result)?;
        let landed = match (&verdict, granted) {
            _ if check_only => None,
            (ApprovalVerdict::Approved { .. }, Some(signed)) => {
                let text = self.record_grant_row(writer, row, &part, tip, &signed, now)?;
                Some(LandedApproval::Grant {
                    grant: signed.to_line(),
                    row: text,
                })
            }
            (ApprovalVerdict::Approved { line }, None) => {
                Some(landed_approval(line, &rows, &signed))
            }
            (ApprovalVerdict::NeedsPerson { .. }, _) => None,
        };
        Ok((verdict, result, landed))
    }
}

/// The settings file whose `[approvals] unattended` lets a job's change land with no person while
/// approvals are given elsewhere, under `definitions/`.
const HOSTED_SETTINGS_FILE: &str = "github.toml";

/// The approval line of a change judged as `kind` that waits only for a person while approvals
/// are given elsewhere, when master's settings (under the materialized master tree
/// `master_root`, at `master_commit`) have unattended approvals on: only a job's change (an
/// agent's, a workflow's or a healer's), and only when no hook of the active rule
/// (`rule_opinions`) asks for a person. The no-rule hooks asking for one hold the change before
/// this is asked. The value is master's, never the change's, and a file that cannot be read
/// leaves it off.
fn unattended_approval(
    master_root: &Path,
    master_commit: &str,
    kind: AuthorKind,
    rule_opinions: &[(String, ApprovalOpinion)],
) -> Option<String> {
    if !matches!(
        kind,
        AuthorKind::Agent | AuthorKind::Workflow | AuthorKind::Healer
    ) {
        return None;
    }
    if rule_opinions
        .iter()
        .any(|(_, opinion)| matches!(opinion, ApprovalOpinion::NeedsPerson(_)))
    {
        return None;
    }
    let text = std::fs::read_to_string(
        master_root
            .join(DEFINITIONS_DIR)
            .join(GITHUB_DIR)
            .join(HOSTED_SETTINGS_FILE),
    )
    .ok()?;
    let setting = unattended_approvals(Some(&text));
    if let Some(problem) = &setting.problem {
        log::error!("unattended approvals are off: {problem}");
    }
    setting.on.then(|| unattended_line(master_commit))
}

/// What a landing records as the approval of the approved verdict `line`, judged from the counted
/// `rows` (whose signed lines are `signed`). A person's approval records every counted row: their
/// signed lines (only verified rows count). Anything else approved by a rule records the verdict's line.
fn landed_approval(
    line: &str,
    rows: &[PersonApproval],
    signed: &[Option<String>],
) -> LandedApproval {
    if !rows.iter().any(|row| person_line(row) == line) {
        return LandedApproval::Automatic {
            line: line.to_string(),
        };
    }
    LandedApproval::Person {
        rows: signed.iter().flatten().cloned().collect(),
    }
}

/// The first eight hex digits of `commit`, as a person reads it.
pub(crate) fn short_commit(commit: &str) -> &str {
    &commit[..commit.len().min(8)]
}

/// The log line of an approved verdict.
pub(crate) fn approved_line(verdict: &ApprovalVerdict) -> Option<String> {
    match verdict {
        ApprovalVerdict::Approved { line } => Some(line.clone()),
        ApprovalVerdict::NeedsPerson { .. } => None,
    }
}
