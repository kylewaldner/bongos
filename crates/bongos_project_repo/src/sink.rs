//! The seam every state write of a project goes through, so nothing assumes this process is the
//! project's writer.

use std::sync::Arc;

use anyhow::{Result, anyhow};
use bongos_project_repo_model::Author;
use bongos_project_repo_model::checks::ApprovalBasis;
use gpui::{BackgroundExecutor, Task};
use serde::{Deserialize, Serialize};

use crate::backup::{BackupStatus, SnapshotOutcome, SnapshotReason};
use crate::history::{HistoryEntry, HistoryFilter};
use crate::landing::LandRequest;
use crate::quick_edit::QuickEdit;
use crate::restore::{RestoreCandidates, RestoreOutcome, RestorePreview, RestoreSource};
use crate::state::StateWriter;
use crate::state_ops::StateOp;

/// A repository call that writes state. Each variant arrives with the step that adds its
/// operation. A command carries no person's attestation (it cannot be serialized), only a
/// [`PersonClaim`], which the host trusts only from a peer it verified (`HostBoundary`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum RepoCommand {
    /// `project: land` of a change. A window sends no claim: once the host answers that the
    /// landing waits, it sends the person's signed `PersonLand` approval with
    /// [`RepoCommand::Approve`].
    Land {
        change_id: String,
        request: LandRequest,
        person: Option<PersonClaim>,
    },
    /// A person's approval of a change: `project: approve` (`PersonApprove`), or a person's
    /// `project: land` of the person's own change (`PersonLand`). `signed` is the line the
    /// window signed over the statement [`RepoCommand::ApprovalStatement`] returned; the host
    /// checks it against the statement it computes now and never signs one itself.
    Approve {
        change_id: String,
        person: PersonClaim,
        basis: ApprovalBasis,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signed: Option<String>,
    },
    /// The statement a person signs to approve `change_id` with `basis`, as the host computes
    /// it from its repository now. Changes nothing.
    ApprovalStatement {
        change_id: String,
        basis: ApprovalBasis,
    },
    /// The statement a person signs to adopt `commit`, master's tip: an outside change, or the
    /// outside commits of a split master when `split`, as the host computes it from its
    /// repository now. Changes nothing.
    AdoptStatement { commit: String, split: bool },
    /// A person's approval of the adoption of `commit` (`project: approve` of an outside change,
    /// or keeping bongos over a split master when `split`). `signed` is the line the window
    /// signed over the statement [`RepoCommand::AdoptStatement`] returned; the host checks it
    /// against the statement it computes now and never signs one itself.
    Adopt {
        commit: String,
        split: bool,
        person: PersonClaim,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signed: Option<String>,
    },
    /// A quick edit, landed at once; a person's claim stands for the `PersonEdit` approval.
    /// While signed approvals are enforced, a person's edit from a verified window is answered
    /// with [`RepoReply::NeedsApproval`] and written only by [`RepoCommand::QuickEditFinish`].
    QuickEdit {
        edit: QuickEdit,
        person: Option<PersonClaim>,
    },
    /// The person's signed approval (`signed`, a line) of the statement the host gave with
    /// `token` for a quick edit; the host then writes the edit with it, or discards the edit
    /// when the line is refused.
    QuickEditFinish { token: String, signed: String },
    /// `project: revert` of a landed change: makes a change that undoes it and lands it. The
    /// claim stands for the person's own landing only when `author` is a person. A window sends
    /// no claim and approves the revert's landing with [`RepoCommand::Approve`] once it started.
    Revert {
        change_id: String,
        author: Author,
        person: Option<PersonClaim>,
    },
    /// Abandons a change: its row is marked, its worktree and branch go, master is untouched.
    /// As in-process, abandoning needs no person.
    Abandon { change_id: String },
    /// `project: show history` through a filter.
    ShowHistory { filter: HistoryFilter },
    /// A snapshot of the state for `reason`. Only a verified window's `manual` skips the
    /// minimum gap; any other peer's waits for it like a job end.
    SnapshotNow { reason: SnapshotReason },
    /// `project: backup now`: a snapshot at once, and a push on its own task.
    BackupNow,
    /// `project: backup status`.
    BackupStatus,
    /// The states `project: restore` can start from.
    RestoreCandidates,
    /// What `project: restore` from `source` would do; changes nothing.
    RestorePreview { source: RestoreSource },
    /// `project: restore` from `source`: replaces the whole state, so only a person's claim
    /// from a verified window is taken.
    Restore {
        source: RestoreSource,
        person: PersonClaim,
    },
    /// Asks the project's running work to stop at its next job boundary, for a restore.
    StopAtJobBoundary { person: PersonClaim },
    /// A person's signed approval grant, as its line (`bag1.…`). The host takes it only once it
    /// verifies against the trusted approvers, names this project and is valid on the host's
    /// clock, and only while signed approvals are enforced.
    AddGrant { signed: String },
    /// Revokes an approval grant. Anyone may.
    RevokeGrant { grant_id: String },
}

/// A window's claim that a person at its keyboard asked for a command, by the person's name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonClaim {
    pub name: String,
}

/// The answer to a [`RepoCommand`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum RepoReply {
    Done,
    /// The statement to sign, in its signed form (`ApprovalStatement::signing_bytes`), with
    /// no approver: the window names its person.
    ApprovalStatement {
        statement: String,
    },
    /// The verified commit an adoption made: the adopted tip, or a split resolution's merge.
    Adopted {
        commit: String,
    },
    /// The landing of a verified window's `Land` waits (`reason`) and goes on in the host.
    Waiting {
        change_id: String,
        reason: String,
    },
    /// The quick edit's change, whose landing runs on.
    Started {
        change_id: String,
    },
    /// A quick edit waits for the person's signed approval of `statement` (in its signed form,
    /// naming the person), to be sent back with `token` in [`RepoCommand::QuickEditFinish`].
    /// Nothing of the edit is written until then.
    NeedsApproval {
        token: String,
        statement: String,
    },
    /// The entries of a history, newest first.
    History {
        entries: Vec<HistoryEntry>,
    },
    /// What a snapshot request did.
    Snapshot {
        outcome: SnapshotOutcome,
    },
    /// The backup status, computed by the host.
    BackupStatus {
        status: Box<BackupStatus>,
    },
    RestoreCandidates {
        candidates: RestoreCandidates,
    },
    RestorePreview {
        preview: Box<RestorePreview>,
    },
    Restore {
        outcome: RestoreOutcome,
    },
    /// What could not be asked to stop.
    Stopping {
        problems: Vec<String>,
    },
}

/// Where one open project's writes go: the writer in this process, another process's writer, or
/// nowhere.
pub trait StateSink: Send + Sync {
    /// Applies `ops` in one transaction. `origin` only labels history.
    fn apply(&self, ops: Vec<StateOp>, origin: Author) -> Task<Result<()>>;

    fn repo(&self, command: RepoCommand) -> Task<Result<RepoReply>>;
}

/// The sink of the process that holds the writer.
pub struct LocalSink {
    writer: Arc<StateWriter>,
    executor: BackgroundExecutor,
}

impl LocalSink {
    pub fn new(writer: Arc<StateWriter>, executor: BackgroundExecutor) -> Self {
        Self { writer, executor }
    }
}

impl StateSink for LocalSink {
    fn apply(&self, ops: Vec<StateOp>, origin: Author) -> Task<Result<()>> {
        let writer = self.writer.clone();
        self.executor.spawn(async move {
            let notes = writer.transact_with(&origin, &ops, |tx| tx.apply_ops(&ops))?;
            for note in notes {
                log::info!("{note}");
            }
            Ok(())
        })
    }

    fn repo(&self, command: RepoCommand) -> Task<Result<RepoReply>> {
        // A window of this process calls the repository itself, with the person's marker; a
        // command, which carries only a claim, is for the host boundary of another process.
        Task::ready(Err(anyhow!(
            "{command:?} carries no attestation here; call the repository directly"
        )))
    }
}

/// The sink of a process that found the project's writer held by another process, until writes
/// can be sent there: it refuses every write.
pub struct RefusingSink {
    pid: Option<u32>,
}

impl RefusingSink {
    /// `pid` is the process that holds the writer, `None` when it could not be read.
    pub fn new(pid: impl Into<Option<u32>>) -> Self {
        Self { pid: pid.into() }
    }

    fn refusal(&self) -> anyhow::Error {
        let pid = match self.pid {
            Some(pid) => format!("pid {pid}"),
            None => "pid unknown".to_string(),
        };
        anyhow!("this project is open in another bongos process ({pid}); work there or close it")
    }
}

impl StateSink for RefusingSink {
    fn apply(&self, _ops: Vec<StateOp>, _origin: Author) -> Task<Result<()>> {
        Task::ready(Err(self.refusal()))
    }

    fn repo(&self, _command: RepoCommand) -> Task<Result<RepoReply>> {
        Task::ready(Err(self.refusal()))
    }
}
