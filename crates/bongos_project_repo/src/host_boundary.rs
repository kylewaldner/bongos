//! Where the project's host takes commands and state writes from other processes (feature 48's
//! socket calls it once per request, with the [`PeerIdentity`] read when the connection was
//! accepted). A command's [`PersonClaim`] becomes a person's approval only when the peer may
//! attest a person: a window running this executable. Otherwise the command is applied with its
//! author as a claimed person, which approves nothing, and the change waits for `project:
//! approve` from a verified window.
//!
//! The host never signs. A window's `Approve` carries the line the window signed over the
//! statement `ApprovalStatement` returned, which the host checks against the statement it
//! computes now. A line for any other approval is refused, and so is an approval without a line
//! or with one that does not verify. An adoption (`AdoptStatement`, `Adopt`) is checked the same
//! way, and a refused one adopts nothing. A person's `QuickEdit` from a verified window is
//! answered with the statement to sign and a token, and written only when `QuickEditFinish`
//! brings a line the host takes.

use anyhow::{Result, anyhow, bail};
use bongos_project_repo_model::{Author, AuthorKind};
use chrono::{DateTime, Utc};
use futures::StreamExt as _;
use futures::future::Either;

use crate::approval::{NEEDS_A_WINDOW, PersonGrant};
use crate::backup::SnapshotReason;
use crate::create::ProjectRepo;
use crate::landing::{LandMode, LandRequest, LandingEvent, LandingResult};
use crate::outcome::LandingWait;
use crate::peer::PeerIdentity;
use crate::sink::{PersonClaim, RepoCommand, RepoReply};
use crate::state_ops::StateOp;

/// Why a restore, or stopping work for one, from a peer that is not a verified window is
/// refused.
pub const RESTORE_NEEDS_A_WINDOW: &str =
    "restoring needs a person at a bongos window; the request did not come from a verified window";

/// The host side of one project's commands from other processes.
pub struct HostBoundary {
    repo: ProjectRepo,
}

/// `author` as it is after crossing a process boundary: a person becomes a claimed person, and
/// the chat it claims to act in and the proposal it claims to write are dropped. An automatic
/// approval rule (`own-subtree`) trusts the chat of an author, and a proposal's working copy is
/// named for it and approved by `project: approve` of that proposal, so only this process binds
/// either: an author built here, by the store's writer for a chat or proposal of this process. No
/// peer is bound to a chat or a proposal by anything the host can verify, so a peer's agent change
/// has neither and waits for a person.
pub(crate) fn as_received(author: &Author) -> Result<Author> {
    let mut received: Author = serde_json::from_value(serde_json::to_value(author)?)?;
    received.chat = None;
    received.proposal = None;
    Ok(received)
}

/// The person's grant for `claim`, only from a peer that may attest a person.
fn grant(claim: Option<PersonClaim>, peer: &PeerIdentity) -> Option<PersonGrant> {
    let claim = claim?;
    if !peer.may_attest_person() {
        log::info!(
            "not trusting the person claim of pid {} ({:?}, same executable: {})",
            peer.pid(),
            peer.client(),
            peer.same_executable()
        );
        return None;
    }
    Some(PersonGrant::for_verified_peer(claim.name))
}

impl HostBoundary {
    pub fn new(repo: ProjectRepo) -> Self {
        Self { repo }
    }

    /// Runs `command` from `peer`, with the checks registered in the app.
    pub fn accept(
        &self,
        command: RepoCommand,
        peer: &PeerIdentity,
        cx: &gpui::App,
    ) -> gpui::Task<Result<RepoReply>> {
        self.repo.use_registered_checks(cx);
        let boundary = Self {
            repo: self.repo.clone(),
        };
        let peer = peer.clone();
        gpui::AppContext::background_spawn(cx, async move {
            boundary.accept_now(command, &peer, Utc::now()).await
        })
    }

    /// [`Self::accept`] without an app, at `now`.
    pub async fn accept_now(
        &self,
        command: RepoCommand,
        peer: &PeerIdentity,
        now: DateTime<Utc>,
    ) -> Result<RepoReply> {
        match command {
            RepoCommand::Approve {
                change_id,
                person,
                basis,
                signed,
            } => {
                // The claim names the person; the approval counts only by the line the window
                // signed, which the host checks and never makes.
                let name = person.name.clone();
                grant(Some(person), peer).ok_or_else(|| {
                    anyhow!("{NEEDS_A_WINDOW}; the request did not come from a verified window")
                })?;
                self.repo
                    .approve_for_peer(&change_id, name, basis, signed.as_deref(), now)
                    .await?;
                Ok(RepoReply::Done)
            }
            RepoCommand::ApprovalStatement { change_id, basis } => {
                let row = self
                    .repo
                    .change(&change_id)?
                    .ok_or_else(|| anyhow!("there is no change {change_id}"))?;
                let (statement, _) = self.repo.approval_statement(&row, basis, "", now).await?;
                Ok(RepoReply::ApprovalStatement {
                    statement: String::from_utf8(statement.signing_bytes())?,
                })
            }
            RepoCommand::AdoptStatement { commit, split } => {
                let statement = self
                    .repo
                    .adoption_statement(&commit, split, "", now)
                    .await?;
                Ok(RepoReply::ApprovalStatement {
                    statement: String::from_utf8(statement.signing_bytes())?,
                })
            }
            RepoCommand::Adopt {
                commit,
                split,
                person,
                signed,
            } => {
                // As for an approval: the claim names the person, and the adoption goes on only
                // by the line the window signed, which the host checks and never makes.
                let name = person.name.clone();
                grant(Some(person), peer).ok_or_else(|| {
                    anyhow!("{NEEDS_A_WINDOW}; the request did not come from a verified window")
                })?;
                let commit = self
                    .repo
                    .adopt_for_peer(&commit, split, name, signed.as_deref(), now)
                    .await?;
                Ok(RepoReply::Adopted { commit })
            }
            RepoCommand::Land {
                change_id,
                mut request,
                person,
            } => {
                request.meta.author = as_received(&request.meta.author)?;
                let grant = grant(person, peer);
                if !peer.may_attest_person() {
                    self.repo
                        .land_granted(&change_id, request, grant, now)
                        .await?;
                    return Ok(RepoReply::Done);
                }
                self.land_for_window(change_id, request, grant, now).await
            }
            RepoCommand::QuickEdit { mut edit, person } => {
                edit.meta.author = as_received(&edit.meta.author)?;
                // As in-process: only a person's own edit is a person's edit. A claim sent with
                // an agent's, a workflow's or an unattributed edit approves nothing.
                let person = person.filter(|_| {
                    matches!(
                        edit.meta.author.kind(),
                        AuthorKind::Person | AuthorKind::PersonClaimed
                    )
                });
                let grant = grant(person, peer);
                if let Some(grant) = grant {
                    // The host never signs: the person's edit waits for the line the window
                    // signs over the statement, and nothing of it is written until then.
                    let (token, statement) = self
                        .repo
                        .await_quick_edit_approval(edit, grant.into_name(), now)
                        .await?;
                    return Ok(RepoReply::NeedsApproval { token, statement });
                }
                let started = self.repo.start_quick_edit(edit, grant, now).await?;
                Ok(self.land_started(started.change_id))
            }
            RepoCommand::QuickEditFinish { token, signed } => {
                if !peer.may_attest_person() {
                    bail!("{NEEDS_A_WINDOW}; the request did not come from a verified window");
                }
                let started = self
                    .repo
                    .finish_quick_edit_approval(&token, &signed, now)
                    .await?;
                Ok(self.land_started(started.change_id))
            }
            RepoCommand::Revert {
                change_id,
                author,
                person,
            } => {
                let author = as_received(&author)?;
                // As for a quick edit: only a person's own revert is a person's landing. A claim
                // sent with an agent's, a workflow's or an unattributed revert approves nothing.
                let person = person.filter(|_| {
                    matches!(
                        author.kind(),
                        AuthorKind::Person | AuthorKind::PersonClaimed
                    )
                });
                let grant = grant(person, peer);
                // Everything that can fail runs before the revert makes its working copy, so a
                // failure leaves none behind.
                let request = LandRequest {
                    meta: self.repo.revert_meta(&change_id, &author)?,
                    mode: LandMode::Land,
                };
                let copy = self.repo.revert(&change_id, &author, now).await?;
                let repo = self.repo.clone();
                let revert_id = copy.change_id.clone();
                // The landing runs on, as a quick edit's does.
                smol::spawn(async move {
                    if let Err(error) = repo
                        .land_granted(&revert_id, request, grant, Utc::now())
                        .await
                    {
                        log::error!("landing the revert {revert_id}: {error:#}");
                    }
                })
                .detach();
                Ok(RepoReply::Started {
                    change_id: copy.change_id,
                })
            }
            RepoCommand::Abandon { change_id } => {
                self.repo
                    .abandon_now(&change_id, now)
                    .await
                    .map_err(|error| anyhow!("{error}"))?;
                Ok(RepoReply::Done)
            }
            RepoCommand::ShowHistory { filter } => Ok(RepoReply::History {
                entries: self.repo.change_history(&filter, now).await?,
            }),
            RepoCommand::SnapshotNow { reason } => {
                // Skipping the gap is a person's call: from any other peer a manual snapshot
                // waits for the gap like a job end's, so no peer can flood the state branch.
                let reason = if reason == SnapshotReason::Manual && !peer.may_attest_person() {
                    SnapshotReason::JobEnd
                } else {
                    reason
                };
                Ok(RepoReply::Snapshot {
                    outcome: self.repo.snapshot_now(reason, now).await?,
                })
            }
            RepoCommand::BackupNow => {
                let outcome = if peer.may_attest_person() {
                    self.repo.backup_now(now).await?
                } else {
                    // As above: the gap and the push's retry pause hold for other peers.
                    let outcome = self.repo.snapshot_now(SnapshotReason::JobEnd, now).await?;
                    self.repo.spawn_push(now, false);
                    outcome
                };
                Ok(RepoReply::Snapshot { outcome })
            }
            RepoCommand::BackupStatus => Ok(RepoReply::BackupStatus {
                status: Box::new(self.repo.backup_status(now).await?),
            }),
            RepoCommand::RestoreCandidates => Ok(RepoReply::RestoreCandidates {
                candidates: self.repo.restore_candidates().await?,
            }),
            RepoCommand::RestorePreview { source } => Ok(RepoReply::RestorePreview {
                preview: Box::new(self.repo.restore_preview(&source).await?),
            }),
            RepoCommand::Restore { source, person } => {
                // Replacing every task's state is a person's call, as an approval is.
                grant(Some(person), peer).ok_or_else(|| anyhow!(RESTORE_NEEDS_A_WINDOW))?;
                // Under a system that keeps the state on its remote, snapshots are not the
                // state: the restore imports every record from the remote instead.
                if let Some(restored) = self.repo.restore_from_opened_authority().await? {
                    return Ok(RepoReply::Restore {
                        outcome: restored.into(),
                    });
                }
                Ok(RepoReply::Restore {
                    outcome: self.repo.restore(&source, now).await?,
                })
            }
            RepoCommand::StopAtJobBoundary { person } => {
                grant(Some(person), peer).ok_or_else(|| anyhow!(RESTORE_NEEDS_A_WINDOW))?;
                Ok(RepoReply::Stopping {
                    problems: self.repo.stop_at_job_boundary(),
                })
            }
            // The grant's signature is what is trusted, never the peer that sends it.
            RepoCommand::AddGrant { signed } => {
                self.repo.add_grant_here(&signed, now)?;
                Ok(RepoReply::Done)
            }
            RepoCommand::RevokeGrant { grant_id } => {
                self.repo.revoke_grant_here(&grant_id, now)?;
                Ok(RepoReply::Done)
            }
        }
    }

    /// Lands the started quick edit `change_id` on its own task: the caller hears of it through
    /// the landing events.
    fn land_started(&self, change_id: String) -> RepoReply {
        let repo = self.repo.clone();
        let landing_id = change_id.clone();
        smol::spawn(async move {
            let now = repo.engine.clock_or(Utc::now());
            if let Err(error) = repo.land_quick_edit(&landing_id, now).await {
                log::error!("landing the quick edit {landing_id}: {error:#}");
            }
        })
        .detach();
        RepoReply::Started { change_id }
    }

    /// A verified window's landing of `change_id`: answered when it ends, or as soon as it waits
    /// (for approval or a split master), while it goes on here; a change already landing here
    /// is answered with what that landing waits for now. The window sends the person's signed
    /// approval of a landing that waits for one.
    async fn land_for_window(
        &self,
        change_id: String,
        request: LandRequest,
        grant: Option<PersonGrant>,
        now: DateTime<Utc>,
    ) -> Result<RepoReply> {
        // Listening before the landing starts, so its first wait is never missed.
        let mut events = self.repo.landing_events();
        let repo = self.repo.clone();
        let landing_id = change_id.clone();
        let mut landing = smol::spawn(async move {
            let ended = repo.land_granted(&landing_id, request, grant, now).await;
            if let Err(error) = &ended {
                log::error!("landing {landing_id} for a window: {error:#}");
            }
            ended
        });
        let waits = async {
            while let Some((id, event)) = events.next().await {
                if id == change_id
                    && let LandingEvent::Waiting { reason, .. } = event
                {
                    return Some(reason);
                }
            }
            None
        };
        futures::pin_mut!(waits);
        let first = match futures::future::select(&mut landing, waits).await {
            Either::Left((ended, _)) => Either::Left(ended),
            Either::Right((waiting, _)) => Either::Right(waiting),
        };
        match first {
            // The change was already landing here: that landing goes on and reports its end, so
            // the window is told what it waits for now (for approval, the window then sends the
            // person's signed approval), never that it ended.
            Either::Left(Ok(LandingResult::NoVerdict {
                reason: reason @ LandingWait::AlreadyLanding,
            })) => {
                let reason = match self.repo.landing_status(&change_id) {
                    Some(LandingEvent::Waiting { reason, .. }) => reason.to_string(),
                    _ => reason.to_string(),
                };
                Ok(RepoReply::Waiting { change_id, reason })
            }
            Either::Left(ended) => {
                ended?;
                Ok(RepoReply::Done)
            }
            Either::Right(Some(reason)) => {
                landing.detach();
                Ok(RepoReply::Waiting {
                    change_id,
                    reason: reason.to_string(),
                })
            }
            Either::Right(None) => {
                landing.await?;
                Ok(RepoReply::Done)
            }
        }
    }

    /// Applies state ops sent by `peer`. `origin` only labels history and is taken as received:
    /// at most a claimed person. State ops need no approval.
    pub fn apply(&self, ops: Vec<StateOp>, origin: Author, peer: &PeerIdentity) -> Result<()> {
        let origin = as_received(&origin)?;
        let writer = self.repo.writer_or_error()?;
        let notes = writer.transact_with(&origin, &ops, |tx| tx.apply_ops(&ops))?;
        for note in notes {
            log::info!("{note} (from pid {})", peer.pid());
        }
        Ok(())
    }
}
