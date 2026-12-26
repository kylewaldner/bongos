//! Detection of a forged flip of the project's authority on the remote main.
//!
//! The `[authority]` table of the project's definitions changes only by a person's handoff,
//! which records the handoff ref `state/v1/handoff/<n>` of its new number on the remote. A
//! commit of the remote main that changes the table without that ref is a forged flip. The
//! adoption of the remote main ([`ProjectRepo::adopt_remote_main`]) already stops before such a
//! commit and answers [`Adoption::Held`]; the [`FlipDetector`] derives the forged flip from that
//! answer, so the detector and the adoption always agree on the commit:
//!
//! - after each good fetch (the adoption the cache's refresh starts, see
//!   [`crate::landing::AdoptOnRefresh`]) a held adoption stops the connection
//!   ([`ConnectionControl::set_forged_flip`]), with a reason naming the commit, and offers a
//!   "needs you" item ([`FlipDetector::needs_you`]); an adoption that reached the remote main
//!   ends the stop, so a reverted flip clears itself;
//! - a failed fetch runs no adoption, so it decides nothing: no stop is set or cleared;
//! - the stop is not stored. Every good fetch derives it again from the remote main, so a
//!   process that crashed or reopened stops again at its first good fetch, until the flip is
//!   confirmed or reverted;
//! - [`FlipDetector::confirm_flip`], a person's action at a window, records the handoff ref for
//!   the commit on the remote and adopts again, which goes on past the commit. The ref is the
//!   only record of the confirmation: every engine on the remote is released by it at its next
//!   good fetch.
//!
//! The `Bongos-Handoff` trailer is stripped from landed commits, so only the handoff ref counts.
//!
//! [`ProjectRepo::adopt_remote_main`]: bongos_project_repo::ProjectRepo::adopt_remote_main

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use bongos_project_repo::{Adoption, Identity, PushFailure, RefSwap, WeakProjectRepo};
use bongos_project_repo_model::PersonAtKeyboard;
use bongos_project_repo_model::authority::RecordKey;
use gpui::BackgroundExecutor;

use crate::connection::{ConnectionControl, forged_flip_reason};
use crate::store::{RecordFile, RemoteStore, write_record_commit};

/// The refusal of a flip's confirmation from a window an attached agent drives (or while agent
/// input runs): only a person at a bongos window confirms a handoff.
pub const CONFIRM_NEEDS_A_PERSON: &str =
    "confirming a handoff needs a person at a bongos window; nothing was recorded";

/// The "needs you" item of a forged flip: what the caller posts where a person sees it. This
/// crate reaches no attention list of its own, so the item is offered as data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlipNeedsYou {
    /// The project whose writes are stopped.
    pub project_id: String,
    /// The main commit that changed the authority without a handoff.
    pub commit: String,
    /// What happened, as the connection's status says it.
    pub message: String,
    /// What a person can do about it.
    pub action: String,
}

/// What a [`FlipDetector`] works with.
#[derive(Clone)]
pub struct FlipConfig {
    /// The project, as the "needs you" item names it.
    pub project_id: String,
    /// The project's repository, which adopts the remote main.
    pub repo: WeakProjectRepo,
    /// The remote store, whose remote the handoff ref is recorded on.
    pub store: RemoteStore,
    /// The connection the forged flip stops.
    pub connection: ConnectionControl,
    pub executor: BackgroundExecutor,
    /// How long recording the handoff ref may take.
    pub network_timeout: Duration,
}

/// Derives forged flips from the adoptions of the remote main and lets a person confirm one.
/// Cloning shares the detector.
#[derive(Clone)]
pub struct FlipDetector {
    inner: Arc<FlipConfig>,
}

impl FlipDetector {
    /// A detector of `config`'s project.
    pub fn new(config: FlipConfig) -> Self {
        FlipDetector {
            inner: Arc::new(config),
        }
    }

    /// Stops or releases the connection after an adoption that decided: [`Adoption::Held`] is a
    /// forged flip at its commit; [`Adoption::Adopted`] and [`Adoption::Unchanged`] reached the
    /// remote main, so no flip is in its way. A rewritten or deferred adoption decides nothing
    /// about a flip. Every adoption but those two ends the wait for the first check
    /// ([`ConnectionControl::await_flip_check`]).
    pub fn observe(&self, adoption: &Adoption) {
        let connection = &self.inner.connection;
        match adoption {
            Adoption::Held { commit, .. } => {
                if connection.forged_flip().as_deref() != Some(commit.as_str()) {
                    log::error!(
                        "project {}: {}",
                        self.inner.project_id,
                        forged_flip_reason(commit)
                    );
                }
                connection.set_forged_flip(Some(commit.clone()));
            }
            Adoption::Adopted { .. } | Adoption::Unchanged => connection.set_forged_flip(None),
            Adoption::Rewritten { .. } | Adoption::Deferred { .. } => {}
        }
        if !matches!(
            adoption,
            Adoption::Rewritten { .. } | Adoption::Deferred { .. }
        ) {
            connection.flip_checked();
        }
    }

    /// Refuses writes until the first adoption that decided (or [`Self::no_remote_main`]); the
    /// hook that adopts the remote main after each refresh calls it once, when registered.
    pub fn await_first_check(&self) {
        self.inner.connection.await_flip_check();
    }

    /// Ends the wait for the first check when the project does not land on a remote main: no
    /// adoption runs there, so no forged flip can be found.
    pub fn no_remote_main(&self) {
        self.inner.connection.flip_checked();
    }

    /// The commit of the forged flip that stops writes now, if one does.
    pub fn forged(&self) -> Option<String> {
        self.inner.connection.forged_flip()
    }

    /// Whether the first adoption that decides about a flip has not run yet.
    pub fn check_pending(&self) -> bool {
        self.inner.connection.flip_check_pending()
    }

    /// The "needs you" item of the forged flip that stops writes now, if one does.
    pub fn needs_you(&self) -> Option<FlipNeedsYou> {
        let commit = self.forged()?;
        let short = commit.get(..7).unwrap_or(&commit).to_string();
        Some(FlipNeedsYou {
            project_id: self.inner.project_id.clone(),
            message: forged_flip_reason(&commit),
            action: format!(
                "confirm the handoff of main commit {short} if a person made it, or land a \
                 change that reverts it"
            ),
            commit,
        })
    }

    /// Confirms the authority change of main commit `commit`, a person's action at a window:
    /// records the handoff ref `state/v1/handoff/<n>` of the commit's new handoff number on the
    /// remote (kept as it is when another engine recorded it first), then adopts the remote main
    /// again, which goes on past the commit, and observes that adoption. Fails, recording
    /// nothing, for a commit other than the forged flip that stops writes now ([`Self::forged`]),
    /// for one that does not raise the handoff number (only a revert undoes that) or while the
    /// remote cannot be reached. The commit's first parent names the last confirmed authority,
    /// since the adoption holds at the first unconfirmed change, so the handoff number is
    /// compared with the parent's. The ref is written outside the connection's
    /// write budget, since a forged flip stops the connection.
    pub async fn confirm_flip(&self, person: PersonAtKeyboard, commit: &str) -> Result<Adoption> {
        // An attached agent's keys or clicks never confirm a handoff.
        if person.is_refused() {
            bail!(CONFIRM_NEEDS_A_PERSON);
        }
        if self.forged().as_deref() != Some(commit) {
            bail!("main commit {commit} is not the forged flip that stops writes now");
        }
        let repo = self
            .inner
            .repo
            .upgrade()
            .ok_or_else(|| anyhow!("the project is closed"))?;
        let (old, new) = repo
            .authority_handoff_change(commit)
            .await?
            .with_context(|| format!("main commit {commit} has no readable [authority] table"))?;
        if new <= old {
            bail!(
                "main commit {commit} does not hand the authority over (handoff {old} to {new}); \
                 land a change that reverts it"
            );
        }
        self.record_handoff(new, commit).await?;
        let adoption = repo
            .adopt_fetched_remote_main()
            .await?
            .ok_or_else(|| anyhow!("this project does not land on a remote main"))?;
        self.observe(&adoption);
        Ok(adoption)
    }

    /// Creates the handoff ref of `handoff` on the remote, confirming `commit`; one already
    /// there is kept.
    async fn record_handoff(&self, handoff: u64, commit: &str) -> Result<()> {
        record_handoff_ref(
            &self.inner.store,
            &self.inner.executor,
            self.inner.network_timeout,
            handoff,
            commit,
        )
        .await
    }
}

/// Creates the handoff ref `state/v1/handoff/<handoff>` on `store`'s remote, confirming main
/// commit `commit`; one already there (recorded by another engine first) is kept. The ref is
/// written alone, with no lease of the meta record.
pub(crate) async fn record_handoff_ref(
    store: &RemoteStore,
    executor: &BackgroundExecutor,
    network_timeout: Duration,
    handoff: u64,
    commit: &str,
) -> Result<()> {
    let config = &store.inner.config;
    let reference = RecordKey::Handoff(handoff).ref_name();
    if remote_has(store, executor, network_timeout, &reference).await? {
        return Ok(());
    }
    let record = write_record_commit(
        &config.git,
        &config.directory,
        &Identity::default(),
        &RecordFile::new(handoff, format!("confirms main commit {commit}")),
        &[],
        &format!(
            "bongos handoff {handoff}\n\nconfirms: {commit}\nengine: {}\n",
            config.engine
        ),
    )
    .await?;
    let swap = RefSwap {
        reference: reference.clone(),
        new: Some(record),
        expected: None,
    };
    let pushed = config
        .git
        .push_cas(
            &config.directory,
            &config.remote,
            &[swap],
            executor.timer(network_timeout),
        )
        .await;
    match pushed {
        Ok(()) => Ok(()),
        // Created by another engine meanwhile: confirmed all the same.
        Err(PushFailure::Stale)
            if remote_has(store, executor, network_timeout, &reference).await? =>
        {
            Ok(())
        }
        Err(failure) => Err(anyhow!("recording {reference} on the remote: {failure}")),
    }
}

/// Whether `store`'s remote has `reference`.
async fn remote_has(
    store: &RemoteStore,
    executor: &BackgroundExecutor,
    network_timeout: Duration,
    reference: &str,
) -> Result<bool> {
    let config = &store.inner.config;
    let listed = config
        .git
        .list_remote_refs(
            &config.directory,
            &config.remote,
            &[reference],
            executor.timer(network_timeout),
        )
        .await
        .map_err(|failure| anyhow!("reading {reference} on the remote: {failure}"))?;
    Ok(listed.iter().any(|(name, _)| name == reference))
}
