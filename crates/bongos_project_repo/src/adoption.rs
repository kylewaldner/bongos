//! A person's signed approval of an adoption: `project: approve` of an outside commit and
//! `project: resolve split`. Both take commits into master that bongos did not land, so both are
//! approved like a landing: the person signs a statement of basis `adopt` naming the adopted tip
//! (`commit`), the commit master was at for bongos before (`base`: the verified commit for an
//! outside change, bongos' own commit for a split) and every first-parent commit from `base` to
//! the tip (`adopted`). The signed line is recorded in [`ADOPTED_APPROVALS_NAMESPACE`] under each
//! adopted commit, and for a split under the merge the resolution makes, in the adoption's own
//! state transaction.
//!
//! While signed approvals are enforced, no signed approval means no adoption. Otherwise an
//! adoption without one goes on as before approvals were signed, and its row carries no line.

use anyhow::{Context as _, Result, anyhow, bail};
use bongos_approvals_model::{
    ApprovalStatement, Basis, Expected, Method, RowState, SignedApproval,
};
use chrono::{DateTime, SecondsFormat, SubsecRound as _, Utc};
use serde::{Deserialize, Serialize};

use crate::approval::{
    GrantOrigin, NEEDS_A_SIGNED_APPROVAL, PersonGrant, SIGNED_LINE_MAX_AGE, SIGNED_LINE_SKEW,
};
use crate::create::{MAIN_BRANCH, ProjectRepo};
use crate::integrity::{APPROVAL_ROOT_KEY_ID_KEY, row_state, same_approval};
use crate::sink::{PersonClaim, RepoCommand, RepoReply};
use crate::state::StateTx;

/// The `kv` namespace of adoption approvals, keyed by the adopted commit (and the merge of a
/// split's resolution). Only an adoption writes it.
pub const ADOPTED_APPROVALS_NAMESPACE: &str = "adopted-approvals";

/// One adoption approval, as recorded under each commit it took into master.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdoptionRow {
    /// The adopted tip.
    pub tip: String,
    /// The commit master was at for bongos before the adoption.
    pub base: String,
    /// The person who approved it.
    pub name: String,
    /// When, in RFC 3339.
    pub at: String,
    /// The person's signed approval line; `None` in a row written unsigned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed: Option<String>,
}

/// Whether `signed` states the same adoption as `statement`: the approval's fields, and the
/// base and adopted commits.
pub(crate) fn same_adoption(signed: &ApprovalStatement, statement: &ApprovalStatement) -> bool {
    same_approval(signed, statement)
        && signed.base == statement.base
        && signed.adopted == statement.adopted
}

/// The adoption's row, signed by `signed` or not, at `now`.
pub(crate) fn adoption_row(
    statement: &ApprovalStatement,
    signed: Option<String>,
    now: DateTime<Utc>,
) -> AdoptionRow {
    AdoptionRow {
        tip: statement.commit.clone(),
        base: statement.base.clone().unwrap_or_default(),
        name: statement.approver.clone(),
        at: now.to_rfc3339_opts(SecondsFormat::Secs, true),
        signed,
    }
}

/// Records `row` under every commit `statement` adopted and under `extra` (a split's merge).
pub(crate) fn record_adoption(
    tx: &mut StateTx,
    statement: &ApprovalStatement,
    row: &AdoptionRow,
    extra: Option<&str>,
) -> Result<()> {
    let value = toml::Value::try_from(row).context("serializing an adoption approval")?;
    let mut kv = tx.kv(ADOPTED_APPROVALS_NAMESPACE);
    for commit in statement.adopted.iter().map(String::as_str).chain(extra) {
        kv.put(commit, value.clone())?;
    }
    Ok(())
}

impl ProjectRepo {
    /// The adoption approval recorded under `commit`, if one was.
    pub fn adopted_approval(&self, commit: &str) -> Result<Option<AdoptionRow>> {
        self.read_state(|read| read.kv(ADOPTED_APPROVALS_NAMESPACE).get(commit))?
            .map(|value| {
                value
                    .try_into::<AdoptionRow>()
                    .context("reading an adoption approval")
            })
            .transpose()
    }

    /// The statement `approver` signs to adopt `commit`, master's tip, at `now`: over the
    /// verified commit for an outside change, over bongos' commit of the split master when
    /// `split`. Refused when `commit` is not master's tip or there is nothing to adopt.
    pub(crate) async fn adoption_statement(
        &self,
        commit: &str,
        split: bool,
        approver: &str,
        now: DateTime<Utc>,
    ) -> Result<ApprovalStatement> {
        let repository = &self.location.repository;
        let main = self.git.rev_parse(repository, MAIN_BRANCH).await?;
        if main != commit {
            bail!("master is at {main}, not at {commit}; there is nothing to adopt there");
        }
        let base = if split {
            self.split_master()?
                .context("master is not split")?
                .verified
        } else {
            let verified = self.shown_commit().await?.0;
            if !self.git.is_ancestor(repository, &verified, commit).await {
                bail!("{commit} is not a fast-forward of the verified commit {verified}");
            }
            verified
        };
        self.adoption_statement_over(&base, commit, approver, now)
            .await
    }

    /// The adoption statement of `tip` over `base` by `approver` at `now`.
    pub(crate) async fn adoption_statement_over(
        &self,
        base: &str,
        tip: &str,
        approver: &str,
        now: DateTime<Utc>,
    ) -> Result<ApprovalStatement> {
        let listed = self
            .git
            .run(
                &self.location.repository,
                &[
                    "rev-list",
                    "--first-parent",
                    "--reverse",
                    &format!("{base}..{tip}"),
                ],
            )
            .await
            .with_context(|| format!("listing the commits from {base} to {tip}"))?;
        let adopted: Vec<String> = listed.lines().map(str::to_string).collect();
        if adopted.is_empty() {
            bail!("there is nothing to adopt from {base} to {tip}");
        }
        Ok(ApprovalStatement {
            project_id: self.location.id.clone(),
            change_id: String::new(),
            author_patch_id: String::new(),
            amend_patch_id: String::new(),
            commit: tip.to_string(),
            base: Some(base.to_string()),
            adopted,
            basis: Basis::Adopt,
            approver: approver.to_string(),
            key_id: String::new(),
            method: Method::Keyring,
            at: now.trunc_subsecs(0),
        })
    }

    /// The signed line of an adoption by `origin` of `statement`: signed here for a person at a
    /// window of this process ([`Self::sign_approval`]: refused while enforced with no signer),
    /// the peer's line when it states this very adoption, and none from a peer that sent none
    /// (taken by the host only while signed approvals are not enforced).
    pub(crate) async fn adoption_line(
        &self,
        origin: &GrantOrigin,
        statement: &ApprovalStatement,
    ) -> Result<Option<String>> {
        match origin {
            GrantOrigin::Attested => {
                let signed = self.sign_approval(statement.clone()).await?;
                if let Some(line) = &signed {
                    let read = SignedApproval::from_line(line)?;
                    if !same_adoption(&read.statement, statement) {
                        bail!("the approval signer signed a different adoption");
                    }
                }
                Ok(signed)
            }
            GrantOrigin::Peer { signed: None } => Ok(None),
            GrantOrigin::Peer {
                signed: Some(signed),
            } => {
                if !same_adoption(&signed.statement, statement) {
                    bail!(
                        "the signed approval is not of the adoption of {} as it is now",
                        statement.commit
                    );
                }
                Ok(Some(signed.to_line()))
            }
        }
    }

    /// The host's side of a verified window's [`RepoCommand::Adopt`]: `name`'s adoption of
    /// `commit` (a split's resolution when `split`), signed by the window as `line`. A line is
    /// taken only when it reads, states the adoption the host computes now, is dated near `now`
    /// and, while signed approvals are enforced, verifies against the trusted approvers. Anything
    /// else is refused with [`NEEDS_A_SIGNED_APPROVAL`] and adopts nothing; with enforcement off
    /// a claim with no line adopts unsigned, as before adoptions were signed. Returns the new
    /// verified commit.
    pub(crate) async fn adopt_for_peer(
        &self,
        commit: &str,
        split: bool,
        name: String,
        line: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<String> {
        let enforced = self.approval_integrity_enforced();
        let statement = self.adoption_statement(commit, split, &name, now).await?;
        let grant = match line {
            Some(line) => match self.peer_adoption_line(&statement, line, now, enforced)? {
                Some(signed) => PersonGrant::for_signed_peer(name.clone(), signed),
                None => bail!(NEEDS_A_SIGNED_APPROVAL),
            },
            None if !enforced => PersonGrant::for_verified_peer(name.clone()),
            None => {
                log::info!(
                    "refusing the unsigned adoption claim of {name} on {commit}: approval integrity is enforced"
                );
                bail!(NEEDS_A_SIGNED_APPROVAL)
            }
        };
        let author = claimed_person(&name)?;
        if split {
            let resolved = self
                .resolve_split_as(
                    crate::SplitResolution::KeepBongos,
                    &author,
                    grant,
                    now,
                    Some(commit),
                )
                .await?;
            Ok(resolved.merge)
        } else {
            self.approve_outside_as(&author, grant, now, Some(commit))
                .await
        }
    }

    /// `line` read as a signed adoption of `statement`, when it states it, is dated within
    /// [`SIGNED_LINE_SKEW`] after and [`SIGNED_LINE_MAX_AGE`] before `now` and, when `verify`,
    /// verifies against the trusted approvers as the statement's approver's; else `None`.
    fn peer_adoption_line(
        &self,
        statement: &ApprovalStatement,
        line: &str,
        now: DateTime<Utc>,
        verify: bool,
    ) -> Result<Option<SignedApproval>> {
        let Ok(signed) = SignedApproval::from_line(line) else {
            log::info!("the signed adoption of {} does not read", statement.commit);
            return Ok(None);
        };
        let at = signed.statement.at;
        let refused = if at > now + SIGNED_LINE_SKEW {
            Some("dated ahead of the host's clock")
        } else if at < now - SIGNED_LINE_MAX_AGE {
            Some("dated too long ago")
        } else if !same_adoption(&signed.statement, statement) {
            Some("not of this adoption as it is now")
        } else {
            None
        };
        if let Some(refused) = refused {
            log::info!(
                "the signed adoption of {} is refused: {refused}",
                statement.commit
            );
            return Ok(None);
        }
        if verify {
            let expected = Expected {
                project_id: statement.project_id.clone(),
                change_id: statement.change_id.clone(),
                author_patch_id: statement.author_patch_id.clone(),
                basis: Basis::Adopt,
            };
            let pinned_root = self.read_state(|read| read.meta(APPROVAL_ROOT_KEY_ID_KEY))?;
            let state = row_state(
                Some(line),
                &statement.approver,
                &statement.amend_patch_id,
                now,
                self.approval_verifiers().as_deref(),
                pinned_root.as_deref(),
                &expected,
            );
            if let RowState::Unverified { reason, .. } = state {
                log::info!(
                    "the signed adoption of {} does not verify: {reason}",
                    statement.commit
                );
                return Ok(None);
            }
        }
        Ok(Some(signed))
    }

    /// Adopts `commit` (a split's resolution when `split`) from a window of this process that
    /// does not hold the writer: the statement the host computes is checked against this
    /// process's own view, signed here and sent with the person's claim. Returns the new
    /// verified commit.
    pub(crate) async fn adopt_through_host(
        &self,
        commit: &str,
        split: bool,
        name: String,
        now: DateTime<Utc>,
    ) -> Result<String> {
        let reply = self
            .send_command(RepoCommand::AdoptStatement {
                commit: commit.to_string(),
                split,
            })
            .await?;
        let RepoReply::ApprovalStatement { statement: sent } = reply else {
            bail!("unexpected answer to an adoption statement: {reply:?}");
        };
        let mut sent = ApprovalStatement::from_signing_bytes(sent.as_bytes())
            .context("reading the host's adoption statement")?;
        sent.approver = name.clone();
        let statement = self.adoption_statement(commit, split, &name, now).await?;
        if !same_adoption(&sent, &statement) {
            bail!(
                "the host's statement of the adoption of {commit} is not master as this window sees it; try again"
            );
        }
        let signed = self.sign_approval(statement).await?;
        let reply = self
            .send_command(RepoCommand::Adopt {
                commit: commit.to_string(),
                split,
                person: PersonClaim { name },
                signed,
            })
            .await?;
        match reply {
            RepoReply::Adopted { commit } => Ok(commit),
            other => Err(anyhow!("unexpected answer to an adoption: {other:?}")),
        }
    }
}

/// A person named by a peer, as the host takes one: a claimed person.
fn claimed_person(name: &str) -> Result<bongos_project_repo_model::Author> {
    Ok(serde_json::from_value(
        serde_json::json!({ "kind": "person", "name": name }),
    )?)
}
