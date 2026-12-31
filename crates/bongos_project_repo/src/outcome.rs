//! The typed outcomes of a landing that does not land: why it waits, why it is refused, why a
//! check failed, and how it ended. Each type has one variant for each text a landing builds
//! today, and its `Display` is that text byte for byte. `Debug` writes the quoted text, so a
//! `NoVerdict { reason }` or `Refused { reasons }` that holds one prints as it always did.
//!
//! The landing builds these where it decides an outcome; the decoders turn the text of a stored
//! result or an event back into a variant.

use std::fmt;

use crate::amending::KEEPS_AMENDING;
use crate::approval::{APPROVAL_WAIT, LANDING_ENDED_IN_THE_HOST, LANDING_GOES_ON};
use crate::landing::{
    LANDED_ON_REMOTE, LANDING_ABANDONED, LANDING_LOCK_HELD_BY, LandingEvent, MAIN_DIVERGED,
    MASTER_IS_SPLIT, SENT_AS_PULL_REQUEST, UNSAVED_EDITS, WAITING_MASTER_SPLIT,
};
use crate::master::{UNAPPROVED_OUTSIDE_CHANGE, UNCONFIRMED_AUTHORITY_CHANGE};

/// How a landing's refusal begins when master moved under it; the commit follows.
pub const MASTER_MOVED_PREFIX: &str = "master moved to ";
/// How that refusal ends.
const MASTER_MOVED_SUFFIX: &str = " during the landing; land again";
/// How a waiting reason ends when it waits for a person's approval.
const APPROVAL_WAIT_SUFFIX: &str = "; run project: approve";
/// The reason a landing of a change that was never asked to land ends with.
const NOT_REQUESTED: &str = "the change was not asked to land";
/// How the reason of a landing that failed with an error begins.
const LANDING_FAILED_PREFIX: &str = "the landing failed: ";

/// Why a landing waits, or ended with no verdict: the text of a `NoVerdict` result or of a
/// `Waiting` event.
#[derive(Clone, PartialEq, Eq)]
pub enum LandingWait {
    /// A second `land` or `check` of a change waits while the first still runs.
    AlreadyLanding,
    /// The working copy of the change is not checked out and could not be.
    NotCheckedOut { name: String },
    /// `UNSAVED_EDITS`.
    UnsavedEdits,
    /// `waiting for approval: {pending}; run project: approve`; `pending` is what the approval
    /// still needs, the reasons joined with `; `.
    Approval { pending: String },
    /// `WAITING_MASTER_SPLIT`.
    MasterSplit,
    /// `waiting: move {move_id} lands in {target} first`.
    MoveWaits { move_id: String, target: String },
    /// The landing waited longer than the queue limit.
    QueueLimit { seconds: u64 },
    /// `LANDING_LOCK_HELD_BY {engine}`.
    LockHeldBy { engine: String },
    /// The landing lock of the remote could not be taken.
    LockNotTaken { error: String },
    /// Another process of this machine holds the landing lock.
    ProcessHoldsLock { pid: Option<u32> },
    /// The remote main could not be fetched.
    FetchFailed { error: String },
    /// `UNCONFIRMED_AUTHORITY_CHANGE {commit}; land again once the handoff is confirmed`.
    UnconfirmedAuthority { commit: String },
    /// The adoption of the remote main was deferred.
    AdoptionDeferred { main: String, reason: String },
    /// The adoption of the remote main failed.
    AdoptionFailed { error: String },
    /// This machine's main stayed short of the remote main after the adoption.
    ShortOfRemote { local: String, remote: String },
    /// The remote main kept moving until the retries ran out.
    RemoteKeptMoving { tries: u32 },
    /// The remote main could not be written.
    RemoteWriteFailed { error: String },
    /// `LANDED_ON_REMOTE {commit}`, and this machine's main followed it but the landing is not
    /// recorded here.
    LandedNotRecorded { commit: String, why: String },
    /// `LANDED_ON_REMOTE {commit}`, and this machine's main did not follow.
    LandedNotFollowed { commit: String, why: String },
    /// A pull request needs a subject.
    PullRequestNeedsSubject,
    /// The branch of the request could not be read on the remote.
    BranchUnreadable { branch: String, error: String },
    /// The branch of the request holds commits the change does not contain.
    BranchDiverged { branch: String },
    /// The branch of the request could not be pushed.
    BranchPushFailed { branch: String, error: String },
    /// `SENT_AS_PULL_REQUEST #{number}`.
    SentAsPullRequest { number: u64 },
    /// The pull request could not be sent.
    PullRequestFailed { error: String },
    /// A transaction of the landing rolled back with `error`.
    RolledBack { error: String },
    /// A check ended with no verdict: `{check}: {reason}`.
    Check { check: String, reason: String },
    /// `{check}: KEEPS_AMENDING`.
    KeepsAmending { check: String },
    /// The amending checks keep amending each other.
    AmendingLoop,
    /// The branch has commits on top of its amendments and no working copy.
    AmendedNoWorkingCopy { branch: String },
    /// `LANDING_GOES_ON`: a window approved a landing that the host runs.
    LandingGoesOn,
    /// `LANDING_ENDED_IN_THE_HOST`.
    EndedInTheHost,
    /// The landing is still under way, with no result to read yet.
    StillUnderWay,
    /// The change is no longer landing.
    NoLongerLanding,
    /// Text that came from elsewhere (a peer, a stored event) and is shown as it came.
    Relayed { text: String },
}

impl LandingWait {
    /// The variant a text a landing wrote back stands for: what the approval wait wrote,
    /// `UNSAVED_EDITS`, and otherwise the text as it came.
    // string-errors-check: decoder (D4)
    pub fn relayed(text: String) -> LandingWait {
        if text == UNSAVED_EDITS {
            return LandingWait::UnsavedEdits;
        }
        let pending = text
            .strip_prefix(APPROVAL_WAIT)
            .and_then(|rest| rest.strip_prefix(": "))
            .and_then(|rest| rest.strip_suffix(APPROVAL_WAIT_SUFFIX));
        match pending {
            Some(pending) => LandingWait::Approval {
                pending: pending.to_string(),
            },
            None => LandingWait::Relayed { text },
        }
    }
}

impl fmt::Display for LandingWait {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LandingWait::AlreadyLanding => {
                f.write_str("the change is already being landed or checked")
            }
            LandingWait::NotCheckedOut { name } => {
                write!(f, "the working copy {name} is not checked out")
            }
            LandingWait::UnsavedEdits => f.write_str(UNSAVED_EDITS),
            LandingWait::Approval { pending } => {
                write!(f, "{APPROVAL_WAIT}: {pending}{APPROVAL_WAIT_SUFFIX}")
            }
            LandingWait::MasterSplit => f.write_str(WAITING_MASTER_SPLIT),
            LandingWait::MoveWaits { move_id, target } => {
                write!(f, "waiting: move {move_id} lands in {target} first")
            }
            LandingWait::QueueLimit { seconds } => write!(
                f,
                "the landing took longer than the queue limit of {seconds} seconds; land again"
            ),
            LandingWait::LockHeldBy { engine } => write!(f, "{LANDING_LOCK_HELD_BY} {engine}"),
            LandingWait::LockNotTaken { error } => {
                write!(
                    f,
                    "the landing lock could not be taken: {error}; land again"
                )
            }
            LandingWait::ProcessHoldsLock { pid } => write!(
                f,
                "another process holds the landing lock ({})",
                pid.map_or("pid unknown".to_string(), |pid| format!("pid {pid}"))
            ),
            LandingWait::FetchFailed { error } => {
                write!(
                    f,
                    "the remote main could not be fetched: {error}; land again"
                )
            }
            LandingWait::UnconfirmedAuthority { commit } => write!(
                f,
                "{UNCONFIRMED_AUTHORITY_CHANGE} {commit}; land again once the handoff is confirmed"
            ),
            LandingWait::AdoptionDeferred { main, reason } => write!(
                f,
                "the remote main {main} could not be adopted now ({reason}); land again"
            ),
            LandingWait::AdoptionFailed { error } => {
                write!(
                    f,
                    "the remote main could not be adopted: {error}; land again"
                )
            }
            LandingWait::ShortOfRemote { local, remote } => write!(
                f,
                "this machine's main is {local}, short of the remote main {remote} after \
                 adopting it; land again"
            ),
            LandingWait::RemoteKeptMoving { tries } => write!(
                f,
                "the remote main kept moving; gave up after {tries} tries; land again"
            ),
            LandingWait::RemoteWriteFailed { error } => {
                write!(
                    f,
                    "the remote main could not be written: {error}; land again"
                )
            }
            LandingWait::LandedNotRecorded { commit, why } => write!(
                f,
                "{LANDED_ON_REMOTE} {commit}; this machine's main followed it, but the landing \
                 is not recorded here ({why})"
            ),
            LandingWait::LandedNotFollowed { commit, why } => write!(
                f,
                "{LANDED_ON_REMOTE} {commit}; this machine's main did not follow ({why})"
            ),
            LandingWait::PullRequestNeedsSubject => {
                f.write_str("a pull request needs a subject; give the change one and land again")
            }
            LandingWait::BranchUnreadable { branch, error } => write!(
                f,
                "the branch {branch} could not be read on the remote: {error}; land again"
            ),
            LandingWait::BranchDiverged { branch } => write!(
                f,
                "the branch {branch} on the remote holds commits this change does not contain; \
                 rebase the change onto it or remove the branch, then land again"
            ),
            LandingWait::BranchPushFailed { branch, error } => write!(
                f,
                "the branch {branch} could not be pushed: {error}; land again"
            ),
            LandingWait::SentAsPullRequest { number } => {
                write!(f, "{SENT_AS_PULL_REQUEST} #{number}")
            }
            LandingWait::PullRequestFailed { error } => {
                write!(f, "the pull request could not be sent: {error}; land again")
            }
            LandingWait::RolledBack { error } => f.write_str(error),
            LandingWait::Check { check, reason } => write!(f, "{check}: {reason}"),
            LandingWait::KeepsAmending { check } => write!(f, "{check}: {KEEPS_AMENDING}"),
            LandingWait::AmendingLoop => {
                f.write_str("the amending checks keep amending each other")
            }
            LandingWait::AmendedNoWorkingCopy { branch } => write!(
                f,
                "{branch} has commits on top of its amendments and no working copy"
            ),
            LandingWait::LandingGoesOn => f.write_str(LANDING_GOES_ON),
            LandingWait::EndedInTheHost => f.write_str(LANDING_ENDED_IN_THE_HOST),
            LandingWait::StillUnderWay => f.write_str("the landing is still under way"),
            LandingWait::NoLongerLanding => f.write_str("the change is no longer landing"),
            LandingWait::Relayed { text } => f.write_str(text),
        }
    }
}

impl fmt::Debug for LandingWait {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.to_string())
    }
}

/// Why a landing is refused: the text of one of the `reasons` of a `Refused` result or event.
#[derive(Clone, PartialEq, Eq)]
pub enum LandingRefusal {
    /// `master moved to {commit} during the landing; land again`.
    MasterMoved { commit: String },
    /// `MAIN_DIVERGED`, the remote main does not hold this machine's main.
    MainDiverged { local: String, remote: String },
    /// `MAIN_DIVERGED`, the remote main was rewritten under this machine's verified commit.
    MainRewritten { verified: String, main: String },
    /// `MASTER_IS_SPLIT`.
    MasterSplit,
    /// Master is clean, so there is nothing to refuse for.
    MasterClean,
    /// A landing is still in flight.
    LandingInFlight,
    /// `UNAPPROVED_OUTSIDE_CHANGE`.
    UnapprovedOutsideChange,
    /// Master was rewritten outside bongos.
    MasterRewritten { verified: String },
    /// A move did not land in its target; `problem` is what went wrong, when known.
    MoveDidNotLand {
        move_id: String,
        target: String,
        problem: Option<String>,
    },
    /// A file operation of the change was refused with `error`.
    FileOperation { error: String },
    /// A check failed: `{check}: {message}`.
    Check {
        check: String,
        message: String,
        failure: CheckFailure,
    },
    /// A document write needs the engine to merge, and the project lands by pull request.
    DocumentByPullRequest,
    /// A document write needs a squashed commit, and the project lands without squashing.
    DocumentUnsquashed,
    /// A record append needs the engine to merge, and the project lands by pull request.
    RecordByPullRequest,
    /// A record append needs one squashed commit, and the project lands without squashing.
    RecordUnsquashed,
    /// Text that came from elsewhere and is shown as it came.
    Relayed { text: String },
}

impl LandingRefusal {
    /// The variant a refusal text stands for: a master that moved, a split master, a check's
    /// `{check}: {message}`, and otherwise the text as it came.
    // string-errors-check: decoder (D4)
    pub fn relayed(text: String) -> LandingRefusal {
        if text == MASTER_IS_SPLIT {
            return LandingRefusal::MasterSplit;
        }
        let moved = text
            .strip_prefix(MASTER_MOVED_PREFIX)
            .and_then(|rest| rest.strip_suffix(MASTER_MOVED_SUFFIX));
        if let Some(commit) = moved {
            return LandingRefusal::MasterMoved {
                commit: commit.to_string(),
            };
        }
        if let Some((check, message)) = text.split_once(": ")
            && !check.is_empty()
            && !check.contains(char::is_whitespace)
        {
            return LandingRefusal::Check {
                check: check.to_string(),
                message: message.to_string(),
                failure: CheckFailure::classify(check, message),
            };
        }
        LandingRefusal::Relayed { text }
    }
}

impl fmt::Display for LandingRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LandingRefusal::MasterMoved { commit } => {
                write!(f, "{MASTER_MOVED_PREFIX}{commit}{MASTER_MOVED_SUFFIX}")
            }
            LandingRefusal::MainDiverged { local, remote } => write!(
                f,
                "{MAIN_DIVERGED} (this machine's main is {local}, the remote main is {remote}); \
                 bring the two together, then land again"
            ),
            LandingRefusal::MainRewritten { verified, main } => write!(
                f,
                "{MAIN_DIVERGED} (this machine's verified commit is {verified}, the main is \
                 {main}); bring the two together, then land again"
            ),
            LandingRefusal::MasterSplit => f.write_str(MASTER_IS_SPLIT),
            LandingRefusal::MasterClean => f.write_str("master is clean"),
            LandingRefusal::LandingInFlight => {
                f.write_str("a landing is still in flight; land again in a moment")
            }
            LandingRefusal::UnapprovedOutsideChange => f.write_str(UNAPPROVED_OUTSIDE_CHANGE),
            LandingRefusal::MasterRewritten { verified } => write!(
                f,
                "master was rewritten outside bongos; reset it to {verified} or run project: add \
                 existing"
            ),
            LandingRefusal::MoveDidNotLand {
                move_id,
                target,
                problem,
            } => {
                write!(f, "move {move_id} did not land in {target}")?;
                match problem {
                    Some(problem) => write!(f, ": {problem}"),
                    None => Ok(()),
                }
            }
            LandingRefusal::FileOperation { error } => f.write_str(error),
            LandingRefusal::Check { check, message, .. } => write!(f, "{check}: {message}"),
            LandingRefusal::DocumentByPullRequest => f.write_str(
                "a document write lands only where the landing engine merges it itself, and this \
                 project lands by pull request",
            ),
            LandingRefusal::DocumentUnsquashed => f.write_str(
                "a document write lands only as a squashed commit, which carries its trailers, \
                 and this project lands without squashing",
            ),
            LandingRefusal::RecordByPullRequest => f.write_str(
                "a record append lands only where the landing engine merges it itself, and this \
                 project lands by pull request",
            ),
            LandingRefusal::RecordUnsquashed => f.write_str(
                "a record append lands only as one squashed commit, the one its checks judged, \
                 and this project lands without squashing",
            ),
            LandingRefusal::Relayed { text } => f.write_str(text),
        }
    }
}

impl fmt::Debug for LandingRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.to_string())
    }
}

/// What kind of failure a check reported. The check's message stays the text; this is the
/// part a caller acts on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckFailure {
    /// `record-unchanged`: the log changed on main since the append read it.
    RecordChanged,
    /// `document-unchanged`: a document changed on main since the run read it.
    DocumentChanged,
    /// `record-confined`: the append would create a log past the limit.
    TooManyLogs,
    /// Any other failure.
    Other,
}

impl fmt::Display for CheckFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CheckFailure::RecordChanged => f.write_str(crate::record_checks::RECORD_CHANGED),
            CheckFailure::DocumentChanged => f.write_str(crate::document_checks::DOCUMENT_CHANGED),
            CheckFailure::TooManyLogs => f.write_str("too many logs"),
            CheckFailure::Other => f.write_str("other"),
        }
    }
}

/// How a landing ended without landing, conflicting or being checked: the typed reason of an
/// `Ended` or `Refused` event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LandingEnd {
    /// The landing failed with an error; `error` is its `{error:#}` text.
    Failed { error: String },
    /// Neither landed nor refused.
    NoVerdict(LandingWait),
    /// The change was abandoned.
    Abandoned,
    /// The change was not asked to land.
    NotRequested,
    /// The landing was refused.
    Refused(Vec<LandingRefusal>),
}

impl LandingEnd {
    /// The end an event reports: `None` for an event of a landing that goes on.
    // string-errors-check: decoder (D4)
    pub fn of_event(event: &LandingEvent) -> Option<LandingEnd> {
        match event {
            LandingEvent::Ended { reason } => Some(match reason.as_str() {
                LANDING_ABANDONED => LandingEnd::Abandoned,
                NOT_REQUESTED => LandingEnd::NotRequested,
                _ => match reason.strip_prefix(LANDING_FAILED_PREFIX) {
                    Some(error) => LandingEnd::Failed {
                        error: error.to_string(),
                    },
                    None => LandingEnd::NoVerdict(LandingWait::relayed(reason.clone())),
                },
            }),
            LandingEvent::Refused { reasons } => Some(LandingEnd::Refused(
                reasons
                    .iter()
                    .map(|reason| LandingRefusal::relayed(reason.clone()))
                    .collect(),
            )),
            _ => None,
        }
    }
}

impl fmt::Display for LandingEnd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LandingEnd::Failed { error } => write!(f, "{LANDING_FAILED_PREFIX}{error}"),
            LandingEnd::NoVerdict(wait) => write!(f, "{wait}"),
            LandingEnd::Abandoned => f.write_str(LANDING_ABANDONED),
            LandingEnd::NotRequested => f.write_str(NOT_REQUESTED),
            LandingEnd::Refused(reasons) => {
                for (at, reason) in reasons.iter().enumerate() {
                    if at > 0 {
                        f.write_str("; ")?;
                    }
                    write!(f, "{reason}")?;
                }
                Ok(())
            }
        }
    }
}
