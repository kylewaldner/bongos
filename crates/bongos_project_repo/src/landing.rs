//! The landing transaction: a working copy's change becomes the next commit of master.
//!
//! 1. Commit what is uncommitted in the working copy. 2. Drop earlier amend commits and rebase
//! on the verified commit; a conflict stops here. 3. Run the amending checks (`amending.rs`),
//! then the built-in checks and the before-queue checks on the final tree (`check_run.rs`); a
//! failure refuses and a no verdict leaves the change waiting. 4. Wait, outside the queue and
//! its lock, until check 9 approves the change (`approval.rs`); it is judged again in the queue
//! on the tree that lands. 5. Enter the project's FIFO
//! landing queue; its head holds `flock` on `state/landing.lock`. 6. Re-verify master; when an
//! earlier landing moved it, rebase (a change with amend commits goes back to step 2 first). A
//! before-queue or amending check whose stamp differs on the tree now sends the change back to
//! step 3, and it re-enters the queue at the back; otherwise the in-queue checks run on the
//! rebased tree. 7. Squash into one commit whose parent is master. 8. State first, then the ref: one state
//! transaction records the staged state ops, the landing, the new verified commit, the closed
//! change row and `meta.landing_in_flight`, with the state apply hooks; only after it commits
//! does `main` move, by compare-and-swap. Then the checkout fast-forwards, its files are made
//! read-only again and the marker is cleared. 9. Master is pushed to the remote, if any.
//!
//! A crash between the state transaction and the ref move is completed at startup from the
//! recorded hashes (see `master.rs`); trailers are never used to recognize a landing.
//!
//! Under an authority whose main lives on its remote ([`LandingRoute::Remote`]), steps 5 to 9
//! run without this engine's queue: the authority's shared `landing` lock is waited for up to
//! the queue limit; the remote main and task refs are fetched and the change is rebased on that
//! main; the checks judge it again with the remote's started tasks; the remote main is pushed
//! under a lease on the commit fetched (a lost lease runs again from the fetch, within the
//! authority's retry policy), and only then are the state and the local main moved. The lock is
//! released on every way out. The fetched remote main is adopted (`master.rs`) before the change
//! lands on it, and again after the push, so local main follows the remote main even when the
//! landing could not be recorded here.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use bongos_approvals_model::{LandedApproval, LandedEvidence, SignedGrant, trailer_text};
use bongos_project_repo_model::checks::{CheckPhase, SizeLimits, Stamp, strip_move_meta};
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, LANDING_LOCK_FILE};
use bongos_project_repo_model::{
    Author, AuthorKind, ChangeMeta, CompatibilityMark, DefinitionTree, LandingFacts, Problem,
    commit_message, strip_trailers, summarize,
};
use chrono::{DateTime, Utc};
use futures::channel::mpsc;
#[cfg(test)]
use futures::future::BoxFuture;
use futures::future::Either;
use serde::{Deserialize, Serialize};

use crate::amending::Amended;
use crate::approval::{
    ApprovalRow, NEEDS_A_WINDOW, NOT_A_HANDOFF_CHANGE, PersonGrant, approved_line,
};
use crate::authority::{
    FetchedMain, LandingRoute, MergedRequest, RemoteLanding, RemoteLock, RemoteMain, RequestToSend,
    SentRequest, StateError,
};
use crate::builtin_checks::{schema_check, tree_facts};
use crate::changes::{ChangeRow, ChangeState};
use crate::check_run::{CheckResult, verdict};
use crate::create::{MAIN_BRANCH, ProjectRepo};
use crate::git::{CommitId, DEFAULT_IDENTITY_EMAIL, Identity, RebaseOutcome, TreeRef};
use crate::integrity::{APPROVAL_INTEGRITY_SINCE_KEY, APPROVAL_ROOT_KEY_ID_KEY};
use crate::landing_checks::LandingRules;
use crate::landing_queue::{Holder, LandingLock, LockRefused, QueueSlot};
use crate::loader::load_definition_tree;
use crate::master::{Adoption, MasterStatus, UNCONFIRMED_AUTHORITY_CHANGE};
use crate::outcome::LandingWait;
use crate::router::{check_file_op, run_file_ops, staged_file_ops};
use crate::state::StateWriter;
use bongos_work_model::commands::Context as WorkContext;

/// The ref master is.
pub const MAIN_REF: &str = "refs/heads/main";

/// What a lane, workflow or agent landing shows while master is split.
pub const WAITING_MASTER_SPLIT: &str = "waiting: master is split";
/// Why a person's landing is refused while master is split.
pub const MASTER_IS_SPLIT: &str = "master is split; resolve it first";
/// Why a change with amend commits cannot go back to step 2 now.
pub const UNSAVED_EDITS: &str = "working copy has unsaved edits";
/// Why a second `land` or `check` of a change waits while the first still runs.
pub const ALREADY_LANDING: &str = "the change is already being landed or checked";
/// How a landing on a remote main begins its answer while another engine held the shared
/// `landing` lock for the whole wait; the engine's id follows.
pub const LANDING_LOCK_HELD_BY: &str = "landing lock held by";
/// How a landing begins its answer when the remote main holds the change but this machine's
/// state or main did not follow; the commit follows.
pub const LANDED_ON_REMOTE: &str = "landed on the remote main as";
/// How a landing by pull request begins its answer once the request is open; `#` and the
/// request's number follow.
pub const SENT_AS_PULL_REQUEST: &str = "sent as pull request";
/// The prefix of the `meta` key that records the request a change was sent as
/// ([`SentAsRequest`]).
const PULL_REQUEST_KEY_PREFIX: &str = "pull-request/";
/// How a landing on a remote main begins its refusal when the remote main does not descend from
/// this machine's main.
pub const MAIN_DIVERGED: &str = "the remote main does not hold this machine's main";

/// The secret patterns a landing uses when no setting gives them (`default.json` has the same).
pub const DEFAULT_SECRET_PATTERNS: [&str; 6] = [
    "AKIA[0-9A-Z]{16}",
    "gh[pousr]_[A-Za-z0-9]{36}",
    "-----BEGIN [A-Z ]*PRIVATE KEY-----",
    "xox[abprs]-[A-Za-z0-9-]{10,}",
    "sk-ant-[A-Za-z0-9_-]{20,}",
    "sk-[A-Za-z0-9]{32,}",
];

/// The pauses between the tries of the move of `main` while it still is the old commit, so a
/// lock file another git holds for a moment is gone by the next try.
pub(crate) const REF_MOVE_BACKOFF: [Duration; 3] = [
    Duration::from_millis(50),
    Duration::from_millis(250),
    Duration::from_secs(1),
];

/// The `meta` key of the landing between its state transaction and its ref move.
pub(crate) const LANDING_IN_FLIGHT_KEY: &str = "landing_in_flight";
/// The file ops of landed changes not yet made: those of the landing in flight, and any that
/// failed after a landing. The recovery makes them again.
pub(crate) const LANDING_FILE_MOVES_KEY: &str = "landing_file_moves";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LandMode {
    Land,
    /// `project: check`: the checks only, without the queue.
    CheckOnly,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandRequest {
    pub meta: ChangeMeta,
    pub mode: LandMode,
}

/// The settings a landing reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LandOptions {
    pub squash: bool,
    pub queue_limit: Duration,
    pub keep_landed: bool,
    pub branch_prefix: String,
    /// The limits of the `size-and-kind` check.
    pub size_limits: SizeLimits,
    /// The patterns of the `secrets` check.
    pub secret_patterns: Vec<String>,
    /// Whether project authority is on (`project_authority.enabled`); the `protected-changes`
    /// check guards the `[release]` table only then.
    pub authority_enabled: bool,
    /// Whether a workflow check's pass or fail stands after a rebase that moved master only in
    /// files the change does not touch (`project_repository.judgment_survives_unrelated`).
    pub judgment_survives_unrelated: bool,
}

impl Default for LandOptions {
    fn default() -> Self {
        Self {
            squash: true,
            queue_limit: Duration::from_secs(120),
            keep_landed: false,
            branch_prefix: "work/".to_string(),
            size_limits: SizeLimits::default(),
            secret_patterns: DEFAULT_SECRET_PATTERNS.map(str::to_string).to_vec(),
            authority_enabled: false,
            judgment_survives_unrelated: true,
        }
    }
}

/// What a landing ended as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LandingResult {
    Landed {
        commit: String,
    },
    Abandoned,
    /// The change is open and `land` was never called for it.
    NotRequested,
    /// `project: check`: the results on the change's tree.
    Checked {
        tree: String,
        checks: Vec<CheckResult>,
    },
    Refused {
        reasons: Vec<String>,
    },
    /// A textual conflict, left in the working copy with markers. No check ran.
    Conflict {
        files: Vec<String>,
    },
    /// Neither landed nor refused; the change waits with the reason.
    NoVerdict {
        reason: String,
    },
}

/// What the landing view and the change's row show while it lands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LandingEvent {
    /// `position` changes are ahead of it.
    Queued {
        position: usize,
    },
    Checking,
    Waiting {
        reason: crate::LandingWait,
        /// How many approval rows of the change the landing had read when it announced the
        /// wait (rows are only ever added); 0 for a wait that is not for approval.
        approvals: usize,
    },
    Refused {
        reasons: Vec<String>,
    },
    Conflict {
        files: Vec<String>,
    },
    Landed {
        commit: String,
    },
    /// The landing stopped with no verdict and waits for nothing: the change was abandoned, it
    /// cannot land as it is, or the landing failed.
    Ended {
        reason: String,
    },
}

/// Why a landing ended for an abandoned change.
pub const LANDING_ABANDONED: &str = "the change was abandoned";

/// What other surfaces hear about the repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RepoEvent {
    VerifiedCommitChanged {
        commit: String,
    },
    /// Master was changed outside bongos while `change_id` was landing: `main` is that commit,
    /// bongos is at `verified`.
    MasterSplit {
        change_id: String,
        main: String,
        verified: String,
    },
}

/// The landing between its state transaction and its ref move: `main` goes from `old` to
/// `commit`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct InFlight {
    pub(crate) change_id: String,
    pub(crate) commit: String,
    pub(crate) old: String,
}

/// The file ops of a landing, as kept for its recovery.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct LandingFiles {
    pub(crate) ops: Vec<crate::router::FileOp>,
}

/// Waits `pause` before git is tried again. Only a ref move that failed (and the resolution of a
/// split master that saw `main` move) reaches it.
///
/// `smol::Timer` is the one timer allowed here: the lint steers code to gpui's executor timer,
/// but the landing engine holds no gpui executor. `land` runs it on a background task, and
/// `land_now`, the recovery and the ref watch run it on whatever drives their futures (the tests
/// use `block_on`, which has no gpui executor at all). smol's timer is driven by its own reactor
/// thread, so it wakes under any executor; injecting a sleep would only move the same call into
/// every caller.
#[allow(clippy::disallowed_methods)]
pub(crate) async fn backoff(pause: Duration) {
    smol::Timer::after(pause).await;
}

/// What the compare-and-swap of `main` ended as.
pub(crate) enum RefMove {
    Moved,
    /// `main` is an outside commit.
    Split {
        main: String,
        error: String,
    },
    /// It failed every time and `main` is not known to have moved.
    Unknown(String),
}

/// What a landing holds while it finishes.
pub(crate) enum LandingHold {
    /// Its slot at the head of this engine's queue, with the landing lock.
    Queue(QueueSlot),
    /// Nothing of this engine's queue: it lands on a remote main, whose shared lock its caller
    /// releases.
    Remote,
}

impl LandingHold {
    /// Keeps the queue's lock held, as a dead process would or until a split is resolved.
    fn keep(self) {
        if let LandingHold::Queue(slot) = self {
            slot.keep();
        }
    }

    /// Whether master is pushed to the project's remote afterwards; a remote main already
    /// holds the commit.
    fn pushes_main(&self) -> bool {
        matches!(self, LandingHold::Queue(_))
    }
}

/// What steps 1 to 4 leave for a landing on a remote main.
struct RemoteAttempt<'a> {
    writer: &'a Arc<StateWriter>,
    change_id: &'a str,
    path: &'a Path,
    identity: &'a Identity,
    meta: &'a ChangeMeta,
    /// The checks and rules the landing read when it started.
    rules: &'a LandingRules,
    based_on: String,
    checked_tip: String,
    seen: &'a BTreeMap<String, Stamp>,
    before: &'a [CheckResult],
    approval_result: &'a CheckResult,
    waits: bool,
    now: DateTime<Utc>,
}

/// How a landing on a remote main ended.
enum RemoteStep {
    Ended(LandingResult),
    /// Back to step 2, on `base` when the change is to be based on a fetched remote main.
    Again {
        base: Option<String>,
    },
}

/// One row of the `landings` table.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct LandingRecord {
    pub(crate) commit: String,
    pub(crate) old: String,
    pub(crate) subject: String,
    pub(crate) author: Author,
    /// Ops of the staged state that kept a newer value.
    #[serde(default)]
    pub(crate) notes: Vec<String>,
    /// Who or what approved it ("approved: ...").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) approval: Option<String>,
    /// The approval evidence, as the trailer text a squashed landing's commit carries too
    /// ([`trailer_text`]). `None` for landings made before evidence was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) evidence: Option<String>,
    /// Whether the landing squashed the change into one commit of its own, which then carries
    /// the evidence trailers. `None` for landings made before this was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) squash: Option<bool>,
    /// The store's generation when it landed, which orders the history.
    pub(crate) generation: u64,
}

#[cfg(test)]
impl LandingRecord {
    /// The recorded approval evidence, when there is any that reads.
    pub(crate) fn evidence(&self) -> Option<LandedEvidence> {
        let text = self.evidence.as_deref()?;
        bongos_approvals_model::from_trailer(&bongos_approvals_model::parse_trailer_text(text)).ok()
    }
}

/// What the state transaction of a landing records for the landed change: `commit` is what the
/// main holds now and `old` what the change was based on.
struct Landed<'a> {
    change_id: &'a str,
    staged: &'a [crate::state_ops::StateOp],
    moves: &'a [crate::router::FileOp],
    commit: &'a str,
    old: &'a str,
    subject: String,
    author: &'a Author,
    approval: &'a str,
    evidence: &'a str,
    root_key_id: &'a str,
    squash: bool,
    now: DateTime<Utc>,
}

/// The part of a landing's state transaction shared by a landing that moves main itself and one
/// whose pull request the remote main took: applies the change's staged state and drops it, runs
/// the move's step 8, writes the `landings` record, sets when approval evidence started (the
/// first landing against trusted approvers with a root) and pins that root, keeps the file moves
/// for after the transaction, and takes the change off the queue.
fn record_landed(tx: &mut crate::state::StateTx, landed: &Landed) -> Result<()> {
    let change_id = landed.change_id;
    let notes = if landed.staged.is_empty() {
        Vec::new()
    } else {
        let notes = tx.apply_ops_for(change_id, landed.staged)?;
        tx.drop_staged(change_id)?;
        notes
    };
    crate::moves::landing_step8(tx, change_id)?;
    let record = LandingRecord {
        commit: landed.commit.to_string(),
        old: landed.old.to_string(),
        subject: landed.subject.clone(),
        author: landed.author.clone(),
        notes,
        approval: Some(landed.approval.to_string()),
        evidence: Some(landed.evidence.to_string()),
        squash: Some(landed.squash),
        generation: tx.generation()?,
    };
    tx.add_landing(
        change_id,
        &toml::to_string(&record).context("serializing a landing")?,
    )?;
    if !landed.root_key_id.is_empty() && tx.meta(APPROVAL_INTEGRITY_SINCE_KEY)?.is_none() {
        tx.set_meta(
            APPROVAL_INTEGRITY_SINCE_KEY,
            &landed
                .now
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        )?;
        tx.set_meta(APPROVAL_ROOT_KEY_ID_KEY, landed.root_key_id)?;
    }
    if !landed.moves.is_empty() {
        // After those an earlier landing could not make, which are tried again.
        let mut kept = tx
            .meta(LANDING_FILE_MOVES_KEY)?
            .and_then(|text| toml::from_str::<LandingFiles>(&text).ok())
            .unwrap_or_default();
        kept.ops.extend(landed.moves.iter().cloned());
        let text = toml::to_string(&kept).context("serializing the file moves of the landing")?;
        tx.set_meta(LANDING_FILE_MOVES_KEY, &text)?;
    }
    tx.queue_remove(change_id)?;
    Ok(())
}

/// The pull request a change was sent as, kept in `meta` under [`pull_request_key`] while the
/// change stays requested: what its landing record says once the remote main holds `commit`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct SentAsRequest {
    /// `None` while the branch is pushed but no request is open for it yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) number: Option<u64>,
    /// What the request's branch was pushed as; its next push is leased on it.
    pub(crate) commit: String,
    /// The remote main the commit is based on.
    pub(crate) old: String,
    pub(crate) subject: String,
    pub(crate) author: Author,
    pub(crate) approval: String,
    /// The approval evidence, as trailer text.
    pub(crate) evidence: String,
    pub(crate) root_key_id: String,
    pub(crate) squash: bool,
}

/// The `meta` key of the request `change_id` was sent as.
pub(crate) fn pull_request_key(change_id: &str) -> String {
    format!("{PULL_REQUEST_KEY_PREFIX}{change_id}")
}

/// Where a test stops or interferes with a landing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProbePoint {
    /// Step 1, before what is uncommitted in the working copy is committed.
    BeforeCommit,
    InQueue,
    BeforeStateTransaction,
    AfterStateTransaction,
    BeforeRefMove,
    AfterRefMove,
    /// A master check read `main`, before it reads the landing state again.
    MasterReadMain,
}

/// Returns true to simulate a crash at that point: the landing stops as a dead process would.
#[cfg(test)]
pub(crate) type Probe = Arc<dyn Fn(ProbePoint, String) -> BoxFuture<'static, bool> + Send + Sync>;

/// The error of a simulated crash.
pub(crate) const SIMULATED_CRASH: &str = "simulated crash";

/// The event a landing that returned `result` ends with. Every way a landing of the change can
/// end has one, so a watcher never waits on a landing that is over; a call that found the change
/// already landing has none, since that landing reports its own end.
fn event_for(result: &Result<LandingResult>) -> Option<LandingEvent> {
    let result = match result {
        Ok(result) => result,
        Err(error) => {
            return Some(LandingEvent::Ended {
                reason: format!("the landing failed: {error:#}"),
            });
        }
    };
    match result {
        LandingResult::Landed { commit } => Some(LandingEvent::Landed {
            commit: commit.clone(),
        }),
        LandingResult::Refused { reasons } => Some(LandingEvent::Refused {
            reasons: reasons.clone(),
        }),
        LandingResult::Conflict { files } => Some(LandingEvent::Conflict {
            files: files.clone(),
        }),
        LandingResult::NoVerdict { reason } if reason == ALREADY_LANDING => None,
        LandingResult::NoVerdict { reason } => Some(LandingEvent::Ended {
            reason: reason.clone(),
        }),
        LandingResult::Abandoned => Some(LandingEvent::Ended {
            reason: LANDING_ABANDONED.to_string(),
        }),
        LandingResult::NotRequested => Some(LandingEvent::Ended {
            reason: "the change was not asked to land".to_string(),
        }),
        LandingResult::Checked { .. } => None,
    }
}

/// The meta a landing commits with: any `Bongos-Move` text stripped, and a subject generated
/// from the change summary when the author wrote none.
fn landing_meta(
    meta: &ChangeMeta,
    summary: &bongos_project_repo_model::ChangeSummary,
) -> ChangeMeta {
    let mut meta = strip_move_meta(meta);
    if strip_trailers(&meta.subject).trim().is_empty() {
        meta.subject = summary.generated_subject();
    }
    take_compatibility_line(&mut meta);
    meta
}

/// How a description line marks a change safe to run beside the old version.
pub const COMPATIBILITY_SAFE_LINE: &str = "Compatibility: safe to run beside the old version, ";
/// How a description line marks a change as needing every lane stopped.
pub const COMPATIBILITY_STOP_LINE: &str = "Compatibility: needs every lane stopped, ";

/// The mark a description line states: `Compatibility: safe to run beside the old version,
/// <reason>` or `Compatibility: needs every lane stopped, <reason>`, written in that case, with a
/// reason of one sentence. `None` for any other line.
pub fn parse_compatibility_line(line: &str) -> Option<CompatibilityMark> {
    let line = line.trim();
    let (safe, reason) = if let Some(reason) = line.strip_prefix(COMPATIBILITY_SAFE_LINE) {
        (true, reason)
    } else if let Some(reason) = line.strip_prefix(COMPATIBILITY_STOP_LINE) {
        (false, reason)
    } else {
        return None;
    };
    let reason = reason.trim();
    if reason.is_empty() || !one_sentence(reason) {
        return None;
    }
    Some(CompatibilityMark {
        safe,
        reason: reason.to_string(),
    })
}

/// Whether `text` is one sentence: no sentence end (`.`, `!` or `?` before a space) inside it.
fn one_sentence(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    !chars
        .windows(2)
        .any(|pair| matches!(pair[0], '.' | '!' | '?') && pair[1].is_whitespace())
}

/// When `meta` carries no mark, the last line of its body that states one (see
/// [`parse_compatibility_line`]) becomes the mark and leaves the body. A line that states no
/// valid mark stays in the body, and the change stays unmarked.
pub fn take_compatibility_line(meta: &mut ChangeMeta) {
    if meta.compatibility.is_some() {
        return;
    }
    let lines: Vec<&str> = meta.body.lines().collect();
    let Some((index, mark)) = lines
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, line)| Some((index, parse_compatibility_line(line)?)))
    else {
        return;
    };
    let body = lines
        .iter()
        .enumerate()
        .filter(|(at, _)| *at != index)
        .map(|(_, line)| *line)
        .collect::<Vec<_>>()
        .join("\n");
    meta.body = body.trim_end().to_string();
    meta.compatibility = Some(mark);
}

/// Lane runs, workflows, agents and the healer wait while master is split; a person's landing
/// is refused instead.
fn waits_for_split(author: &Author) -> bool {
    matches!(
        author.kind(),
        AuthorKind::Agent | AuthorKind::Workflow | AuthorKind::Healer
    )
}

/// Who the commits of `author` are by.
pub(crate) fn author_identity(author: &Author) -> Identity {
    let name = author.name.trim();
    Identity {
        name: if name.is_empty() {
            Identity::default().name
        } else {
            name.to_string()
        },
        email: DEFAULT_IDENTITY_EMAIL.to_string(),
    }
}

/// The files among `files` (relative to `directory`) that still hold conflict markers.
fn files_with_markers(directory: &Path, files: &[String]) -> Vec<String> {
    files
        .iter()
        .filter(|file| {
            std::fs::read_to_string(directory.join(file)).is_ok_and(|text| {
                text.lines()
                    .any(|line| line.starts_with("<<<<<<< ") || line.starts_with(">>>>>>> "))
            })
        })
        .cloned()
        .collect()
}

impl ProjectRepo {
    pub(crate) fn writer_or_error(&self) -> Result<Arc<StateWriter>> {
        self.state
            .as_ref()
            .and_then(|state| state.writer())
            .cloned()
            .context("this project is open in another bongos process; work there or close it")
    }

    /// Whether another process holds this project's writer and this one sends its writes there.
    pub fn works_through_host(&self) -> bool {
        self.writer_or_error().is_err() && self.sink().is_some()
    }

    pub fn set_land_options(&self, options: LandOptions) {
        *self.engine.options.lock() = options;
    }

    pub fn land_options(&self) -> LandOptions {
        self.engine.options.lock().clone()
    }

    /// The events of every landing of this project from now on, with the change id.
    pub fn landing_events(&self) -> mpsc::UnboundedReceiver<(String, LandingEvent)> {
        let (sender, receiver) = mpsc::unbounded();
        self.engine.landing_events.lock().push(sender);
        receiver
    }

    /// The last landing event of `change_id` in this process, if one was announced.
    pub fn landing_status(&self, change_id: &str) -> Option<LandingEvent> {
        self.engine.last_events.lock().get(change_id).cloned()
    }

    /// Whether this process is landing `change_id` or will at once: a `land` of it runs, or it
    /// is a quick edit made here whose landing has not returned yet. A `Requested` change that is
    /// neither, with no landing event, was left by an earlier process.
    pub fn landing_in_process(&self, change_id: &str) -> bool {
        self.engine.is_landing(change_id)
            || self.engine.quick_edits_to_land.lock().contains(change_id)
    }

    /// The repository's events from now on.
    pub fn repo_events(&self) -> mpsc::UnboundedReceiver<RepoEvent> {
        let (sender, receiver) = mpsc::unbounded();
        self.engine.repo_events.lock().push(sender);
        receiver
    }

    /// The change holding the landing lock in this process.
    pub fn landing_holder(&self) -> Option<String> {
        self.engine.holder_id()
    }

    /// Lands `change_id` (or only checks it, by `request.mode`).
    pub fn land(
        &self,
        change_id: &str,
        request: LandRequest,
        cx: &gpui::App,
    ) -> gpui::Task<Result<LandingResult>> {
        self.use_registered_checks(cx);
        // Read now, with the app's copy just made: a later landing's copy never reaches this one.
        let checks = self.landing_rules();
        let repo = self.clone();
        let change_id = change_id.to_string();
        gpui::AppContext::background_spawn(cx, async move {
            repo.land_granted_with(&change_id, request, None, Utc::now(), checks)
                .await
        })
    }

    /// [`Self::land`] without an app, at `now`.
    pub async fn land_now(
        &self,
        change_id: &str,
        request: LandRequest,
        now: DateTime<Utc>,
    ) -> Result<LandingResult> {
        self.land_granted(change_id, request, None, now).await
    }

    /// `project: land` by the person whose context `ctx` is: refused unless it still holds the
    /// attestation of a person at a window. On the person's own change it records a `PersonLand`
    /// approval of what the working copy holds once committed; then it lands like [`Self::land`].
    pub fn land_by_person(
        &self,
        change_id: &str,
        request: LandRequest,
        ctx: WorkContext,
        cx: &gpui::App,
    ) -> gpui::Task<Result<LandingResult>> {
        self.use_registered_checks(cx);
        let checks = self.landing_rules();
        let repo = self.clone();
        let change_id = change_id.to_string();
        gpui::AppContext::background_spawn(cx, async move {
            repo.land_as_person_with(&change_id, request, ctx, Utc::now(), Some(checks))
                .await
        })
    }

    /// [`Self::land_by_person`] without an app, at `now`.
    pub async fn land_as_person(
        &self,
        change_id: &str,
        request: LandRequest,
        ctx: WorkContext,
        now: DateTime<Utc>,
    ) -> Result<LandingResult> {
        self.land_as_person_with(change_id, request, ctx, now, None)
            .await
    }

    async fn land_as_person_with(
        &self,
        change_id: &str,
        request: LandRequest,
        mut ctx: WorkContext,
        now: DateTime<Utc>,
        checks: Option<LandingRules>,
    ) -> Result<LandingResult> {
        let grant = PersonGrant::from_context(&mut ctx).ok_or_else(|| anyhow!(NEEDS_A_WINDOW))?;
        self.land_person_grant(change_id, request, grant, now, checks)
            .await
    }

    /// [`Self::land_as_person`] of the definitions change of an authority handoff, the one land
    /// of a person whose approval is recorded while the project's authority gives approvals
    /// elsewhere: handing the project back to this engine is how they come back here. Refused,
    /// before anything is sent or written, unless the change, as its branch is now, is one
    /// ([`Self::is_handoff_change`]).
    pub async fn land_handoff_as_person(
        &self,
        change_id: &str,
        request: LandRequest,
        mut ctx: WorkContext,
        now: DateTime<Utc>,
    ) -> Result<LandingResult> {
        let row = self
            .change(change_id)?
            .ok_or_else(|| anyhow!("there is no change {change_id}"))?;
        if !self.is_handoff_change(&row).await? {
            bail!(NOT_A_HANDOFF_CHANGE);
        }
        let grant = PersonGrant::from_context(&mut ctx).ok_or_else(|| anyhow!(NEEDS_A_WINDOW))?;
        self.land_person_grant(change_id, request, grant, now, None)
            .await
    }

    /// [`Self::land_handoff_as_person`] by the person `ctx` holds, proven by `line`: the
    /// protected-change proof of this hand-over they signed elsewhere (by pairing), which the
    /// caller verified. Nothing is signed here, so a process with no approval signer (the
    /// headless engine host) lands it: the land approval carries the line, which is checked
    /// against the change before it is written and again by the landing check
    /// ([`Self::handoff_proof_state`]). Refused while another process holds the writer.
    pub async fn land_handoff_with_proof(
        &self,
        change_id: &str,
        request: LandRequest,
        mut ctx: WorkContext,
        line: String,
        now: DateTime<Utc>,
    ) -> Result<LandingResult> {
        let row = self
            .change(change_id)?
            .ok_or_else(|| anyhow!("there is no change {change_id}"))?;
        if !self.is_handoff_change(&row).await? {
            bail!(NOT_A_HANDOFF_CHANGE);
        }
        let grant = PersonGrant::from_context(&mut ctx)
            .ok_or_else(|| anyhow!(NEEDS_A_WINDOW))?
            .with_handoff_proof(line);
        if self.works_through_host() {
            bail!(
                "a hand-over proven by a proof line lands only in the process that holds the writer"
            );
        }
        self.land_person_grant(change_id, request, grant, now, None)
            .await
    }

    /// Lands with `checks`, or with the checks and rules read when it gets to land here.
    async fn land_person_grant(
        &self,
        change_id: &str,
        request: LandRequest,
        grant: PersonGrant,
        now: DateTime<Utc>,
        checks: Option<LandingRules>,
    ) -> Result<LandingResult> {
        // A person's land approves their own change: refused, before anything is sent or
        // written, while approvals are given elsewhere, unless it is a handoff's definitions
        // change. A window that does not hold the writer judges by its own reading; the host
        // judges again when the approval reaches it.
        if request.mode == LandMode::Land {
            self.refuse_deferred_land(change_id).await?;
        }
        if self.works_through_host() {
            // Another process holds the writer: it lands, and the person's approval follows
            // signed from here.
            return self.land_through_host(change_id, request, grant, now).await;
        }
        let checks = checks.unwrap_or_else(|| self.landing_rules());
        self.land_granted_with(change_id, request, Some(grant), now, checks)
            .await
    }

    /// Lands with the checks and rules registered now, read once for every check run of it.
    pub(crate) async fn land_granted(
        &self,
        change_id: &str,
        request: LandRequest,
        grant: Option<PersonGrant>,
        now: DateTime<Utc>,
    ) -> Result<LandingResult> {
        let checks = self.landing_rules();
        self.land_granted_with(change_id, request, grant, now, checks)
            .await
    }

    /// Lands with `checks`: every check run of the landing (the amending and before-queue
    /// checks, and again in the queue's slot or under a remote lock) reads them, whatever
    /// another landing copies from the app meanwhile.
    async fn land_granted_with(
        &self,
        change_id: &str,
        request: LandRequest,
        grant: Option<PersonGrant>,
        now: DateTime<Utc>,
        checks: LandingRules,
    ) -> Result<LandingResult> {
        if grant.is_some() && request.mode == LandMode::Land {
            self.refuse_deferred_land(change_id).await?;
        }
        let mut running_elsewhere = false;
        // Boxed: the landing's state is large, and held inline it overflows the stack of a
        // caller that nests the landing in a deep future (a handoff on the test thread).
        let result = Box::pin(self.land_steps(
            change_id,
            &request,
            grant,
            now,
            &checks,
            &mut running_elsewhere,
        ))
        .await;
        // An abandon that came while a step ran in the working copy removed it under that step
        // (only the lock's holder cannot be abandoned): the git call's failure is the abandon.
        let result = match result {
            Err(error) if !running_elsewhere && self.is_abandoned(change_id).unwrap_or(false) => {
                log::info!("landing {change_id} ended by its abandon: {error:#}");
                Ok(LandingResult::Abandoned)
            }
            result => result,
        };
        // A call that found the change already landing reports nothing, not even its own error:
        // the running landing reports its end.
        if !running_elsewhere && let Some(event) = event_for(&result) {
            self.engine.emit(change_id, event);
        }
        self.engine.signal.notify();
        result
    }

    /// Resolves once `change_id` landed or was abandoned; at once when it already did, or when
    /// it was never requested.
    pub async fn wait_for_landing(&self, change_id: &str) -> Result<LandingResult> {
        loop {
            let wake = self.engine.signal.listen();
            if let Some(result) = self.landing_result(change_id)? {
                return Ok(result);
            }
            wake.await.ok();
        }
    }

    #[allow(unused_variables)]
    pub(crate) async fn probe(&self, point: ProbePoint, change_id: &str) -> bool {
        #[cfg(test)]
        {
            let probe = self.engine.probe.lock().clone();
            if let Some(probe) = probe {
                return probe(point, change_id.to_string()).await;
            }
        }
        false
    }

    #[cfg(test)]
    pub(crate) fn set_probe(&self, probe: Probe) {
        *self.engine.probe.lock() = Some(probe);
    }

    #[cfg(test)]
    pub(crate) fn set_timer(&self, timer: crate::landing_queue::Timer) {
        *self.engine.timer.lock() = Some(timer);
    }

    #[cfg(test)]
    pub(crate) fn set_clock(&self, clock: crate::landing_queue::Clock) {
        *self.engine.clock.lock() = Some(clock);
    }

    async fn land_steps(
        &self,
        change_id: &str,
        request: &LandRequest,
        mut grant: Option<PersonGrant>,
        now: DateTime<Utc>,
        rules: &LandingRules,
        running_elsewhere: &mut bool,
    ) -> Result<LandingResult> {
        let writer = self.writer_or_error()?;
        let _landing = loop {
            let wake = self.engine.signal.listen();
            let running = match self.engine.start_landing(change_id, request.mode) {
                Ok(guard) => break guard,
                Err(running) => running,
            };
            // A land of a change being checked waits for the check to end, then lands: the
            // check never reports a landing's end, so answering "already landing" would leave
            // the land unreported.
            if request.mode == LandMode::Land && running == LandMode::CheckOnly {
                wake.await.ok();
                continue;
            }
            *running_elsewhere = true;
            // A person's `project: land` of a change already landing (waiting for approval)
            // approves what it holds committed; the running landing goes on.
            if let Some(grant) = grant
                && request.mode == LandMode::Land
                && let Some(row) = self.change(change_id)?
            {
                self.record_land_approval(&writer, &row, grant, now).await?;
            }
            return Ok(LandingResult::NoVerdict {
                reason: ALREADY_LANDING.to_string(),
            });
        };
        let mut row = self
            .change(change_id)?
            .ok_or_else(|| anyhow!("there is no change {change_id}"))?;
        match row.state {
            ChangeState::Landed => {
                return Ok(LandingResult::Landed {
                    commit: row.commit.unwrap_or_default(),
                });
            }
            ChangeState::Abandoned => return Ok(LandingResult::Abandoned),
            ChangeState::Open if request.mode == LandMode::Land => {
                row.state = ChangeState::Requested;
                row.updated = now;
                writer.transact(|tx| tx.set_change(&row))?;
            }
            ChangeState::Open | ChangeState::Requested => {}
        }
        let path = self.working_copy_path(&row.name);
        // A quick edit has only its branch: the landing checks it out.
        if !path.is_dir()
            && (!self
                .git
                .branch_exists(&self.location.repository, &row.branch)
                .await
                || self.check_out_change(change_id).await.is_err())
        {
            return Ok(LandingResult::NoVerdict {
                reason: format!("the working copy {} is not checked out", row.name),
            });
        }
        let identity = author_identity(&request.meta.author);
        let waits = waits_for_split(&row.author);

        if request.mode == LandMode::Land
            && let Some(ended) = self.master_gate(change_id, waits).await?
        {
            return Ok(ended);
        }

        // Step 1: a stopped rebase whose files are resolved continues; then what is
        // uncommitted is committed.
        if self.git.rebase_in_progress(&path).await {
            let unmerged = self.git.conflicted_files(&path).await?;
            let marked = files_with_markers(&path, &unmerged);
            if !marked.is_empty() {
                return Ok(LandingResult::Conflict { files: marked });
            }
            if let RebaseOutcome::Conflict { files } =
                self.git.rebase_continue(&path, &identity).await?
            {
                return Ok(LandingResult::Conflict { files });
            }
        }
        let subject = strip_trailers(&request.meta.subject);
        let subject = if subject.is_empty() {
            self.working_copy_subject(&path, &row.name)
        } else {
            subject
        };
        if self.probe(ProbePoint::BeforeCommit, change_id).await {
            bail!(SIMULATED_CRASH);
        }
        self.git.commit_if_dirty(&path, &subject, &identity).await?;
        if request.mode == LandMode::Land
            && let Some(grant) = grant.take()
        {
            self.record_land_approval(&writer, &row, grant, now).await?;
        }

        // The remote main a landing on a remote authority last fetched, once it sent the change
        // back to be amended on it; the change is then based on it rather than on the local
        // verified commit, which may lag behind it.
        let mut remote_base: Option<String> = None;
        'steps: loop {
            // Edits typed while the change waited (for a split master, or to go round again
            // after an earlier landing) are never swept into an amend commit or a rebase.
            if !self.git.is_clean(&path).await? {
                return Ok(LandingResult::NoVerdict {
                    reason: UNSAVED_EDITS.to_string(),
                });
            }
            // Step 2.
            if let Some(ended) = self
                .drop_amendments(&writer, &mut row, &path, &identity)
                .await?
            {
                return Ok(ended);
            }
            let verified = match &remote_base {
                Some(base) => base.clone(),
                None => self.shown_commit().await?.0,
            };
            if let RebaseOutcome::Conflict { files } =
                self.git.rebase(&path, &verified, &identity).await?
            {
                return Ok(LandingResult::Conflict { files });
            }
            let mut based_on = verified;

            // Step 3: the amending checks first, then every other check on the final tree.
            self.engine.emit(change_id, LandingEvent::Checking);
            let (amend_stamps, mut run) = match self
                .run_amending_checks(&writer, rules, &mut row, &path, &based_on, &request.meta)
                .await?
            {
                Amended::Done { stamps, run } => (stamps, run),
                Amended::NoVerdict(reason) => return Ok(LandingResult::NoVerdict { reason }),
            };
            let started_seen = run.started_touched();
            let meta = landing_meta(&request.meta, &run.facts.summary);
            run.meta = meta.clone();
            let checked_tip = self.git.rev_parse(&path, "HEAD").await?;
            let mut checks = self.run_builtins(&writer, &run)?;
            if request.mode == LandMode::CheckOnly {
                for phase in [CheckPhase::BeforeQueue, CheckPhase::InQueue] {
                    checks.extend(self.run_registered(&writer, &mut run, phase).await?.0);
                }
                let (_, approval, _) = self
                    .judge_approval(&writer, &row, &mut run, &checked_tip, now, true)
                    .await?;
                checks.push(approval);
                return Ok(LandingResult::Checked {
                    tree: run.tree().to_string(),
                    checks,
                });
            }
            // The cheap checks first: a change they refuse never waits for a slow one.
            if let Some(ended) = verdict(&checks) {
                return Ok(ended);
            }
            let (before, mut seen) = self
                .run_registered(&writer, &mut run, CheckPhase::BeforeQueue)
                .await?;
            if let Some(ended) = verdict(&before) {
                return Ok(ended);
            }
            seen.extend(amend_stamps);

            // Step 4: approval, waited for here, outside the queue and its lock. The wait is
            // announced again whenever the approval rows changed and still are not enough, so a
            // person who approved hears that the landing waits on.
            let mut told: Option<Vec<ApprovalRow>> = None;
            let approval_result = loop {
                let wake = self.engine.signal.listen();
                match self.change(change_id)?.map(|row| row.state) {
                    Some(ChangeState::Requested) => {}
                    Some(ChangeState::Abandoned) | None => return Ok(LandingResult::Abandoned),
                    Some(_) => {
                        if let Some(ended) = self.landing_result(change_id)? {
                            return Ok(ended);
                        }
                    }
                }
                // A commit made while it waited is a new author part: the checks run again.
                if self.git.rev_parse(&path, "HEAD").await? != checked_tip {
                    drop(run);
                    continue 'steps;
                }
                // The rows are read before the judgment, so a wait never claims a row the
                // judgment did not see.
                let rows = self.approvals(change_id)?;
                // Judged at the clock's time: a key retired while the change waited no longer
                // verifies.
                let judged_at = self.engine.judged_at(now);
                let (approval, result, _) = self
                    .judge_approval(&writer, &row, &mut run, &checked_tip, judged_at, false)
                    .await?;
                if approval.is_approved() {
                    break result;
                }
                if told.as_ref() != Some(&rows) {
                    self.engine.emit(
                        change_id,
                        LandingEvent::Waiting {
                            reason: LandingWait::relayed(
                                approval.waiting_reason().unwrap_or_default(),
                            ),
                            approvals: rows.len(),
                        },
                    );
                    told = Some(rows);
                }
                wake.await.ok();
            };
            // The materialized trees go; the queue step reads the tree it lands.
            drop(run);

            // A move's source removal waits here, outside the queue and its lock, until the
            // move's target landed (it is checked again at step 6, under the lock).
            if let Some(ended) = self.wait_for_move_gate(change_id).await? {
                return Ok(ended);
            }

            // Under an authority whose main lives on its remote, steps 5 to 9 run under the
            // shared lock against the remote main instead of in this engine's queue.
            if let Some((remote, token)) = self.remote_landing() {
                let attempt = RemoteAttempt {
                    writer: &writer,
                    change_id,
                    path: &path,
                    identity: &identity,
                    meta: &meta,
                    rules,
                    based_on,
                    checked_tip,
                    seen: &seen,
                    before: &before,
                    approval_result: &approval_result,
                    waits,
                    now,
                };
                match self
                    .land_on_remote(remote.as_ref(), &token, &mut row, attempt)
                    .await?
                {
                    RemoteStep::Ended(ended) => return Ok(ended),
                    RemoteStep::Again { base } => {
                        if base.is_some() {
                            remote_base = base;
                        }
                        continue;
                    }
                }
            }

            // Step 5.
            let slot = match self.enter_queue(&writer, change_id, waits).await? {
                Ok(slot) => slot,
                Err(ended) => return Ok(ended),
            };
            let entered = Instant::now();
            if self.probe(ProbePoint::InQueue, change_id).await {
                slot.keep();
                bail!(SIMULATED_CRASH);
            }

            // Abandoned (or landed elsewhere) while it waited for the lock.
            if request.mode == LandMode::Land
                && let Some(ended) = self.landing_result(change_id)?
            {
                return Ok(ended);
            }
            // A commit made while it waited for the lock is a new author part, approved by
            // nothing yet: back to step 2, and in at the back of the queue.
            if self.git.rev_parse(&path, "HEAD").await? != checked_tip {
                drop(slot);
                continue;
            }

            // Step 6.
            match self.check_master_as(Some(change_id)).await? {
                MasterStatus::Clean => {}
                MasterStatus::Split(_) if waits => {
                    drop(slot);
                    continue;
                }
                status => {
                    return Ok(LandingResult::Refused {
                        reasons: vec![status.refusal()],
                    });
                }
            }
            match self.read_state(|read| crate::moves::gate(read, change_id))? {
                crate::moves::Gate::Go => {}
                crate::moves::Gate::Refuse(reason) => {
                    return Ok(LandingResult::Refused {
                        reasons: vec![reason],
                    });
                }
                crate::moves::Gate::Wait(_) => {
                    drop(slot);
                    continue;
                }
            }
            let verified_now = self.shown_commit().await?.0;
            let rebased = verified_now != based_on;
            if rebased {
                if !self.git.is_clean(&path).await? {
                    return Ok(LandingResult::NoVerdict {
                        reason: UNSAVED_EDITS.to_string(),
                    });
                }
                if !row.amend_commits.is_empty() {
                    // Dropped before the rebase, then amended again on the rebased author part,
                    // and back in at the end of the queue.
                    drop(slot);
                    continue;
                }
                if let RebaseOutcome::Conflict { files } =
                    self.git.rebase(&path, &verified_now, &identity).await?
                {
                    return Ok(LandingResult::Conflict { files });
                }
                based_on = verified_now;
            }
            let tip = self.git.rev_parse(&path, "HEAD").await?;
            if !rebased && tip != checked_tip {
                drop(slot);
                continue;
            }
            let mut run = self
                .prepare_checks(rules, change_id, &based_on, &tip, &meta, &row.author)
                .await?;
            if let Some(refused) = crate::document_checks::route_refusal(
                run.document.as_ref(),
                run.record.as_ref(),
                self.land_options().squash,
                false,
            ) {
                return Ok(refused);
            }
            // A before-queue or amending check whose stamp moved runs again: back to step 3,
            // and in at the back of the queue.
            if !self.moved_stamps(&mut run, &seen).await?.is_empty() {
                drop(run);
                drop(slot);
                continue;
            }
            // A task the change touches was started while it waited: its amendments were
            // bounded by the tasks started then, so it goes back to step 3, where they are
            // dropped and redone (or the checks judge the author's part again), and in at the
            // back of the queue.
            if !row.amend_commits.is_empty() && run.started_touched() != started_seen {
                drop(run);
                drop(slot);
                continue;
            }
            // Approval is judged again on the tree that lands: a person's row still counts when
            // the rebase kept the author part, and anything else goes back to wait at step 4.
            let judged_at = self.engine.judged_at(now);
            let (approval, _, landed_approval) = self
                .judge_approval(&writer, &row, &mut run, &tip, judged_at, false)
                .await?;
            let Some(approval_line) = approved_line(&approval) else {
                drop(run);
                drop(slot);
                continue;
            };
            let evidence = self.landing_evidence(landed_approval);
            // The in-queue checks run under the lock, so they get what is left of the queue
            // limit: a check still running then is dropped, the change waits with no verdict,
            // and the lock goes to the next change as the slot is dropped.
            let options = self.land_options();
            let remaining = options.queue_limit.saturating_sub(entered.elapsed());
            let in_queue = {
                let checks = std::pin::pin!(async {
                    let mut results = self.run_builtins(&writer, &run)?;
                    results.extend(
                        self.run_registered(&writer, &mut run, CheckPhase::InQueue)
                            .await?
                            .0,
                    );
                    anyhow::Ok(results)
                });
                let deadline = (self.engine.timer())(remaining);
                match futures::future::select(checks, deadline).await {
                    Either::Left((results, _)) => Some(results?),
                    Either::Right(_) => None,
                }
            };
            let Some(in_queue) = in_queue else {
                return Ok(LandingResult::NoVerdict {
                    reason: format!(
                        "the landing took longer than the queue limit of {} seconds; land again",
                        options.queue_limit.as_secs()
                    ),
                });
            };
            if let Some(ended) = verdict(&in_queue) {
                return Ok(ended);
            }
            let tree = run.tree().to_string();
            let document = run.document.take();
            drop(run);

            // Step 7.
            let repository = &self.location.repository;
            let new = if options.squash {
                let results: Vec<&CheckResult> = before
                    .iter()
                    .chain(&in_queue)
                    .chain(std::iter::once(&approval_result))
                    .collect();
                self.squash_commit(
                    change_id,
                    &meta,
                    &results,
                    &tree,
                    &evidence,
                    &based_on,
                    &identity,
                    document.as_ref(),
                )
                .await?
            } else {
                tip
            };
            let main = self.git.rev_parse(repository, MAIN_BRANCH).await?;
            if main != based_on {
                return Ok(LandingResult::Refused {
                    reasons: vec![format!(
                        "master moved to {main} during the landing; land again"
                    )],
                });
            }

            // Steps 8 and 9.
            log::info!("{change_id}: {approval_line}");
            match self
                .finish_landing(
                    &writer,
                    LandingHold::Queue(slot),
                    &mut row,
                    &meta,
                    (&based_on, &new),
                    approval_line,
                    &evidence,
                    options.squash,
                    now,
                )
                .await?
            {
                Some(ended) => return Ok(ended),
                // The grant that approved it was revoked after it was judged: back to step 2,
                // where approval is judged again.
                None => continue,
            }
        }
    }

    /// The landing of the project's authority, with the proof that main lives on its remote;
    /// `None` when changes land through this engine's queue.
    pub(crate) fn remote_landing(&self) -> Option<(Arc<dyn RemoteLanding>, RemoteMain)> {
        let route = self.opened_authority()?.landing();
        let token = route.remote_main()?;
        match route {
            LandingRoute::Remote(remote) => Some((remote, token)),
            LandingRoute::LocalQueue => None,
        }
    }

    /// Steps 5 to 9 on a remote main: under the shared `landing` lock (waited for up to the
    /// queue limit), released on every way out.
    async fn land_on_remote(
        &self,
        remote: &dyn RemoteLanding,
        token: &RemoteMain,
        row: &mut ChangeRow,
        attempt: RemoteAttempt<'_>,
    ) -> Result<RemoteStep> {
        let limit = self.land_options().queue_limit;
        let guard = match remote.lock(token, limit).await {
            Ok(RemoteLock::Taken(guard)) => guard,
            Ok(RemoteLock::HeldBy(engine)) => {
                return Ok(RemoteStep::Ended(LandingResult::NoVerdict {
                    reason: format!("{LANDING_LOCK_HELD_BY} {engine}"),
                }));
            }
            Err(error) => {
                return Ok(RemoteStep::Ended(LandingResult::NoVerdict {
                    reason: format!("the landing lock could not be taken: {error}; land again"),
                }));
            }
        };
        let result = self
            .land_under_remote_lock(remote, token, row, attempt)
            .await;
        guard.release().await;
        result
    }

    /// Steps 6 to 9 on a remote main, under its lock: fetch the remote main and the task refs,
    /// rebase on that main, judge the change again with the remote's started tasks, push the main
    /// under a lease on the commit fetched, then record the landing and move the local main. A
    /// lost lease runs again from the fetch, within the authority's retry policy.
    async fn land_under_remote_lock(
        &self,
        remote: &dyn RemoteLanding,
        token: &RemoteMain,
        row: &mut ChangeRow,
        attempt: RemoteAttempt<'_>,
    ) -> Result<RemoteStep> {
        let RemoteAttempt {
            writer,
            change_id,
            path,
            identity,
            meta,
            rules,
            mut based_on,
            checked_tip,
            seen,
            before,
            approval_result,
            waits,
            now,
        } = attempt;
        let entered = Instant::now();
        // Abandoned (or landed elsewhere) while it waited for the lock.
        if let Some(ended) = self.landing_result(change_id)? {
            return Ok(RemoteStep::Ended(ended));
        }
        // A commit made while it waited for the lock is a new author part: back to step 2.
        if self.git.rev_parse(path, "HEAD").await? != checked_tip {
            return Ok(RemoteStep::Again { base: None });
        }
        match self.check_master().await? {
            MasterStatus::Clean => {}
            MasterStatus::Split(_) if waits => return Ok(RemoteStep::Again { base: None }),
            status => {
                return Ok(RemoteStep::Ended(LandingResult::Refused {
                    reasons: vec![status.refusal()],
                }));
            }
        }
        match self.read_state(|read| crate::moves::gate(read, change_id))? {
            crate::moves::Gate::Go => {}
            crate::moves::Gate::Refuse(reason) => {
                return Ok(RemoteStep::Ended(LandingResult::Refused {
                    reasons: vec![reason],
                }));
            }
            crate::moves::Gate::Wait(_) => return Ok(RemoteStep::Again { base: None }),
        }
        // The local main, which the landing moves once the remote main holds the change.
        let mut old = self.shown_commit().await?.0;
        let repository = &self.location.repository;
        let policy = remote.retry();
        let mut tip = checked_tip;
        let mut retries = 0u32;
        loop {
            let fetched = match remote.fetch(token).await {
                Ok(fetched) => fetched,
                Err(error) => {
                    return Ok(RemoteStep::Ended(LandingResult::NoVerdict {
                        reason: format!(
                            "the remote main could not be fetched: {error}; land again"
                        ),
                    }));
                }
            };
            // The local main follows the remote one by a fast-forward only: a remote main that
            // does not hold it would drop the commits only this machine has.
            if let Some(fetched_main) = &fetched.main
                && *fetched_main != old
                && !self.git.is_ancestor(repository, &old, fetched_main).await
            {
                return Ok(RemoteStep::Ended(LandingResult::Refused {
                    reasons: vec![format!(
                        "{MAIN_DIVERGED} (this machine's main is {old}, the remote main is \
                         {fetched_main}); bring the two together, then land again"
                    )],
                }));
            }
            // The remote main is the truth: what other engines landed (or a landing of this
            // engine whose local half was cut short) is adopted before this change lands on it.
            if let Some(fetched_main) = &fetched.main
                && *fetched_main != old
            {
                match self.adopt_remote_main(&fetched, token).await {
                    Ok(Adoption::Held { commit, .. }) => {
                        return Ok(RemoteStep::Ended(LandingResult::NoVerdict {
                            reason: format!(
                                "{UNCONFIRMED_AUTHORITY_CHANGE} {commit}; land again once the \
                                 handoff is confirmed"
                            ),
                        }));
                    }
                    Ok(Adoption::Adopted { .. } | Adoption::Unchanged) => {}
                    Ok(Adoption::Rewritten { main, verified }) => {
                        return Ok(RemoteStep::Ended(LandingResult::Refused {
                            reasons: vec![format!(
                                "{MAIN_DIVERGED} (this machine's verified commit is {verified}, \
                                 the main is {main}); bring the two together, then land again"
                            )],
                        }));
                    }
                    Ok(Adoption::Deferred { reason }) => {
                        return Ok(RemoteStep::Ended(LandingResult::NoVerdict {
                            reason: format!(
                                "the remote main {fetched_main} could not be adopted now \
                                 ({reason}); land again"
                            ),
                        }));
                    }
                    Err(error) => {
                        return Ok(RemoteStep::Ended(LandingResult::NoVerdict {
                            reason: format!(
                                "the remote main could not be adopted: {error:#}; land again"
                            ),
                        }));
                    }
                }
                old = self.shown_commit().await?.0;
                // The landing moves local main from `old` to the pushed commit, so every commit
                // between them must have been walked by the adoption: anything short of the
                // fetched main lands nothing.
                if old != *fetched_main {
                    return Ok(RemoteStep::Ended(LandingResult::NoVerdict {
                        reason: format!(
                            "this machine's main is {old}, short of the remote main \
                             {fetched_main} after adopting it; land again"
                        ),
                    }));
                }
            }
            // A remote with no main yet takes this engine's main as its first.
            let remote_main = fetched.main.clone().unwrap_or_else(|| old.clone());
            if remote_main != based_on {
                if !self.git.is_clean(path).await? {
                    return Ok(RemoteStep::Ended(LandingResult::NoVerdict {
                        reason: UNSAVED_EDITS.to_string(),
                    }));
                }
                if !row.amend_commits.is_empty() {
                    // Dropped, then amended again on the remote main.
                    return Ok(RemoteStep::Again {
                        base: Some(remote_main),
                    });
                }
                if let RebaseOutcome::Conflict { files } =
                    self.git.rebase(path, &remote_main, identity).await?
                {
                    return Ok(RemoteStep::Ended(LandingResult::Conflict { files }));
                }
                based_on = remote_main;
                tip = self.git.rev_parse(path, "HEAD").await?;
            } else if self.git.rev_parse(path, "HEAD").await? != tip {
                return Ok(RemoteStep::Again {
                    base: Some(based_on),
                });
            }
            let again = RemoteStep::Again {
                base: Some(based_on.clone()),
            };
            let mut run = self
                .prepare_checks_with_live(
                    rules,
                    change_id,
                    &based_on,
                    &tip,
                    meta,
                    &row.author,
                    Some(fetched.live.clone()),
                )
                .await?;
            if let Some(refused) = crate::document_checks::route_refusal(
                run.document.as_ref(),
                run.record.as_ref(),
                self.land_options().squash,
                remote.sends_requests(),
            ) {
                return Ok(RemoteStep::Ended(refused));
            }
            if !self.moved_stamps(&mut run, seen).await?.is_empty() {
                return Ok(again);
            }
            // The started tasks are read from the remote's task refs here, which step 3 did not
            // read, so the set seen then is not compared: the in-queue built-ins judge the change
            // against them instead.
            let judged_at = self.engine.judged_at(now);
            let (approval, _, landed_approval) = self
                .judge_approval(writer, row, &mut run, &tip, judged_at, false)
                .await?;
            let Some(approval_line) = approved_line(&approval) else {
                return Ok(again);
            };
            let evidence = self.landing_evidence(landed_approval);
            let options = self.land_options();
            let remaining = options.queue_limit.saturating_sub(entered.elapsed());
            let in_queue = {
                let checks = std::pin::pin!(async {
                    let mut results = self.run_builtins(writer, &run)?;
                    results.extend(
                        self.run_registered(writer, &mut run, CheckPhase::InQueue)
                            .await?
                            .0,
                    );
                    anyhow::Ok(results)
                });
                let deadline = (self.engine.timer())(remaining);
                match futures::future::select(checks, deadline).await {
                    Either::Left((results, _)) => Some(results?),
                    Either::Right(_) => None,
                }
            };
            let Some(in_queue) = in_queue else {
                return Ok(RemoteStep::Ended(LandingResult::NoVerdict {
                    reason: format!(
                        "the landing took longer than the queue limit of {} seconds; land again",
                        options.queue_limit.as_secs()
                    ),
                }));
            };
            if let Some(ended) = verdict(&in_queue) {
                return Ok(RemoteStep::Ended(ended));
            }
            let tree = run.tree().to_string();
            let document = run.document.take();
            drop(run);
            let new = if options.squash {
                let results: Vec<&CheckResult> = before
                    .iter()
                    .chain(&in_queue)
                    .chain(std::iter::once(approval_result))
                    .collect();
                self.squash_commit(
                    change_id,
                    meta,
                    &results,
                    &tree,
                    &evidence,
                    &based_on,
                    identity,
                    document.as_ref(),
                )
                .await?
            } else {
                tip.clone()
            };
            let main = self.git.rev_parse(repository, MAIN_BRANCH).await?;
            if main != old {
                return Ok(RemoteStep::Ended(LandingResult::Refused {
                    reasons: vec![format!(
                        "master moved to {main} during the landing; land again"
                    )],
                }));
            }

            // A landing by pull request ends here: the checks ran, and the remote main is
            // moved by whoever merges the request.
            if remote.sends_requests() {
                let sent = SentAsRequest {
                    number: None,
                    commit: new.clone(),
                    old: based_on.clone(),
                    subject: strip_trailers(&meta.subject),
                    author: meta.author.clone(),
                    approval: approval_line,
                    evidence: trailer_text(&evidence),
                    root_key_id: evidence.root_key_id.clone(),
                    squash: options.squash,
                };
                let request = RequestToSend {
                    change_id: change_id.to_string(),
                    branch: row.branch.clone(),
                    title: sent.subject.clone(),
                    body: meta.body.clone(),
                };
                return self
                    .send_as_request(remote, token, writer, request, sent)
                    .await
                    .map(RemoteStep::Ended);
            }

            // The remote main first: it is the main. The local one follows.
            match remote.push(token, &new, fetched.main.as_deref()).await {
                Ok(()) => {}
                Err(StateError::Contention { .. }) => {
                    if policy.exhausted(retries) {
                        return Ok(RemoteStep::Ended(LandingResult::NoVerdict {
                            reason: format!(
                                "the remote main kept moving; gave up after {} tries; land again",
                                retries.saturating_add(1)
                            ),
                        }));
                    }
                    remote.pause(retries).await;
                    retries += 1;
                    continue;
                }
                Err(error) => {
                    return Ok(RemoteStep::Ended(LandingResult::NoVerdict {
                        reason: format!(
                            "the remote main could not be written: {error}; land again"
                        ),
                    }));
                }
            }

            log::info!("{change_id}: {approval_line}");
            let finished = self
                .finish_landing(
                    writer,
                    LandingHold::Remote,
                    row,
                    meta,
                    (&old, &new),
                    approval_line,
                    &evidence,
                    options.squash,
                    now,
                )
                .await;
            // The remote main is `new` now. After a landing recorded here this adopts nothing
            // (or completes a ref move that failed); after one that was not, local main follows
            // the remote main all the same.
            let pushed = FetchedMain {
                main: Some(new.clone()),
                live: fetched.live.clone(),
            };
            let adopted = self.adopt_remote_main(&pushed, token).await;
            let why = match finished {
                Ok(Some(LandingResult::Landed { commit })) => {
                    if let Err(error) = adopted {
                        log::error!("adopting the remote main after {change_id}: {error:#}");
                    }
                    return Ok(RemoteStep::Ended(LandingResult::Landed { commit }));
                }
                Ok(Some(other)) => format!("{other:?}"),
                Ok(None) => "the grant that approved it was revoked".to_string(),
                Err(error) => format!("{error:#}"),
            };
            log::error!("{change_id} landed on the remote main as {new}, but here: {why}");
            let followed = match adopted {
                Ok(Adoption::Adopted { commit }) => commit == new,
                Ok(_) => false,
                Err(error) => {
                    log::error!("adopting the remote main after {change_id}: {error:#}");
                    false
                }
            };
            let reason = if followed {
                format!(
                    "{LANDED_ON_REMOTE} {new}; this machine's main followed it, but the landing \
                     is not recorded here ({why})"
                )
            } else {
                format!("{LANDED_ON_REMOTE} {new}; this machine's main did not follow ({why})")
            };
            return Ok(RemoteStep::Ended(LandingResult::NoVerdict { reason }));
        }
    }

    /// Whether `held` is this change sent earlier: a commit with the same tree and the same
    /// parents as `commit`, which a landing whose record was lost builds again (with a new time).
    async fn same_change(&self, held: &str, commit: &str) -> bool {
        let repository = &self.location.repository;
        let (Ok(held_tree), Ok(tree)) = (
            self.git.tree_of(repository, held).await,
            self.git.tree_of(repository, commit).await,
        ) else {
            return false;
        };
        let (Ok(held_parents), Ok(parents)) = (
            self.git.parents_of(repository, held).await,
            self.git.parents_of(repository, commit).await,
        ) else {
            return false;
        };
        held_tree == tree && held_parents == parents
    }

    /// Sends the checked change as a pull request and records the request under the change, which
    /// stays requested until [`Self::mark_requests_landed`] finds its commit on the remote main.
    ///
    /// The branch is pushed leased on the commit the remote holds it as (read just before): a
    /// branch that holds the commit already is not pushed again, one that holds an ancestor of the
    /// commit or the commit this engine recorded is moved, and one that holds anything else is
    /// left alone. The commit is recorded as soon as the push is made, so a request that fails to
    /// open is retried by the next landing.
    async fn send_as_request(
        &self,
        remote: &dyn RemoteLanding,
        token: &RemoteMain,
        writer: &Arc<StateWriter>,
        request: RequestToSend,
        mut sent: SentAsRequest,
    ) -> Result<LandingResult> {
        if request.title.trim().is_empty() {
            return Ok(LandingResult::NoVerdict {
                reason: "a pull request needs a subject; give the change one and land again"
                    .to_string(),
            });
        }
        let key = pull_request_key(&request.change_id);
        let recorded =
            self.read_state(|read| read.meta(&key))?.and_then(|text| {
                match toml::from_str::<SentAsRequest>(&text) {
                    Ok(earlier) => Some(earlier.commit),
                    Err(error) => {
                        log::warn!(
                            "the record of the pull request of {} is unreadable ({error}); \
                         the branch is judged by what the remote holds",
                            request.change_id
                        );
                        None
                    }
                }
            });
        // The lease follows what the remote holds, which a record here may not say (a branch
        // pushed by hand, a push whose record was lost, a branch the forge deleted).
        let observed = match remote.request_branch_value(token, &request.branch).await {
            Ok(observed) => observed,
            Err(error) => {
                return Ok(LandingResult::NoVerdict {
                    reason: format!(
                        "the branch {} could not be read on the remote: {error}; land again",
                        request.branch
                    ),
                });
            }
        };
        let lease: Option<Option<String>> = match observed {
            Some(held) if held == sent.commit => None,
            Some(held) => {
                let repository = &self.location.repository;
                let ours = recorded.as_deref() == Some(held.as_str())
                    || self.git.is_ancestor(repository, &held, &sent.commit).await
                    || self.same_change(&held, &sent.commit).await;
                if !ours {
                    return Ok(LandingResult::NoVerdict {
                        reason: format!(
                            "the branch {} on the remote holds commits this change does not \
                             contain; rebase the change onto it or remove the branch, then land \
                             again",
                            request.branch
                        ),
                    });
                }
                Some(Some(held))
            }
            None => Some(None),
        };
        if let Some(expected) = lease
            && let Err(error) = remote
                .push_request_branch(token, &request.branch, &sent.commit, expected.as_deref())
                .await
        {
            return Ok(LandingResult::NoVerdict {
                reason: format!(
                    "the branch {} could not be pushed: {error}; land again",
                    request.branch
                ),
            });
        }
        let record = |sent: &SentAsRequest| -> Result<()> {
            let text = toml::to_string(sent).context("serializing a sent pull request")?;
            writer.transact(|tx| {
                // An abandon that committed first wins: nothing is recorded for it.
                if tx.change(&request.change_id)?.map(|row| row.state)
                    == Some(ChangeState::Requested)
                {
                    tx.set_meta(&key, &text)?;
                }
                Ok(())
            })
        };
        record(&sent)?;
        match remote.send_request(token, request.clone()).await {
            Ok(SentRequest { number }) => {
                sent.number = Some(number);
                record(&sent)?;
                Ok(LandingResult::NoVerdict {
                    reason: format!("{SENT_AS_PULL_REQUEST} #{number}"),
                })
            }
            Err(error) => Ok(LandingResult::NoVerdict {
                reason: format!("the pull request could not be sent: {error}; land again"),
            }),
        }
    }

    /// Whether `change_id` waits for the pull request it was sent as: it is still `Requested`
    /// and its request is recorded. Kept in the state store, so a later process knows it too.
    pub fn waits_for_request(&self, change_id: &str) -> Result<bool> {
        let key = pull_request_key(change_id);
        self.read_state(|read| {
            let requested = read
                .change(change_id)?
                .is_some_and(|row| row.state == ChangeState::Requested);
            Ok(requested && read.meta(&key)?.is_some())
        })
    }

    /// Forgets that `change_id` was sent as a pull request, as a crash between the push of its
    /// branch and the record of it would.
    #[cfg(feature = "test-support")]
    pub fn forget_sent_request(&self, change_id: &str) -> Result<()> {
        let writer = self.writer_or_error()?;
        let key = pull_request_key(change_id);
        writer.transact(|tx| tx.delete_meta(&key))
    }

    /// Marks landed every requested change sent as a pull request whose sent commit the verified
    /// commit holds, or whose request the forge reports merged (a squash or rebase merge puts
    /// other commits on main), and answers their ids. Run after the remote main was adopted, so
    /// the ancestry is a local check: the change lands once this machine's verified main holds
    /// it, and the forge is asked only about the requests it does not hold. Each is recorded
    /// as a landing made here is ([`record_landed`]): its staged state applied, its move's step 8,
    /// and its `landings` record with the approval the landing judged when it sent the request.
    /// A landing that sends no requests marks nothing.
    pub async fn mark_requests_landed(&self) -> Result<Vec<String>> {
        let Some((remote, token)) = self.remote_landing() else {
            return Ok(Vec::new());
        };
        if !remote.sends_requests() {
            return Ok(Vec::new());
        }
        let writer = self.writer_or_error()?;
        let Some(verified) = writer.read(|read| read.verified_commit())? else {
            return Ok(Vec::new());
        };
        let sent = self.read_state(|read| {
            let mut sent = Vec::new();
            for row in read.changes()? {
                if row.state != ChangeState::Requested {
                    continue;
                }
                let key = pull_request_key(&row.change_id);
                if let Some(text) = read.meta(&key)?
                    && let Ok(request) = toml::from_str::<SentAsRequest>(&text)
                {
                    sent.push((row, key, request));
                }
            }
            Ok(sent)
        })?;
        let repository = &self.location.repository;
        let mut marked = Vec::new();
        for (row, key, sent) in sent {
            if !self
                .git
                .is_ancestor(repository, &sent.commit, &verified)
                .await
                && !self
                    .forge_reports_merged(&*remote, &token, &row.change_id, sent.number, &verified)
                    .await
            {
                continue;
            }
            let change_id = row.change_id.clone();
            match self.record_request_landed(&writer, row, &key, &sent).await {
                Ok(true) => marked.push(change_id),
                Ok(false) => {}
                Err(error) => {
                    log::error!(
                        "{change_id} is on main as {}, but here: {error:#}",
                        sent.commit
                    )
                }
            }
        }
        Ok(marked)
    }

    /// Whether the forge reports the request `number` of `change_id` merged: a squash or
    /// rebase merge leaves the sent commit off main, so its ancestry cannot tell. A request not
    /// opened yet, or a forge that cannot answer now (logged), is not merged. The request counts
    /// as merged only once `verified` (this machine's verified main) holds the commit the forge
    /// names for the merge, so a change is never landed ahead of its main; a merge with no commit
    /// named is not merged here.
    async fn forge_reports_merged(
        &self,
        remote: &dyn RemoteLanding,
        token: &RemoteMain,
        change_id: &str,
        number: Option<u64>,
        verified: &str,
    ) -> bool {
        let Some(number) = number else {
            return false;
        };
        match remote.request_merged(token, number).await {
            Ok(None) => false,
            // A merge whose commit the forge does not name cannot be checked against main: it
            // is not landed here, and the sent commit's own ancestry (checked first) or a later
            // answer that names the commit lands it.
            Ok(Some(MergedRequest { commit: None })) => {
                log::info!(
                    "{change_id}: pull request #{number} is merged, but the forge names no merge \
                     commit to find on main; it is not marked landed yet"
                );
                false
            }
            Ok(Some(MergedRequest {
                commit: Some(commit),
            })) => {
                self.git
                    .is_ancestor(&self.location.repository, &commit, verified)
                    .await
            }
            Err(error) => {
                log::warn!("{change_id}: asking whether pull request #{number} merged: {error}");
                false
            }
        }
    }

    /// Records `row`, sent as the request `sent`, landed: the state transaction a landing made
    /// here runs, without moving main or the verified commit (the adoption did). `false` when
    /// the row is no longer requested.
    async fn record_request_landed(
        &self,
        writer: &Arc<StateWriter>,
        row: ChangeRow,
        key: &str,
        sent: &SentAsRequest,
    ) -> Result<bool> {
        let change_id = row.change_id.clone();
        let staged = writer
            .read(|read| read.staged(&change_id))?
            .unwrap_or_default();
        let mut moves = staged_file_ops(&staged);
        moves.extend(writer.read(|read| crate::moves::landing_files(read, &change_id))?);
        // The commit is on main already: a file move refused here is left out, not the landing.
        moves.retain(|op| match check_file_op(&self.location.files, op) {
            Ok(()) => true,
            Err(error) => {
                log::error!("{change_id} landed, but a file move is refused: {error:#}");
                false
            }
        });
        let now = Utc::now();
        let mut landed = row;
        landed.state = ChangeState::Landed;
        landed.commit = Some(sent.commit.clone());
        landed.updated = now;
        let done = writer.transact_with(&sent.author, &staged, |tx| {
            let current = tx.change(&change_id)?;
            if current.as_ref().map(|row| row.state) != Some(ChangeState::Requested) {
                return Ok(false);
            }
            record_landed(
                tx,
                &Landed {
                    change_id: &change_id,
                    staged: &staged,
                    moves: &moves,
                    commit: &sent.commit,
                    old: &sent.old,
                    subject: sent.subject.clone(),
                    author: &sent.author,
                    approval: &sent.approval,
                    evidence: &sent.evidence,
                    root_key_id: &sent.root_key_id,
                    squash: sent.squash,
                    now,
                },
            )?;
            tx.set_change(&landed)?;
            tx.delete_meta(key)?;
            Ok(true)
        })?;
        if !done {
            return Ok(false);
        }
        if !moves.is_empty()
            && let Err(error) = self.run_landing_file_ops(writer)
        {
            log::error!("{change_id} landed, but {error:#}");
        }
        self.remove_working_copy(&landed).await;
        Ok(true)
    }

    /// The commit of a squashed landing: the change's tree on `based_on`, with the message of
    /// `meta`, the words of the check `results`, the approval `evidence`, the move trailers and the
    /// trailers of `document`, the document write the checks judged.
    #[allow(clippy::too_many_arguments)]
    async fn squash_commit(
        &self,
        change_id: &str,
        meta: &ChangeMeta,
        results: &[&CheckResult],
        tree: &str,
        evidence: &LandedEvidence,
        based_on: &str,
        identity: &Identity,
        document: Option<&crate::document_checks::DocumentWrite>,
    ) -> Result<String> {
        let words: Vec<(String, String)> = results
            .iter()
            .map(|result| (result.check.clone(), result.outcome.word().to_string()))
            .collect();
        let facts = LandingFacts {
            change_id,
            checks: &words,
            tree,
        };
        let mut message = commit_message(meta, &facts);
        // The same evidence the state transaction records; the caller's text never carries
        // approval trailers (`commit_message` dropped every `Bongos-` line).
        message.push_str(&trailer_text(evidence));
        // Only the move's coordinator makes a change of a move; the caller's text never carries
        // these (`landing_meta` stripped it).
        for trailer in self.read_state(|read| crate::moves::trailers(read, change_id))? {
            message.push_str(&trailer);
            message.push('\n');
        }
        // Only the engine records a document write; the caller's text never carries these
        // either. They are the record the checks judged, never one read again.
        for trailer in document.map(|write| write.trailers()).unwrap_or_default() {
            message.push_str(&trailer);
            message.push('\n');
        }
        Ok(self
            .git
            .commit_tree(
                &self.location.repository,
                tree,
                &[based_on],
                &message,
                identity,
            )
            .await?)
    }

    /// The subject of the commit of what a working copy holds uncommitted when its author wrote
    /// none: generated from what it does to the verified definitions.
    fn working_copy_subject(&self, path: &Path, name: &str) -> String {
        let master = self
            .writer_or_error()
            .map(|writer| writer.definitions())
            .unwrap_or_default();
        match DefinitionTree::parse_dir(&path.join(DEFINITIONS_DIR)) {
            Ok(tree) => summarize(&master, &tree).generated_subject(),
            Err(_) => format!("Change {name}"),
        }
    }

    /// Waits while `change_id` is a move's source removal whose target has not landed; `None`
    /// to go on. The wait is for the source's own signal, which the coordinator notifies once
    /// the target landed or failed, and is taken before the gate is read.
    async fn wait_for_move_gate(&self, change_id: &str) -> Result<Option<LandingResult>> {
        let mut told = false;
        loop {
            let wake = self.engine.signal.listen();
            if self.is_abandoned(change_id)? {
                return Ok(Some(LandingResult::Abandoned));
            }
            match self.read_state(|read| crate::moves::gate(read, change_id))? {
                crate::moves::Gate::Go => return Ok(None),
                crate::moves::Gate::Refuse(reason) => {
                    return Ok(Some(LandingResult::Refused {
                        reasons: vec![reason],
                    }));
                }
                crate::moves::Gate::Wait(reason) => {
                    if !told {
                        self.engine.emit(
                            change_id,
                            LandingEvent::Waiting {
                                reason: LandingWait::relayed(reason),
                                approvals: 0,
                            },
                        );
                        told = true;
                    }
                    wake.await.ok();
                }
            }
        }
    }

    /// Refuses or waits while master is not where the verified commit says. `None` to go on.
    async fn master_gate(&self, change_id: &str, waits: bool) -> Result<Option<LandingResult>> {
        let mut told = false;
        loop {
            let wake = self.engine.signal.listen();
            if self.is_abandoned(change_id)? {
                return Ok(Some(LandingResult::Abandoned));
            }
            match self.check_master().await? {
                MasterStatus::Clean | MasterStatus::InFlight => return Ok(None),
                MasterStatus::Split(_) if waits => {
                    if !told {
                        self.engine.emit(
                            change_id,
                            LandingEvent::Waiting {
                                reason: LandingWait::MasterSplit,
                                approvals: 0,
                            },
                        );
                        told = true;
                    }
                    wake.await.ok();
                }
                status => {
                    return Ok(Some(LandingResult::Refused {
                        reasons: vec![status.refusal()],
                    }));
                }
            }
        }
    }

    fn is_abandoned(&self, change_id: &str) -> Result<bool> {
        Ok(self
            .change(change_id)?
            .is_some_and(|row| row.state == ChangeState::Abandoned))
    }

    /// Step 5: waits for the head of the queue and the landing lock. `Err` ends the landing.
    async fn enter_queue(
        &self,
        writer: &Arc<StateWriter>,
        change_id: &str,
        waits: bool,
    ) -> Result<Result<QueueSlot, LandingResult>> {
        writer.transact(|tx| tx.queue_push(change_id))?;
        let mut shown: Option<Option<usize>> = None;
        loop {
            let wake = self.engine.signal.listen();
            if self.split_master()?.is_some() {
                if waits {
                    if shown != Some(None) {
                        self.engine.emit(
                            change_id,
                            LandingEvent::Waiting {
                                reason: LandingWait::MasterSplit,
                                approvals: 0,
                            },
                        );
                        shown = Some(None);
                    }
                    wake.await.ok();
                    continue;
                }
                writer.transact(|tx| tx.queue_remove(change_id))?;
                return Ok(Err(LandingResult::Refused {
                    reasons: vec![MASTER_IS_SPLIT.to_string()],
                }));
            }
            let queue = writer.read(|read| read.landing_queue())?;
            let Some(position) = queue.iter().position(|id| id == change_id) else {
                // Abandoned while it waited, which took it out of the queue.
                if self.is_abandoned(change_id)? {
                    return Ok(Err(LandingResult::Abandoned));
                }
                writer.transact(|tx| tx.queue_push(change_id))?;
                continue;
            };
            if position == 0 {
                let mut holder = self.engine.holder.lock();
                if holder.is_none() {
                    let path = self.location.state.join(LANDING_LOCK_FILE);
                    match LandingLock::try_take(&path) {
                        Ok(lock) => {
                            *holder = Some(Holder::new(change_id, lock));
                            drop(holder);
                            return Ok(Ok(QueueSlot::new(
                                self.engine.clone(),
                                writer.clone(),
                                change_id,
                            )));
                        }
                        Err(refused) => {
                            drop(holder);
                            writer.transact(|tx| tx.queue_remove(change_id))?;
                            return match refused {
                                LockRefused::HeldBy(pid) => Ok(Err(LandingResult::NoVerdict {
                                    reason: format!(
                                        "another process holds the landing lock ({})",
                                        pid.map_or("pid unknown".to_string(), |pid| format!(
                                            "pid {pid}"
                                        ))
                                    ),
                                })),
                                LockRefused::Failed(error) => Err(error),
                            };
                        }
                    }
                }
            }
            if shown != Some(Some(position)) {
                self.engine
                    .emit(change_id, LandingEvent::Queued { position });
                shown = Some(Some(position));
            }
            wake.await.ok();
        }
    }

    /// The problems the schema check finds in the tree `treeish`.
    pub(crate) async fn schema_problems_at(&self, treeish: &str) -> Result<Vec<Problem>> {
        let rules = self.landing_rules().rules;
        let folders: Vec<String> = rules.folder_names().map(str::to_string).collect();
        let tree = tree_facts(&self.git, &self.location.repository, treeish, &folders).await?;
        Ok(schema_check(&tree, &rules))
    }

    /// Makes the hooks see the definitions of `commit` as the old ones.
    pub(crate) async fn ensure_definitions(
        &self,
        writer: &StateWriter,
        commit: &str,
    ) -> Result<()> {
        if writer.definitions_commit().as_deref() == Some(commit) {
            return Ok(());
        }
        let definitions = load_definition_tree(
            &self.git,
            &self.location.repository,
            &TreeRef::Commit(CommitId(commit.to_string())),
        )
        .await?;
        writer.set_definitions_at(commit, Arc::new(definitions));
        Ok(())
    }

    /// The approval evidence a landing approved as `approval` records, with the trusted approvers
    /// as they are now (empty fingerprint and root when there are none).
    fn landing_evidence(&self, approval: Option<LandedApproval>) -> LandedEvidence {
        let trusted = self.approval_verifiers();
        LandedEvidence {
            approval,
            approvers_fingerprint: trusted
                .as_ref()
                .map(|trusted| trusted.fingerprint())
                .unwrap_or_default(),
            root_key_id: trusted
                .and_then(|trusted| trusted.root_key_id())
                .unwrap_or_default(),
        }
    }

    /// Steps 8 and 9: state first, then the ref. The landing record carries `evidence`, in the
    /// same transaction, so it lands or rolls back with the landing. The first landing that
    /// records evidence against trusted approvers with a root, sets when evidence started and pins that root; nothing changes either afterwards.
    /// `None` when a grant approved it and the transaction finds that grant revoked: nothing
    /// changed, and approval is to be judged again.
    #[allow(clippy::too_many_arguments)]
    async fn finish_landing(
        &self,
        writer: &Arc<StateWriter>,
        slot: LandingHold,
        row: &mut ChangeRow,
        meta: &ChangeMeta,
        (old, new): (&str, &str),
        approval: String,
        evidence: &LandedEvidence,
        squash: bool,
        now: DateTime<Utc>,
    ) -> Result<Option<LandingResult>> {
        let evidence_text = trailer_text(evidence);
        let grant_id = match &evidence.approval {
            Some(LandedApproval::Grant { grant, .. }) => Some(
                SignedGrant::from_line(grant)
                    .map_err(|error| anyhow!("the approving grant does not read: {error}"))?
                    .grant
                    .grant_id,
            ),
            _ => None,
        };
        let change_id = row.change_id.clone();
        let repository = self.location.repository.clone();
        let definitions = Arc::new(
            load_definition_tree(
                &self.git,
                &repository,
                &TreeRef::Commit(CommitId(new.to_string())),
            )
            .await?,
        );
        self.ensure_definitions(writer, old).await?;
        let staged = writer
            .read(|read| read.staged(&change_id))?
            .unwrap_or_default();
        let mut moves = staged_file_ops(&staged);
        moves.extend(writer.read(|read| crate::moves::landing_files(read, &change_id))?);
        if let Err(error) = moves
            .iter()
            .try_for_each(|op| check_file_op(&self.location.files, op))
        {
            return Ok(Some(LandingResult::Refused {
                reasons: vec![format!("{error:#}")],
            }));
        }
        let in_flight = InFlight {
            change_id: change_id.clone(),
            commit: new.to_string(),
            old: old.to_string(),
        };
        let in_flight_text =
            toml::to_string(&in_flight).context("serializing the landing in flight")?;
        let mut landed = row.clone();
        landed.state = ChangeState::Landed;
        landed.commit = Some(new.to_string());
        landed.updated = now;
        self.probe(ProbePoint::BeforeStateTransaction, &change_id)
            .await;
        let transaction = writer.transact_with(&meta.author, &staged, |tx| {
            // Read again inside the transaction: an abandon that committed first wins.
            let current = tx.change(&change_id)?;
            if current.as_ref().map(|row| row.state) != Some(ChangeState::Requested) {
                return Ok(Some(Some(match current {
                    Some(ChangeRow {
                        state: ChangeState::Landed,
                        commit,
                        ..
                    }) => LandingResult::Landed {
                        commit: commit.unwrap_or_default(),
                    },
                    Some(ChangeRow {
                        state: ChangeState::Open,
                        ..
                    }) => LandingResult::NotRequested,
                    _ => LandingResult::Abandoned,
                })));
            }
            // A revocation that committed after the grant was judged wins too.
            if let Some(grant_id) = &grant_id
                && crate::grants::grant_withdrawn(tx, grant_id)?
            {
                return Ok(Some(None));
            }
            record_landed(
                tx,
                &Landed {
                    change_id: &change_id,
                    staged: &staged,
                    moves: &moves,
                    commit: new,
                    old,
                    subject: strip_trailers(&meta.subject),
                    author: &meta.author,
                    approval: &approval,
                    evidence: &evidence_text,
                    root_key_id: &evidence.root_key_id,
                    squash,
                    now,
                },
            )?;
            tx.set_verified_commit(new, definitions.clone())?;
            tx.set_change(&landed)?;
            tx.set_meta(LANDING_IN_FLIGHT_KEY, &in_flight_text)?;
            Ok(None)
        });
        match transaction {
            Ok(None) => {}
            Ok(Some(ended)) => return Ok(ended),
            Err(error) => {
                // Rolled back: `main` never moved and the verified commit is still `old`.
                return Ok(Some(LandingResult::NoVerdict {
                    reason: format!("{error:#}"),
                }));
            }
        }
        *row = landed;
        self.engine
            .emit_repo(crate::RepoEvent::VerifiedCommitChanged {
                commit: new.to_string(),
            });
        if self
            .probe(ProbePoint::AfterStateTransaction, &change_id)
            .await
        {
            slot.keep();
            bail!(SIMULATED_CRASH);
        }
        // The files follow the state, before the ref; a crash before this moves them in the
        // recovery, and those that fail stay recorded for it.
        if let Err(error) = self.run_landing_file_ops(writer) {
            log::error!("{change_id} landed, but {error:#}");
        }
        self.probe(ProbePoint::BeforeRefMove, &change_id).await;
        // From here the state says landed, so nothing returns an error: what fails is logged
        // and left to the recovery at the next open.
        match self.move_main(&repository, new, old).await {
            RefMove::Moved => {}
            RefMove::Split { main, error } => {
                log::error!("master was changed outside bongos while {change_id} landed: {error}");
                // The lock stays held until a person resolves the split.
                slot.keep();
                if let Err(error) = self.record_split(writer, &change_id, &main, new, old).await {
                    log::error!("recording the split master: {error:#}");
                }
                self.remove_working_copy(row).await;
                return Ok(Some(LandingResult::Landed {
                    commit: new.to_string(),
                }));
            }
            RefMove::Unknown(error) => {
                // The marker of the landing in flight stays and the lock is released: the
                // next `check_master` (the ref watch, or the next landing's step 6) finishes
                // the move, and nothing lands on top before it did.
                log::error!("moving master to {new} for {change_id}: {error}");
                drop(slot);
                return Ok(Some(LandingResult::Landed {
                    commit: new.to_string(),
                }));
            }
        }
        if self.probe(ProbePoint::AfterRefMove, &change_id).await {
            slot.keep();
            bail!(SIMULATED_CRASH);
        }
        if let Err(error) = self.finish_checkout(writer, &in_flight).await {
            log::error!("finishing the checkout after {change_id} landed: {error:#}");
        }
        // On a remote main the remote already holds the commit: only the queue's landings push.
        let pushes_main = slot.pushes_main();
        drop(slot);
        self.remove_working_copy(row).await;
        if pushes_main {
            self.push_main().await;
        }
        Ok(Some(LandingResult::Landed {
            commit: new.to_string(),
        }))
    }

    /// Makes the file ops recorded for the landings (under [`LANDING_FILE_MOVES_KEY`]), and
    /// clears the record of those made. Those that fail stay recorded, for the recovery at the
    /// next open to try again, and the error names them.
    pub(crate) fn run_landing_file_ops(&self, writer: &StateWriter) -> Result<()> {
        let Some(text) = writer.read(|read| read.meta(LANDING_FILE_MOVES_KEY))? else {
            return Ok(());
        };
        let recorded: LandingFiles =
            toml::from_str(&text).context("reading the file moves of a landing")?;
        let failed = run_file_ops(&self.location.files, &recorded.ops);
        let kept = LandingFiles {
            ops: failed.iter().map(|(op, _)| op.clone()).collect(),
        };
        let kept_text = toml::to_string(&kept).context("serializing the file moves kept")?;
        writer.transact(|tx| {
            // Only while the record is the one read: a landing that recorded more meanwhile
            // keeps its own.
            if tx.meta(LANDING_FILE_MOVES_KEY)?.as_deref() == Some(text.as_str()) {
                if kept.ops.is_empty() {
                    tx.delete_meta(LANDING_FILE_MOVES_KEY)?;
                } else {
                    tx.set_meta(LANDING_FILE_MOVES_KEY, &kept_text)?;
                }
            }
            Ok(())
        })?;
        if !failed.is_empty() {
            let reasons: Vec<String> = failed.into_iter().map(|(_, error)| error).collect();
            bail!(
                "its files could not be moved, and the recovery tries again: {}",
                reasons.join("; ")
            );
        }
        Ok(())
    }

    /// Moves `main` from `old` to `new` by compare-and-swap. A failure while `main` still is
    /// `old` (a lock file another git holds for a moment) is tried again after a pause.
    pub(crate) async fn move_main(&self, repository: &Path, new: &str, old: &str) -> RefMove {
        let mut last = String::new();
        let pauses = std::iter::once(None).chain(REF_MOVE_BACKOFF.into_iter().map(Some));
        for pause in pauses {
            if let Some(pause) = pause {
                backoff(pause).await;
            }
            let error = match self
                .git
                .update_ref_cas(repository, MAIN_REF, new, old)
                .await
            {
                Ok(()) => return RefMove::Moved,
                Err(error) => error.to_string(),
            };
            match self.git.rev_parse(repository, MAIN_BRANCH).await {
                Ok(main) if main == new => return RefMove::Moved,
                Ok(main) if main == old => last = error,
                Ok(main) => return RefMove::Split { main, error },
                Err(read) => last = format!("{error}; reading main: {read}"),
            }
        }
        RefMove::Unknown(last)
    }

    /// After the ref moved: the checkout follows, its files are read-only again, and the
    /// marker of the landing in flight (and of a split master) is cleared, only while it still
    /// is `in_flight`: a later landing's marker is never cleared by an earlier one's completion.
    /// The marker is cleared even when the checkout could not be updated: `main` moved. When
    /// clearing it fails, the next `check_master` clears it.
    pub(crate) async fn finish_checkout(
        &self,
        writer: &StateWriter,
        in_flight: &InFlight,
    ) -> Result<()> {
        if let Err(error) = self.git.update_checkout(&self.location.repository).await {
            log::error!("updating the checkout of master: {error}");
        } else if let Err(error) = self.protect_master_files() {
            log::error!("making master read-only: {error}");
        }
        writer.transact(|tx| {
            let current = tx
                .meta(LANDING_IN_FLIGHT_KEY)?
                .and_then(|text| toml::from_str::<InFlight>(&text).ok());
            if current.as_ref() == Some(in_flight) {
                tx.delete_meta(LANDING_IN_FLIGHT_KEY)?;
                tx.delete_meta(crate::master::MASTER_SPLIT_KEY)?;
            }
            Ok(())
        })
    }

    /// Removes a landed change's worktree and branch unless the keep setting is on, or the
    /// person typed into it while it landed (what they typed did not land and is kept).
    pub(crate) async fn remove_working_copy(&self, row: &ChangeRow) {
        if self.land_options().keep_landed {
            return;
        }
        let repository = &self.location.repository;
        let path = self.working_copy_path(&row.name);
        if path.is_dir() && !self.git.is_clean(&path).await.unwrap_or(false) {
            log::info!(
                "keeping the landed working copy {}: it has edits that did not land",
                row.name
            );
            return;
        }
        if let Err(error) = self.git.worktree_remove(repository, &path).await {
            log::error!("removing the landed working copy {}: {error}", row.name);
        }
        if self.git.branch_exists(repository, &row.branch).await
            && let Err(error) = self.git.branch_delete(repository, &row.branch).await
        {
            log::error!("deleting the landed branch {}: {error}", row.branch);
        }
    }
}
