//! Master against the verified commit: what the ref watch and every landing check before they
//! go on, the recovery of a landing a crash interrupted, the adoption of an approved outside
//! commit, the adoption of a remote main that is the truth (an authority whose landings go
//! through its remote), and the resolution of a split master. `main` only ever fast-forwards:
//! nothing here moves it backwards, adopts a commit that is not a fast-forward, or resets state.
//!
//! "Ours" is always a hash the state store recorded (the verified commit, the landing in
//! flight, a resolution), never a trailer: an outside commit that carries `Bongos-` trailers is
//! still an outside commit.

use std::collections::{BTreeSet, HashMap};

use anyhow::{Context as _, Result, anyhow, bail};
use bongos_project_repo_model::PersonAtKeyboard;
use bongos_project_repo_model::authority::{AuthorityRecord, LOCAL, RecordKey, refs};
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, PROJECT_FILE};
use bongos_work_model::commands::Context as WorkContext;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::adoption::{adoption_row, record_adoption};
use crate::approval::{NEEDS_A_WINDOW, PersonGrant};
use crate::authority::{AUTHORITY_NAMESPACE, FetchedMain, RemoteMain};
use crate::changes::ChangeState;
use crate::create::{MAIN_BRANCH, ProjectRepo};
use crate::git::{CommitId, Identity, TreeRef};
use crate::landing::{
    InFlight, LANDING_IN_FLIGHT_KEY, LandingRecord, MASTER_IS_SPLIT, ProbePoint, REF_MOVE_BACKOFF,
    RefMove, RepoEvent, backoff,
};
use crate::landing_queue::{Holder, LandingLock, LockRefused};
use crate::loader::load_definition_tree;
use crate::outcome::LandingRefusal;
use crate::state::StateWriter;
use crate::working_copies::WorkingCopy;

pub(crate) const MASTER_SPLIT_KEY: &str = "master_split";
pub(crate) const OUTSIDE_CHANGE_KEY: &str = "outside_change";
pub(crate) const PUSH_FAILURE_KEY: &str = "push_failure";
/// How many times [`ProjectRepo::check_master`] reads again while landings move the state.
const MASTER_CHECK_ATTEMPTS: usize = 8;

/// The refusal of `project: revert` for anything that is not a landing.
pub const NOT_A_LANDING: &str =
    "this commit was not a landing; to undo an outside change, land a change that reverses it";
/// Why landings are refused while an outside change waits for approval.
pub const UNAPPROVED_OUTSIDE_CHANGE: &str =
    "master has an unapproved outside change; approve or reset it";

/// Who holds the landing lock while the remote main is adopted.
const ADOPTION_HOLDER: &str = "adoption of the remote main";
/// The name an adoption's marker of a move in flight carries; it is not a change.
pub(crate) const ADOPTION_IN_FLIGHT: &str = "remote main adoption";
/// How a landing on a remote main begins its answer while the adoption of the remote main is
/// held before an `[authority]` change that no handoff ref confirms; the commit follows.
pub const UNCONFIRMED_AUTHORITY_CHANGE: &str =
    "the remote main changes [authority] without a handoff ref at";

/// What [`ProjectRepo::adopt_remote_main`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Adoption {
    /// Main, the verified commit and the remote main already agree (or the remote has no main).
    Unchanged,
    /// Local main, the verified commit and the verified definitions moved to `commit`.
    Adopted { commit: String },
    /// `commit` changes `[authority]` without a matching handoff ref, so the adoption stopped
    /// at its parent, `at` (which may be where main already was). Adopting again once the handoff
    /// ref is recorded goes on past it.
    Held { at: String, commit: String },
    /// `main` is not a fast-forward of the verified commit: the remote main, or this machine's
    /// main. Nothing moved.
    Rewritten { main: String, verified: String },
    /// Not adopted now, for `reason` (the landing lock is held, a landing is in flight, master
    /// is split); a later landing or refresh adopts.
    Deferred { reason: String },
}

/// Master was changed outside bongos while `change_id` was landing. The state is at
/// `verified`; `main` is `main`; before the landing both were `old`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitMaster {
    pub change_id: String,
    pub main: String,
    pub verified: String,
    pub old: String,
}

/// A commit on master that bongos did not land, with the deterministic checks' verdict on it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutsideChange {
    pub commit: String,
    pub passed: bool,
    #[serde(default)]
    pub problems: Vec<String>,
}

/// Where master is against the verified commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MasterStatus {
    Clean,
    /// A landing is between its state transaction and its ref move.
    InFlight,
    Split(SplitMaster),
    /// A fast-forward of the verified commit that bongos did not land; the engine keeps the
    /// verified commit until a person approves it.
    Outside(OutsideChange),
    /// `main` is not a fast-forward of the verified commit.
    Rewritten {
        main: String,
        verified: String,
    },
}

impl MasterStatus {
    /// Why a landing is refused in this state.
    pub fn refusal(&self) -> LandingRefusal {
        match self {
            MasterStatus::Clean => LandingRefusal::MasterClean,
            MasterStatus::InFlight => LandingRefusal::LandingInFlight,
            MasterStatus::Split(_) => LandingRefusal::MasterSplit,
            MasterStatus::Outside(_) => LandingRefusal::UnapprovedOutsideChange,
            MasterStatus::Rewritten { verified, .. } => LandingRefusal::MasterRewritten {
                verified: verified.clone(),
            },
        }
    }

    /// The line the landing view and the Work view show, if any.
    pub fn warning(&self) -> Option<String> {
        match self {
            MasterStatus::Clean | MasterStatus::InFlight => None,
            MasterStatus::Split(split) => Some(format!(
                "master was changed outside bongos while {} was landing: main is {}, bongos is at {}",
                split.change_id,
                short(&split.main),
                short(&split.verified)
            )),
            MasterStatus::Outside(outside) => Some(format!(
                "master was changed outside landing; using the verified commit until {} is approved",
                short(&outside.commit)
            )),
            MasterStatus::Rewritten { .. } => Some(self.refusal().to_string()),
        }
    }
}

fn short(commit: &str) -> &str {
    &commit[..commit.len().min(8)]
}

/// What startup found of a landing a crash interrupted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Recovery {
    Nothing,
    /// The landing of `commit` was completed from the recorded hashes.
    Completed {
        commit: String,
    },
    Split(SplitMaster),
}

/// The two ways a person resolves a split master.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SplitResolution {
    KeepBongos,
    /// Keep bongos, then bring the outside change in as an unattributed working copy that lands
    /// through the normal path.
    KeepBongosAndBringIn,
}

/// What resolving a split master made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    /// The "ours" merge: the tree of bongos' commit, parents that commit and `outside`.
    pub merge: String,
    /// The tip of master the merge took in.
    pub outside: String,
    /// Every outside commit, saved on `refs/bongos/outside/<hash>`.
    pub saved: Vec<String>,
    pub brought_in: Option<WorkingCopy>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ResolutionRecord {
    change_id: String,
    outside: String,
    saved: Vec<String>,
    keep: SplitResolution,
    by: String,
    generation: u64,
}

/// One entry of `project: show history`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryRow {
    pub commit: String,
    pub kind: HistoryKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryKind {
    Landing {
        change_id: String,
        subject: String,
    },
    /// A split master's "ours" merge, which is not a landing.
    SplitResolution {
        outside: String,
    },
}

/// The ref that keeps bongos' commit of a split master from being pruned until the split is
/// resolved.
pub fn landed_ref(commit: &str) -> String {
    format!("refs/bongos/landed/{commit}")
}

/// The ref an outside commit is saved on when a split is resolved.
pub fn outside_ref(commit: &str) -> String {
    format!("refs/bongos/outside/{commit}")
}

/// The `[authority]` table of one commit's project file, as far as it reads.
#[derive(PartialEq)]
enum AuthorityTable {
    /// The table; `None` when the file has none (or there is no file).
    Read(Option<toml::Value>),
    /// The file does not parse; its bytes.
    Unreadable(Vec<u8>),
}

impl AuthorityTable {
    fn read(bytes: Option<Vec<u8>>) -> Self {
        let Some(bytes) = bytes else {
            return AuthorityTable::Read(None);
        };
        match std::str::from_utf8(&bytes)
            .ok()
            .and_then(|text| text.parse::<toml::Table>().ok())
        {
            Some(root) => AuthorityTable::Read(root.get(AUTHORITY_NAMESPACE).cloned()),
            None => AuthorityTable::Unreadable(bytes),
        }
    }

    fn record(&self) -> Option<AuthorityRecord> {
        match self {
            AuthorityTable::Read(None) => Some(AuthorityRecord::default()),
            AuthorityTable::Read(Some(toml::Value::Table(table))) => {
                AuthorityRecord::from_table(table).ok()
            }
            AuthorityTable::Read(Some(_)) | AuthorityTable::Unreadable(_) => None,
        }
    }

    /// Whether this table, changed from `old`, names a higher handoff number whose handoff ref
    /// is among `recorded`.
    fn confirmed_after(&self, old: &AuthorityTable, recorded: &BTreeSet<u64>) -> bool {
        match (old.record(), self.record()) {
            (Some(old), Some(new)) => new.handoff > old.handoff && recorded.contains(&new.handoff),
            _ => false,
        }
    }
}

fn read_toml<T: for<'de> Deserialize<'de>>(text: Option<String>, what: &str) -> Result<Option<T>> {
    text.map(|text| toml::from_str(&text).with_context(|| format!("reading {what}")))
        .transpose()
}

impl ProjectRepo {
    /// The split master, while there is one.
    pub fn split_master(&self) -> Result<Option<SplitMaster>> {
        read_toml(
            self.read_state(|read| read.meta(MASTER_SPLIT_KEY))?,
            "the split master",
        )
    }

    /// Records `split` as the split master, as a landing that lost a race to an outside commit
    /// would.
    #[cfg(feature = "test-support")]
    pub fn plant_split_master_for_test(&self, split: &SplitMaster) -> Result<()> {
        let writer = self.writer_or_error()?;
        let text = toml::to_string(split).context("serializing the split master")?;
        writer.transact(|tx| tx.set_meta(MASTER_SPLIT_KEY, &text))
    }

    /// The outside change of master waiting for approval, if one was seen.
    pub fn outside_change(&self) -> Result<Option<OutsideChange>> {
        read_toml(
            self.read_state(|read| read.meta(OUTSIDE_CHANGE_KEY))?,
            "the outside change",
        )
    }

    /// Why the last push of master failed, until one succeeds.
    pub fn push_failure(&self) -> Result<Option<String>> {
        self.read_state(|read| read.meta(PUSH_FAILURE_KEY))
    }

    pub(crate) fn in_flight(&self) -> Result<Option<InFlight>> {
        read_toml(
            self.read_state(|read| read.meta(LANDING_IN_FLIGHT_KEY))?,
            "the landing in flight",
        )
    }

    pub(crate) async fn record_split(
        &self,
        writer: &StateWriter,
        change_id: &str,
        main: &str,
        verified: &str,
        old: &str,
    ) -> Result<SplitMaster> {
        let split = SplitMaster {
            change_id: change_id.to_string(),
            main: main.to_string(),
            verified: verified.to_string(),
            old: old.to_string(),
        };
        // Until the split is resolved nothing but this ref reaches bongos' commit.
        self.git
            .update_ref(&self.location.repository, &landed_ref(verified), verified)
            .await?;
        let text = toml::to_string(&split).context("serializing the split master")?;
        writer.transact(|tx| tx.set_meta(MASTER_SPLIT_KEY, &text))?;
        self.engine.emit_repo(RepoEvent::MasterSplit {
            change_id: split.change_id.clone(),
            main: split.main.clone(),
            verified: split.verified.clone(),
        });
        self.engine.signal.notify();
        Ok(split)
    }

    /// Compares `main` with the verified commit and records what it finds: a split master, or an
    /// outside commit with the deterministic checks' verdict on it. The ref watch calls it on
    /// every change of the repository's refs, and every landing before it goes on.
    pub async fn check_master(&self) -> Result<MasterStatus> {
        self.check_master_as(None).await
    }

    /// [`Self::check_master`] by `holder`, the change holding the landing lock when a landing's
    /// queue step calls it. Only a caller holding the lock (or one that can take it) completes
    /// a landing left in flight.
    pub(crate) async fn check_master_as(&self, holder: Option<&str>) -> Result<MasterStatus> {
        // A landing beside this check moves the state (its verified commit and marker), then
        // `main`, then clears the marker. A check that read `main` on one side of such a step and
        // the state on the other would see a split, a rewrite or an outside commit that is not
        // there: it decides again from fresh reads. The last attempt answers what it saw.
        for _ in 1..MASTER_CHECK_ATTEMPTS {
            if let Some(status) = self.check_master_once(holder, false).await? {
                return Ok(status);
            }
        }
        self.check_master_once(holder, true)
            .await?
            .context("the last check of master answers what it saw")
    }

    /// The landing state `main` is compared with: the marker of a landing in flight and the
    /// verified commit.
    fn master_snapshot(&self) -> Result<(Option<InFlight>, Option<String>)> {
        Ok((
            self.in_flight()?,
            self.verified_commit()?.map(|commit| commit.0),
        ))
    }

    /// One attempt of [`Self::check_master_as`]. `None` when a landing moved the state while it
    /// read, unless `last`.
    async fn check_master_once(
        &self,
        holder: Option<&str>,
        last: bool,
    ) -> Result<Option<MasterStatus>> {
        if let Some(split) = self.split_master()? {
            return Ok(Some(MasterStatus::Split(split)));
        }
        let repository = &self.location.repository;
        // `main` read between two equal snapshots is the `main` of that state: the verified
        // commit only moves forward, so no landing began or ended in between.
        let before = self.master_snapshot()?;
        let mut main = self.git.rev_parse(repository, MAIN_BRANCH).await?;
        self.probe(ProbePoint::MasterReadMain, holder.unwrap_or_default())
            .await;
        let mut snapshot = self.master_snapshot()?;
        if snapshot != before && !last {
            return Ok(None);
        }
        if let Some(in_flight) = snapshot.0.clone() {
            if main != in_flight.old && main != in_flight.commit {
                let writer = self.writer_or_error()?;
                let split = self
                    .record_split(
                        &writer,
                        &in_flight.change_id,
                        &main,
                        &in_flight.commit,
                        &in_flight.old,
                    )
                    .await?;
                return Ok(Some(MasterStatus::Split(split)));
            }
            match self.complete_left_in_flight(&in_flight, holder).await? {
                None | Some(Recovery::Nothing) => return Ok(Some(MasterStatus::InFlight)),
                Some(Recovery::Split(split)) => return Ok(Some(MasterStatus::Split(split))),
                Some(Recovery::Completed { commit }) => {
                    main = commit;
                    snapshot = self.master_snapshot()?;
                }
            }
        }
        // Before anything landed, master is bongos' first commit.
        let recorded = snapshot.1.clone();
        let verified = match &recorded {
            Some(commit) => commit.clone(),
            None => self.shown_commit().await?.0,
        };
        if main == verified {
            if self.outside_change()?.is_some()
                && let Ok(writer) = self.writer_or_error()
            {
                writer.transact(|tx| tx.delete_meta(OUTSIDE_CHANGE_KEY))?;
            }
            return Ok(Some(MasterStatus::Clean));
        }
        // What refuses a landing is decided only on a state no landing moved meanwhile.
        let moved =
            |repo: &Self| -> Result<bool> { Ok(!last && repo.master_snapshot()? != snapshot) };
        if !self.git.is_ancestor(repository, &verified, &main).await {
            if moved(self)? {
                return Ok(None);
            }
            return Ok(Some(MasterStatus::Rewritten { main, verified }));
        }
        if let Some(known) = self.outside_change()?
            && known.commit == main
        {
            if moved(self)? {
                return Ok(None);
            }
            return Ok(Some(MasterStatus::Outside(known)));
        }
        let problems: Vec<String> = self
            .schema_problems_at(&main)
            .await?
            .iter()
            .map(ToString::to_string)
            .collect();
        let outside = OutsideChange {
            commit: main,
            passed: problems.is_empty(),
            problems,
        };
        if let Ok(writer) = self.writer_or_error() {
            let text = toml::to_string(&outside).context("serializing the outside change")?;
            let written = writer.transact(|tx| {
                // A verified commit recorded meanwhile (a landing, an adoption, a checkout's
                // main) decides again: this comparison was made against the old one.
                if tx.verified_commit()? != recorded {
                    return Ok(false);
                }
                tx.set_meta(OUTSIDE_CHANGE_KEY, &text)?;
                Ok(true)
            })?;
            if !written {
                if !last {
                    return Ok(None);
                }
                return Box::pin(self.check_master_as(holder)).await.map(Some);
            }
        } else if moved(self)? {
            return Ok(None);
        }
        Ok(Some(MasterStatus::Outside(outside)))
    }

    /// When the state has no verified commit yet and this machine's `main` names a remote
    /// authority (not `local`) and passes the deterministic checks, records `main` as the
    /// verified commit with its definitions, as adding an existing project does. Run before the
    /// authority is opened: the authority is read from the verified definitions, so an engine
    /// started from a checkout of such a project (a fresh state) would otherwise open it as
    /// local, its lanes would refuse for want of a verified commit, and every commit since the
    /// project's first would read as an outside change. Answers the commit recorded, or `None`
    /// when one was recorded already, `main` names the local authority (a commit made outside
    /// landing stays an outside change there), or `main` has problems.
    pub async fn verify_main_when_unverified(&self) -> Result<Option<String>> {
        if self.verified_commit()?.is_some() {
            return Ok(None);
        }
        let writer = self.writer_or_error()?;
        let repository = &self.location.repository;
        let main = self.git.rev_parse(repository, MAIN_BRANCH).await?;
        if !self.schema_problems_at(&main).await?.is_empty() {
            return Ok(None);
        }
        let definitions = std::sync::Arc::new(
            load_definition_tree(
                &self.git,
                repository,
                &TreeRef::Commit(CommitId(main.clone())),
            )
            .await?,
        );
        if crate::authority::authority_of(&definitions)?.system == LOCAL {
            return Ok(None);
        }
        let recorded = writer.transact(|tx| {
            // Read again inside the transaction: one recorded meanwhile wins.
            if tx.verified_commit()?.is_some() {
                return Ok(false);
            }
            tx.set_verified_commit(&main, definitions.clone())?;
            if tx.meta(OUTSIDE_CHANGE_KEY)?.is_some() {
                tx.delete_meta(OUTSIDE_CHANGE_KEY)?;
            }
            Ok(true)
        })?;
        if !recorded {
            return Ok(None);
        }
        self.engine.emit_repo(RepoEvent::VerifiedCommitChanged {
            commit: main.clone(),
        });
        Ok(Some(main))
    }

    /// Adopts the fetched remote main of an authority whose landings go through its remote (the
    /// `main` token proves it): the remote main is the truth there, so what other engines landed
    /// is not an outside change. Local main, the verified commit and the verified definitions
    /// fast-forward to it in one state transaction (with the marker of a move in flight, so a
    /// crash before the ref moved is completed like a landing's), and no outside change is
    /// recorded; one recorded before is cleared.
    ///
    /// The new first-parent commits are walked oldest first, and the adoption stops at the
    /// parent of the first one that changes `[authority]` without the handoff ref of its new,
    /// higher handoff number (`state/v1/handoff/<n>`, fetched or local). Once that ref is
    /// recorded, adopting again goes on past it. A change that a later commit of the line
    /// reverts (a later commit names the authority it replaced again) holds nothing, and a
    /// confirmed handoff after it is adopted. A remote main that is not a fast-forward of the
    /// verified commit adopts nothing ([`Adoption::Rewritten`]). Runs under the landing lock; while
    /// another holds it, nothing is adopted now.
    pub async fn adopt_remote_main(
        &self,
        fetched: &FetchedMain,
        _main: &RemoteMain,
    ) -> Result<Adoption> {
        let Some(remote) = fetched.main.clone() else {
            return Ok(Adoption::Unchanged);
        };
        let writer = self.writer_or_error()?;
        if let Err(error) = self.take_lock_for(ADOPTION_HOLDER) {
            return Ok(Adoption::Deferred {
                reason: format!("{error:#}"),
            });
        }
        let adopted = self.adopt_locked(&writer, &remote).await;
        self.release_lock(ADOPTION_HOLDER);
        let (adopted, moved) = adopted?;
        if let Some(commit) = moved {
            self.engine
                .emit_repo(RepoEvent::VerifiedCommitChanged { commit });
        }
        Ok(adopted)
    }

    /// Fetches the remote main of the project's opened authority and adopts it
    /// ([`Self::adopt_remote_main`]); `None` when changes land through this engine's queue.
    pub async fn adopt_fetched_remote_main(&self) -> Result<Option<Adoption>> {
        let Some((remote, token)) = self.remote_landing() else {
            return Ok(None);
        };
        let fetched = remote
            .fetch(&token)
            .await
            .map_err(|error| anyhow!("fetching the remote main: {error}"))?;
        self.adopt_remote_main(&fetched, &token).await.map(Some)
    }

    /// [`Self::adopt_remote_main`] under the landing lock: the adoption and, when the verified
    /// commit moved, the commit it moved to.
    async fn adopt_locked(
        &self,
        writer: &StateWriter,
        remote: &str,
    ) -> Result<(Adoption, Option<String>)> {
        if self.in_flight()?.is_some() && self.split_master()?.is_none() {
            // A landing (or an adoption) a crash or a failed ref move left is completed first.
            self.check_master_as(Some(ADOPTION_HOLDER)).await?;
        }
        if self.split_master()?.is_some() {
            return Ok((
                Adoption::Deferred {
                    reason: MASTER_IS_SPLIT.to_string(),
                },
                None,
            ));
        }
        if self.in_flight()?.is_some() {
            return Ok((
                Adoption::Deferred {
                    reason: "a landing is still in flight".to_string(),
                },
                None,
            ));
        }
        let repository = &self.location.repository;
        let recorded = writer.read(|read| read.verified_commit())?;
        let verified = self.shown_commit().await?.0;
        let main = self.git.rev_parse(repository, MAIN_BRANCH).await?;
        if remote == verified && main == verified {
            return Ok((Adoption::Unchanged, None));
        }
        if !self.reaches(&verified, remote).await? {
            return Ok((
                Adoption::Rewritten {
                    main: remote.to_string(),
                    verified,
                },
                None,
            ));
        }
        // This machine's main is the verified commit, or a commit between it and the remote
        // main (one a crash or a `git pull` left there).
        if !self.reaches(&verified, &main).await? || !self.reaches(&main, remote).await? {
            return Ok((Adoption::Rewritten { main, verified }, None));
        }
        let (mut target, held) = self.adoptable_tip(&verified, remote).await?;
        // A first-parent walk can leave the verified commit's line (through a merge); nothing
        // past the verified commit is adopted then.
        if target != verified && !self.reaches(&verified, &target).await? {
            target = verified.clone();
        }
        // Main is never moved backwards: past the held commit already, it stays for the
        // confirmation.
        if !self.reaches(&main, &target).await? {
            target = verified.clone();
        }
        let adopted = |at: &str| match &held {
            Some(commit) => Adoption::Held {
                at: at.to_string(),
                commit: commit.clone(),
            },
            None => Adoption::Adopted {
                commit: at.to_string(),
            },
        };
        if target == verified {
            let adoption = match &held {
                Some(_) => adopted(&verified),
                None => Adoption::Unchanged,
            };
            return Ok((adoption, None));
        }

        if target != verified {
            self.ensure_definitions(writer, &verified).await?;
        }
        let definitions = std::sync::Arc::new(
            load_definition_tree(
                &self.git,
                repository,
                &TreeRef::Commit(CommitId(target.clone())),
            )
            .await?,
        );
        let in_flight = InFlight {
            change_id: ADOPTION_IN_FLIGHT.to_string(),
            commit: target.clone(),
            old: main.clone(),
        };
        let in_flight_text =
            toml::to_string(&in_flight).context("serializing the adoption in flight")?;
        writer.transact(|tx| {
            // Read again inside the transaction: a landing that committed first wins.
            if tx.verified_commit()? != recorded {
                bail!("the verified commit moved while the remote main was adopted");
            }
            if target != verified {
                tx.set_verified_commit(&target, definitions.clone())?;
            }
            if tx.meta(OUTSIDE_CHANGE_KEY)?.is_some() {
                tx.delete_meta(OUTSIDE_CHANGE_KEY)?;
            }
            if main != target {
                tx.set_meta(LANDING_IN_FLIGHT_KEY, &in_flight_text)?;
            }
            Ok(())
        })?;
        let moved = (target != verified).then(|| target.clone());
        if main != target {
            match self.move_main(repository, &target, &main).await {
                RefMove::Moved => self.finish_checkout(writer, &in_flight).await?,
                // The marker stays: the next `check_master` records the split, or completes
                // the move.
                RefMove::Split { main: now, error } => {
                    bail!("master moved to {now} while the remote main was adopted: {error}")
                }
                RefMove::Unknown(error) => {
                    bail!("moving master to the remote main {target}: {error}")
                }
            }
        }
        log::info!("adopted the remote main up to {target}");
        Ok((adopted(&target), moved))
    }

    /// The last commit of the first-parent line from `verified` (exclusive) to `remote` that
    /// can be adopted, and the commit that stopped the walk: the first one that changes
    /// `[authority]` without the handoff ref of its new, higher handoff number, unless a later
    /// commit of the line names the authority again that the change replaced (a reverted
    /// change). Each commit is compared with the last confirmed authority, so a confirmed
    /// handoff after a reverted change is adopted.
    async fn adoptable_tip(
        &self,
        verified: &str,
        remote: &str,
    ) -> Result<(String, Option<String>)> {
        let repository = &self.location.repository;
        let mut line = self
            .git
            .rev_list_first_parent(repository, &format!("{verified}..{remote}"))
            .await?;
        line.reverse();
        let mut commits: Vec<String> = Vec::new();
        for listed in &line {
            for commit in std::iter::once(&listed.id).chain(listed.parents.first()) {
                if !commits.contains(commit) {
                    commits.push(commit.clone());
                }
            }
        }
        let objects: Vec<String> = commits
            .iter()
            .map(|commit| format!("{commit}:{DEFINITIONS_DIR}/{PROJECT_FILE}"))
            .collect();
        let texts = self.git.cat_file_batch(repository, &objects).await?;
        let tables: HashMap<&str, AuthorityTable> = commits
            .iter()
            .zip(texts)
            .map(|(commit, text)| (commit.as_str(), AuthorityTable::read(text)))
            .collect();
        let recorded = self.recorded_handoffs().await?;
        let mut tip = verified.to_string();
        // The table of the last confirmed authority, which each commit is compared with.
        let mut trusted: Option<&AuthorityTable> = None;
        // The first unconfirmed change away from `trusted` (its parent, then itself), until a
        // later commit names `trusted` again, which reverts it.
        let mut pending: Option<(String, String)> = None;
        for listed in &line {
            let held = |tip: String, commit: &str| match pending.clone() {
                Some((parent, commit)) => (parent, Some(commit)),
                None => (tip, Some(commit.to_string())),
            };
            let Some(parent) = listed.parents.first() else {
                return Ok(held(tip, &listed.id));
            };
            let (Some(old), Some(new)) =
                (tables.get(parent.as_str()), tables.get(listed.id.as_str()))
            else {
                return Ok(held(tip, &listed.id));
            };
            let base = *trusted.get_or_insert(old);
            if base == new {
                pending = None;
            } else if pending.is_none() {
                if new.confirmed_after(base, &recorded) {
                    trusted = Some(new);
                } else {
                    pending = Some((parent.clone(), listed.id.clone()));
                }
            }
            tip = listed.id.clone();
        }
        Ok(match pending {
            Some((parent, commit)) => (parent, Some(commit)),
            None => (tip, None),
        })
    }

    /// The handoff numbers `commit` changes `[authority]` from and to (its first parent's, then
    /// its own); `None` when either table cannot be read. A project without the table names 0.
    pub async fn authority_handoff_change(&self, commit: &str) -> Result<Option<(u64, u64)>> {
        let objects = [
            format!("{commit}^:{DEFINITIONS_DIR}/{PROJECT_FILE}"),
            format!("{commit}:{DEFINITIONS_DIR}/{PROJECT_FILE}"),
        ];
        let mut texts = self
            .git
            .cat_file_batch(&self.location.repository, &objects)
            .await?
            .into_iter()
            .map(|text| AuthorityTable::read(text).record());
        let (Some(Some(old)), Some(Some(new))) = (texts.next(), texts.next()) else {
            return Ok(None);
        };
        Ok(Some((old.handoff, new.handoff)))
    }

    /// The handoff numbers whose `state/v1/handoff/<n>` ref this repository has, fetched from
    /// the remote or its own.
    async fn recorded_handoffs(&self) -> Result<BTreeSet<u64>> {
        let state = format!("{}state/", refs::PREFIX);
        let mirrored = format!("{}state/", refs::MIRROR_PREFIX);
        let listed = self
            .git
            .run(
                &self.location.repository,
                &["for-each-ref", "--format=%(refname)", &state, &mirrored],
            )
            .await?;
        Ok(listed
            .lines()
            .filter_map(|name| {
                let name = match name.strip_prefix(refs::MIRROR_PREFIX) {
                    Some(rest) => format!("{}{rest}", refs::PREFIX),
                    None => name.to_string(),
                };
                match RecordKey::parse_ref(&name)? {
                    RecordKey::Handoff(n) => Some(n),
                    _ => None,
                }
            })
            .collect())
    }

    /// Whether `ancestor` is `descendant` or one of its ancestors. Unlike [`Git::is_ancestor`],
    /// a git failure is an error rather than "no".
    ///
    /// [`Git::is_ancestor`]: crate::Git::is_ancestor
    async fn reaches(&self, ancestor: &str, descendant: &str) -> Result<bool> {
        let not = format!("^{descendant}");
        let count = self
            .git
            .run(
                &self.location.repository,
                &["rev-list", "--count", ancestor, &not, "--"],
            )
            .await?;
        Ok(count.trim() == "0")
    }

    /// Run once when the project opens, after the writer and before the loader: empties the
    /// landing queue of the former process, removes the scratch copies of amending checks and
    /// the materialized trees it left, and completes a landing a crash interrupted, by the
    /// hashes its state transaction recorded. The hooks already ran in that transaction and do
    /// not run again.
    pub async fn recover_landing(&self) -> Result<Recovery> {
        let writer = self.writer_or_error()?;
        if !writer.read(|read| read.landing_queue())?.is_empty() {
            writer.transact(|tx| tx.queue_clear())?;
        }
        self.sweep_amending_scratch().await;
        self.sweep_pins();
        let Some(in_flight) = self.in_flight()? else {
            // The files a finished landing could not move are tried again.
            self.run_landing_file_ops(&writer)
                .context("a landed change")?;
            return Ok(Recovery::Nothing);
        };
        self.complete_in_flight(&writer, &in_flight).await
    }

    /// Completes the landing in flight that no landing of this process or another is still
    /// working on: one whose ref move failed and let go of the lock, or whose marker could not
    /// be cleared. Only under the landing lock: taken here, or held by `caller` (a landing's
    /// queue step). `None` while its landing still runs, or while another holds the lock (that
    /// holder's own queue step completes it, and the ref watch must not race it).
    async fn complete_left_in_flight(
        &self,
        in_flight: &InFlight,
        caller: Option<&str>,
    ) -> Result<Option<Recovery>> {
        const COMPLETION: &str = "completion of a landing in flight";
        let took = {
            let mut holder = self.engine.holder.lock();
            match holder.as_ref() {
                // Its own landing still runs, or a crash keeps its lock.
                Some(held) if held.change_id == in_flight.change_id => return Ok(None),
                // The caller holds the lock, so nothing else moves main meanwhile.
                Some(held) if Some(held.change_id.as_str()) == caller => false,
                // Another landing of this process holds it.
                Some(_) => return Ok(None),
                None => {
                    let path = self
                        .location
                        .state
                        .join(bongos_project_repo_model::layout::LANDING_LOCK_FILE);
                    match LandingLock::try_take(&path) {
                        Ok(lock) => {
                            *holder = Some(Holder::new(COMPLETION, lock));
                            true
                        }
                        Err(LockRefused::HeldBy(_)) => return Ok(None),
                        Err(LockRefused::Failed(error)) => return Err(error),
                    }
                }
            }
        };
        let writer = self.writer_or_error();
        let completed = match writer {
            Ok(writer) => self.complete_in_flight(&writer, in_flight).await,
            Err(error) => Err(error),
        };
        if took {
            self.release_lock(COMPLETION);
        }
        match completed {
            Ok(recovery) => Ok(Some(recovery)),
            Err(error) => {
                log::error!(
                    "completing the landing of {} in flight: {error:#}",
                    in_flight.change_id
                );
                Ok(None)
            }
        }
    }

    /// Moves `main` to the commit of the landing in flight unless it is there already, then
    /// finishes the checkout, clears the marker and pushes.
    async fn complete_in_flight(
        &self,
        writer: &StateWriter,
        in_flight: &InFlight,
    ) -> Result<Recovery> {
        let repository = &self.location.repository;
        // The landing's files moved after its state transaction; a crash may have kept them.
        // One that fails again stays recorded, and the recovery ends with its error.
        let files = self.run_landing_file_ops(writer);
        match self
            .move_main(repository, &in_flight.commit, &in_flight.old)
            .await
        {
            RefMove::Moved => {}
            RefMove::Split { main, .. } => {
                if let Some(split) = self.split_master()? {
                    return Ok(Recovery::Split(split));
                }
                let split = self
                    .record_split(
                        writer,
                        &in_flight.change_id,
                        &main,
                        &in_flight.commit,
                        &in_flight.old,
                    )
                    .await?;
                return Ok(Recovery::Split(split));
            }
            RefMove::Unknown(error) => {
                bail!("moving master to {}: {error}", in_flight.commit)
            }
        }
        self.finish_checkout(writer, in_flight).await?;
        if let Some(row) = self.change(&in_flight.change_id)?
            && row.state == ChangeState::Landed
        {
            self.remove_working_copy(&row).await;
        }
        self.push_main().await;
        files.with_context(|| format!("the landing of {}", in_flight.change_id))?;
        Ok(Recovery::Completed {
            commit: in_flight.commit.clone(),
        })
    }

    /// Takes the landing lock for work that is not a landing; fails while a landing holds it.
    pub(crate) fn take_lock_for(&self, holder_id: &str) -> Result<()> {
        let mut holder = self.engine.holder.lock();
        if let Some(held) = holder.as_ref() {
            if held.change_id == holder_id {
                return Ok(());
            }
            bail!("a landing is in progress; try again when it is done");
        }
        let lock = LandingLock::try_take(
            &self
                .location
                .state
                .join(bongos_project_repo_model::layout::LANDING_LOCK_FILE),
        )
        .map_err(|refused| match refused {
            LockRefused::HeldBy(pid) => anyhow!("another process holds the landing lock ({pid:?})"),
            LockRefused::Failed(error) => error,
        })?;
        *holder = Some(Holder::new(holder_id, lock));
        Ok(())
    }

    pub(crate) fn release_lock(&self, holder_id: &str) {
        self.engine.release(holder_id);
        self.engine.signal.notify();
    }

    /// `project: approve` of an outside commit: once its checks passed, it becomes the verified
    /// commit in one state transaction that runs the state apply hooks and records the person's
    /// approval of the adoption. A hook error, a signer failure or the lack of a signature adopts
    /// nothing. Needs a person at the keyboard.
    /// From a window that does not hold the writer, the adoption is signed here and sent to the
    /// process that does.
    pub async fn approve_outside(
        &self,
        marker: PersonAtKeyboard,
        now: DateTime<Utc>,
    ) -> Result<String> {
        let mut ctx = WorkContext::at_keyboard(marker);
        let author = ctx.author.clone();
        let grant = PersonGrant::from_context(&mut ctx).ok_or_else(|| anyhow!(NEEDS_A_WINDOW))?;
        if self.writer_or_error().is_err() && self.sink().is_some() {
            let outside = self
                .outside_change()?
                .context("master has no outside change to approve")?;
            return self
                .adopt_through_host(&outside.commit, false, grant.into_name(), now)
                .await;
        }
        self.approve_outside_as(&author, grant, now, None).await
    }

    /// [`Self::approve_outside`] by `author` with `grant`, of the outside change at `expected`
    /// when one is named.
    pub(crate) async fn approve_outside_as(
        &self,
        author: &bongos_project_repo_model::Author,
        grant: PersonGrant,
        now: DateTime<Utc>,
        expected: Option<&str>,
    ) -> Result<String> {
        let writer = self.writer_or_error()?;
        let MasterStatus::Outside(outside) = self.check_master().await? else {
            bail!("master has no outside change to approve");
        };
        if let Some(expected) = expected
            && expected != outside.commit
        {
            bail!(
                "the outside change on master is {}, not {}",
                short(&outside.commit),
                short(expected)
            );
        }
        if !outside.passed {
            bail!(
                "the outside commit {} fails the checks: {}",
                short(&outside.commit),
                outside.problems.join("; ")
            );
        }
        const APPROVAL: &str = "approval of an outside change";
        self.take_lock_for(APPROVAL)?;
        let adopted = self
            .adopt_outside(&writer, &outside, author, grant, now)
            .await;
        self.release_lock(APPROVAL);
        adopted?;
        self.engine.emit_repo(RepoEvent::VerifiedCommitChanged {
            commit: outside.commit.clone(),
        });
        self.push_main().await;
        Ok(outside.commit)
    }

    async fn adopt_outside(
        &self,
        writer: &StateWriter,
        outside: &OutsideChange,
        author: &bongos_project_repo_model::Author,
        grant: PersonGrant,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let verified = self.shown_commit().await?;
        let statement = self
            .adoption_statement_over(&verified.0, &outside.commit, grant.name(), now)
            .await?;
        // Signed before anything is written: a refused or failed signature adopts nothing.
        let signed = self.adoption_line(grant.origin(), &statement).await?;
        let row = adoption_row(&statement, signed, now);
        self.ensure_definitions(writer, &verified.0).await?;
        let definitions = std::sync::Arc::new(
            load_definition_tree(
                &self.git,
                &self.location.repository,
                &TreeRef::Commit(CommitId(outside.commit.clone())),
            )
            .await?,
        );
        writer.transact_as(author, |tx| {
            record_adoption(tx, &statement, &row, None)?;
            tx.set_verified_commit(&outside.commit, definitions.clone())?;
            tx.delete_meta(OUTSIDE_CHANGE_KEY)
        })?;
        self.git.update_checkout(&self.location.repository).await?;
        self.protect_master_files()
            .context("making master read-only")?;
        Ok(())
    }

    /// `project: resolve split`: keeps bongos' state over the outside commits with an "ours"
    /// merge whose first parent is bongos' commit and whose tree is exactly its tree, so `main`
    /// fast-forwards from the outside tip to it and nothing is rewritten. The outside commits are
    /// saved on `refs/bongos/outside/`. The person's approval of the adoption is recorded in the
    /// resolution's transaction, as for an outside change. Needs a person at the keyboard. From a
    /// window that does not hold the writer, only keeping bongos is sent to the process that
    /// does; bringing the outside change in is done there.
    pub async fn resolve_split(
        &self,
        keep: SplitResolution,
        marker: PersonAtKeyboard,
        now: DateTime<Utc>,
    ) -> Result<Resolved> {
        let mut ctx = WorkContext::at_keyboard(marker);
        let author = ctx.author.clone();
        let grant = PersonGrant::from_context(&mut ctx).ok_or_else(|| anyhow!(NEEDS_A_WINDOW))?;
        if self.writer_or_error().is_err() && self.sink().is_some() {
            if keep != SplitResolution::KeepBongos {
                bail!(
                    "bringing the outside change in runs in the bongos process that holds the project"
                );
            }
            let split = self.split_master()?.context("master is not split")?;
            let repository = &self.location.repository;
            let tip = self.git.rev_parse(repository, MAIN_BRANCH).await?;
            let merge = self
                .adopt_through_host(&tip, true, grant.into_name(), now)
                .await?;
            let saved = self
                .git
                .commits_between(repository, &split.old, &tip)
                .await?;
            return Ok(Resolved {
                merge,
                outside: tip,
                saved,
                brought_in: None,
            });
        }
        self.resolve_split_as(keep, &author, grant, now, None).await
    }

    /// [`Self::resolve_split`] by `author` with `grant`, over the outside tip `expected` when one
    /// is named.
    pub(crate) async fn resolve_split_as(
        &self,
        keep: SplitResolution,
        author: &bongos_project_repo_model::Author,
        grant: PersonGrant,
        now: DateTime<Utc>,
        expected: Option<&str>,
    ) -> Result<Resolved> {
        let writer = self.writer_or_error()?;
        let split = self.split_master()?.context("master is not split")?;
        self.take_lock_for(&split.change_id)?;
        let resolved = self
            .resolve_locked(&writer, &split, keep, author, &grant, now, expected)
            .await;
        self.release_lock(&split.change_id);
        let (merge, outside, saved) = resolved?;
        self.engine.emit_repo(RepoEvent::VerifiedCommitChanged {
            commit: merge.clone(),
        });
        let brought_in = match keep {
            SplitResolution::KeepBongos => None,
            SplitResolution::KeepBongosAndBringIn => {
                Some(self.bring_in(&split.old, &outside, now).await?)
            }
        };
        self.push_main().await;
        Ok(Resolved {
            merge,
            outside,
            saved,
            brought_in,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn resolve_locked(
        &self,
        writer: &StateWriter,
        split: &SplitMaster,
        keep: SplitResolution,
        author: &bongos_project_repo_model::Author,
        grant: &PersonGrant,
        now: DateTime<Utc>,
        expected: Option<&str>,
    ) -> Result<(String, String, Vec<String>)> {
        let repository = &self.location.repository;
        let new = &split.verified;
        let tree = self.git.tree_of(repository, new).await?;
        self.ensure_definitions(writer, new).await?;
        // `main` moving again under the resolution starts it over from the new tip, a few times.
        for round in 0..=REF_MOVE_BACKOFF.len() {
            if round > 0 {
                backoff(REF_MOVE_BACKOFF[round - 1]).await;
            }
            let tip = self.git.rev_parse(repository, MAIN_BRANCH).await?;
            if let Some(expected) = expected
                && expected != tip
            {
                bail!(
                    "master moved to {} since the resolution over {} was approved; resolve it again",
                    short(&tip),
                    short(expected)
                );
            }
            // The adoption is approved for this tip before anything is saved or written: a
            // refused or failed signature resolves nothing.
            let statement = self
                .adoption_statement_over(new, &tip, grant.name(), now)
                .await?;
            let signed = self.adoption_line(grant.origin(), &statement).await?;
            let row = adoption_row(&statement, signed, now);
            let saved = self
                .git
                .commits_between(repository, &split.old, &tip)
                .await?;
            for commit in &saved {
                self.git
                    .update_ref(repository, &outside_ref(commit), commit)
                    .await?;
            }
            let message = format!("Keep bongos state over outside commit {tip}");
            let merge = self
                .git
                .commit_tree(
                    repository,
                    &tree,
                    &[new, &tip],
                    &message,
                    &Identity::default(),
                )
                .await?;
            let definitions = std::sync::Arc::new(
                load_definition_tree(
                    &self.git,
                    repository,
                    &TreeRef::Commit(CommitId(merge.clone())),
                )
                .await?,
            );
            let in_flight = InFlight {
                change_id: split.change_id.clone(),
                commit: merge.clone(),
                old: tip.clone(),
            };
            let in_flight_text =
                toml::to_string(&in_flight).context("serializing the landing in flight")?;
            writer.transact_as(author, |tx| {
                let record = ResolutionRecord {
                    change_id: split.change_id.clone(),
                    outside: tip.clone(),
                    saved: saved.clone(),
                    keep,
                    by: author.name.clone(),
                    generation: tx.generation()?,
                };
                tx.add_resolution(
                    &merge,
                    &toml::to_string(&record).context("serializing a resolution")?,
                )?;
                record_adoption(tx, &statement, &row, Some(&merge))?;
                tx.set_verified_commit(&merge, definitions.clone())?;
                tx.set_meta(LANDING_IN_FLIGHT_KEY, &in_flight_text)
            })?;
            match self.move_main(repository, &merge, &tip).await {
                RefMove::Moved => {}
                RefMove::Split { .. } => continue,
                // Both markers stay. The split marker is still set, so `check_master` keeps
                // reporting the split (it returns before it looks at the landing in flight) and
                // does not finish this move; resolving again starts over from `main`'s tip.
                RefMove::Unknown(error) => bail!("moving master to {merge}: {error}"),
            }
            self.finish_checkout(writer, &in_flight).await?;
            // The merge has bongos' commit as a parent now.
            if let Err(error) = self.git.delete_ref(repository, &landed_ref(new)).await {
                log::error!("deleting {}: {error}", landed_ref(new));
            }
            log::info!(
                "kept bongos over outside commit {tip}, resolved by {}",
                author.name
            );
            return Ok((merge, tip, saved));
        }
        bail!("master kept moving while the split was resolved; resolve it again")
    }

    /// A working copy on the verified commit with the diff from `old` to `outside` applied,
    /// committed as an unattributed change.
    async fn bring_in(&self, old: &str, outside: &str, now: DateTime<Utc>) -> Result<WorkingCopy> {
        let author = bongos_project_repo_model::Author::unattributed(format!(
            "outside commit {}",
            short(outside)
        ));
        let name = format!("outside-{}", short(outside));
        let prefix = self.land_options().branch_prefix;
        let copy = self
            .create_working_copy(&name, &prefix, &author, now)
            .await?;
        let patch = self
            .git
            .diff_binary(&self.location.repository, old, outside)
            .await?;
        self.git.apply_index(&copy.path, patch).await?;
        self.git
            .commit_if_dirty(
                &copy.path,
                &format!("Bring in outside commit {outside}"),
                &crate::landing::author_identity(&author),
            )
            .await?;
        Ok(copy)
    }

    /// The landings, newest first, with the resolutions of split masters marked as such. Only
    /// commits the state store recorded are listed; trailers only fill in details.
    pub fn history(&self) -> Result<Vec<HistoryRow>> {
        let (landings, resolutions) =
            self.read_state(|read| Ok((read.landings()?, read.resolutions()?)))?;
        let mut rows: Vec<(u64, HistoryRow)> = Vec::new();
        for (change_id, text) in landings {
            let record: LandingRecord = toml::from_str(&text)
                .with_context(|| format!("reading the landing {change_id}"))?;
            rows.push((
                record.generation,
                HistoryRow {
                    commit: record.commit,
                    kind: HistoryKind::Landing {
                        change_id,
                        subject: record.subject,
                    },
                },
            ));
        }
        for (commit, text) in resolutions {
            let record: ResolutionRecord = toml::from_str(&text)
                .with_context(|| format!("reading the resolution {commit}"))?;
            rows.push((
                record.generation,
                HistoryRow {
                    commit,
                    kind: HistoryKind::SplitResolution {
                        outside: record.outside,
                    },
                },
            ));
        }
        rows.sort_by_key(|row| std::cmp::Reverse(row.0));
        Ok(rows.into_iter().map(|(_, row)| row).collect())
    }

    /// Whether `project: revert` may undo `commit`: only a landing can be reverted.
    pub fn revertible(&self, commit: &str) -> Result<(), String> {
        let landed = self
            .history()
            .map_err(|error| format!("{error:#}"))?
            .into_iter()
            .any(|row| row.commit == commit && matches!(row.kind, HistoryKind::Landing { .. }));
        if landed {
            Ok(())
        } else {
            Err(NOT_A_LANDING.to_string())
        }
    }

    /// Pushes master to the remote, if one is set. A failure is recorded for the backup status
    /// and retried with the next landing; it never fails a landing.
    pub async fn push_main(&self) {
        let Some(remote) = self.location.remote.clone() else {
            return;
        };
        let pushed = match crate::backup::remote_problem(&remote) {
            Some(problem) => Err(format!("the remote {problem}; not pushing")),
            None => self
                .git
                .push_branch(
                    &self.location.repository,
                    &remote,
                    MAIN_BRANCH,
                    None,
                    crate::backup::real_push_timeout(),
                )
                .await
                .map_err(|error| error.to_string()),
        };
        let Ok(writer) = self.writer_or_error() else {
            return;
        };
        let recorded = match pushed {
            Ok(()) => writer.transact(|tx| {
                if tx.meta(PUSH_FAILURE_KEY)?.is_some() {
                    tx.delete_meta(PUSH_FAILURE_KEY)?;
                }
                Ok(())
            }),
            Err(error) => {
                // The remote's URL may hold credentials, and git's message the URL.
                let options = self.backup_options();
                let error = error.replace(&remote, &crate::backup::shown_remote(&remote));
                let error = match crate::snapshot::Secrets::new(
                    &options.secret_patterns,
                    &options.secret_keys,
                ) {
                    Ok(secrets) => secrets.clean(&error),
                    Err(_) => error,
                };
                log::warn!(
                    "pushing master to {}: {error}",
                    crate::backup::shown_remote(&remote)
                );
                writer.transact(|tx| tx.set_meta(PUSH_FAILURE_KEY, &error))
            }
        };
        if let Err(error) = recorded {
            log::error!("recording the push of master: {error:#}");
        }
    }
}
