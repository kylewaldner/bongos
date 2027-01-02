//! Why a node or a run failed: the closed list of failure reasons and the class of each, definition
//! or task. Only definition failures are worth healing by editing the definition; a task failure is
//! the world (the machine, the network, the repository, the task's content) and is retried as is.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::record::NodeKey;

/// Who is likely to blame for a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureClass {
    /// The definition's text is the likely cause.
    Definition,
    /// The task or the world is the likely cause.
    Task,
    /// The machine or a service around it is the cause (a missing tool, a full disk, a network
    /// outage, a usage limit). Not the definition's text and not the task's content.
    Environment,
}

impl FailureClass {
    /// The word the run view shows.
    pub fn label(self) -> &'static str {
        match self {
            Self::Definition => "definition",
            Self::Task => "task",
            Self::Environment => "environment",
        }
    }
}

/// Every reason a node or run can fail. The list is closed: nothing fails without one of these.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureReason {
    NodeOutputInvalid,
    AgentExitedNonzero,
    ProgramExitedNonzero,
    OutputFileInvalid,
    ProgramResultInvalid,
    TurnCapHit,
    CostCapHit,
    TimeCapHit,
    /// A program's captured output passed its cap. Not in the product's list: the program-node
    /// design names it, and it is always a task failure.
    OutputCapHit,
    PermissionDenied,
    AgentNotInstalledOrLoggedOut,
    ProgramInterpreterMissing,
    McpServerUnavailable,
    WorktreeUnavailable,
    MergeConflict,
    NoRouteForResult,
    LoopBoundReached,
    BranchLimitExceeded,
    WaitTimedOut,
    GateCancelled,
    OutcomePromisedNotDelivered,
    InterruptedNotResumed,
    /// The run reached a failure end of its definition (the workflow itself chose to fail). Not
    /// in the product's list: the engine names it so a failed run always records why.
    FailureEndReached,
    /// A checks node gave no verdict and the definition has no route for that. The run is held
    /// on the node rather than failed, so a resume reruns just that node.
    CheckNoVerdict,
    /// A service a built-in step talks to could not be reached or refused for now (a network
    /// error, a server error, a rate limit past its wait). Retried like any task failure.
    ServiceUnavailable,
    /// A built-in step's outward post did not go through or may not have. Never retried: a post
    /// that may have been sent is not sent again.
    PostNotSent,
    /// A program start found no OS sandbox and needs a person's answer before it may run
    /// unsandboxed. Internal: the runtime turns it into a question and never records it as a try.
    SandboxRequired,
    /// A program start found no OS sandbox and was refused (by the setting, the project, the
    /// person, or because the run is unattended). Never retried.
    SandboxRefused,
    /// A node's graph edits were refused (out of scope, a cycle, a started task, a conflict or a
    /// failed check), or graph edits are off. The change was abandoned; never retried
    /// automatically, a retry step submits anew.
    GraphEditRefused,
    /// A merge in several repositories failed after merging at least one of them, and the node
    /// declares no `partial` route. What merged stays merged; a retry step merges the rest.
    PartlyMerged,
    /// The node's `needs` can never be granted: an undeclared pool, a kind clash, a request that
    /// would deadlock. Recorded like a runner's start failure.
    PoolRefused,
    /// A run's start was refused by the project profile's check of the machine.
    ProfileVerifyFailed,
    /// The account's usage limit was reached.
    UsageLimit,
    /// Free disk space is below the configured floor.
    DiskBelowFloor,
    /// A mount the run needs is missing.
    MountMissing,
    /// The network is unavailable.
    NetworkUnavailable,
    /// The shared remote of the project cannot be reached.
    RemoteUnreachable,
    /// A pool never became available within the wait's hold limit. Distinct from `PoolRefused`.
    PoolUnavailable,
    /// The node said it had done its work but the claim could not be verified.
    ClaimNotVerified,
    /// The node made no progress.
    NoProgress,
    /// The node's checks were not satisfied.
    ChecksNotSatisfied,
    /// The node ended with work unfinished.
    UnfinishedWork,
    /// A verification step failed.
    VerificationFailed,
    /// The policy hook did not run for a tool call.
    PolicyUnenforced,
    /// A reason the workflow declares in `[failure_reasons]`; the detail holds its name and the
    /// class comes from the declaration.
    ProgramDeclared,
    /// The try made no progress for longer than the stall threshold and was stopped for it. Like
    /// a cap, a stall is a task failure until every retry of the node stalled.
    Stalled,
    /// The try kept running past what it was expected to take without getting anywhere and was
    /// stopped for it. Always a task failure: unlike a stall it never becomes a definition
    /// failure by itself.
    Overrun,
    /// A node that declares `outcome_channel` ended its try without reporting an outcome.
    NoOutcomeReported,
    /// A hosted job reached the hosting provider's time limit.
    JobTimeLimit,
    /// The hosted runner went away before the job finished.
    RunnerLost,
    /// The hosting provider's rate limit refused a call.
    HostingRateLimit,
    /// A secret the job needs is not available.
    MissingSecret,
    /// The hosted repository could not be read or reached.
    RepositoryUnavailable,
    /// A push was rejected by the remote.
    PushRejected,
    /// A change touched a path the repository protects.
    ProtectedPath,
    /// A task of a branch-owning group starts from the group's branch on the remote, and the
    /// remote has no such branch.
    GroupBranchMissing,
    /// A write to a branch-owning group's branch lost more races to other writes (landings,
    /// updates, give-backs) than it tolerates; nothing was pushed by it. Retried like any task
    /// failure: the branch settles once the other writes are done.
    LandingContended,
    /// A document write was refused (a bad path, too large, a symlink, or project writes are off).
    /// The detail holds the path and the reason. Never retried automatically.
    DocumentRefused,
    /// A document write found the file changed since the run read it. The detail holds the path.
    /// Never retried automatically.
    DocumentConflict,
    /// A queue push was refused. The detail holds the queue and the reason. Never retried
    /// automatically.
    QueuePushRefused,
    /// A record append was refused (records are off, a bad log name, too large, not an object,
    /// too many logs). The detail holds the log and the reason. Never retried automatically.
    RecordRefused,
    /// A record append lost more races to other writes than it tolerates; nothing landed. Retried
    /// like any task failure: the log settles once the other writes are done.
    RecordContended,
    /// A step asked for a token the run's workflow version is not granted, or the grants could
    /// not be read. The detail names the token and why. Never retried automatically.
    TokenNotHeld,
    /// The forge or the git host refused the run's access token (a 401 or 403, or a push refused
    /// for the workflow permission). A person must change the token; never the definition.
    ForgeAccessRefused,
}

impl FailureReason {
    pub const ALL: [FailureReason; 64] = [
        Self::NodeOutputInvalid,
        Self::AgentExitedNonzero,
        Self::ProgramExitedNonzero,
        Self::OutputFileInvalid,
        Self::ProgramResultInvalid,
        Self::TurnCapHit,
        Self::CostCapHit,
        Self::TimeCapHit,
        Self::OutputCapHit,
        Self::PermissionDenied,
        Self::AgentNotInstalledOrLoggedOut,
        Self::ProgramInterpreterMissing,
        Self::McpServerUnavailable,
        Self::WorktreeUnavailable,
        Self::MergeConflict,
        Self::NoRouteForResult,
        Self::LoopBoundReached,
        Self::BranchLimitExceeded,
        Self::WaitTimedOut,
        Self::GateCancelled,
        Self::OutcomePromisedNotDelivered,
        Self::InterruptedNotResumed,
        Self::FailureEndReached,
        Self::CheckNoVerdict,
        Self::ServiceUnavailable,
        Self::PostNotSent,
        Self::SandboxRequired,
        Self::SandboxRefused,
        Self::GraphEditRefused,
        Self::PartlyMerged,
        Self::PoolRefused,
        Self::ProfileVerifyFailed,
        Self::UsageLimit,
        Self::DiskBelowFloor,
        Self::MountMissing,
        Self::NetworkUnavailable,
        Self::RemoteUnreachable,
        Self::PoolUnavailable,
        Self::ClaimNotVerified,
        Self::NoProgress,
        Self::ChecksNotSatisfied,
        Self::UnfinishedWork,
        Self::VerificationFailed,
        Self::PolicyUnenforced,
        Self::ProgramDeclared,
        Self::Stalled,
        Self::Overrun,
        Self::NoOutcomeReported,
        Self::JobTimeLimit,
        Self::RunnerLost,
        Self::HostingRateLimit,
        Self::MissingSecret,
        Self::RepositoryUnavailable,
        Self::PushRejected,
        Self::ProtectedPath,
        Self::GroupBranchMissing,
        Self::LandingContended,
        Self::DocumentRefused,
        Self::DocumentConflict,
        Self::QueuePushRefused,
        Self::RecordRefused,
        Self::RecordContended,
        Self::TokenNotHeld,
        Self::ForgeAccessRefused,
    ];

    /// The text the run view and the run record show.
    pub fn label(self) -> &'static str {
        match self {
            Self::NodeOutputInvalid => "node output invalid",
            Self::AgentExitedNonzero => "agent exited nonzero",
            Self::ProgramExitedNonzero => "program exited nonzero",
            Self::OutputFileInvalid => "output file invalid",
            Self::ProgramResultInvalid => "program result invalid",
            Self::TurnCapHit => "turn cap hit",
            Self::CostCapHit => "cost cap hit",
            Self::TimeCapHit => "time cap hit",
            Self::OutputCapHit => "output cap hit",
            Self::PermissionDenied => "permission denied",
            Self::AgentNotInstalledOrLoggedOut => "agent not installed or logged out",
            Self::ProgramInterpreterMissing => "program interpreter missing",
            Self::McpServerUnavailable => "mcp server unavailable",
            Self::WorktreeUnavailable => "worktree unavailable",
            Self::MergeConflict => "merge conflict",
            Self::NoRouteForResult => "no route for a result",
            Self::LoopBoundReached => "loop bound reached",
            Self::BranchLimitExceeded => "branch limit exceeded",
            Self::WaitTimedOut => "wait timed out",
            Self::GateCancelled => "gate cancelled",
            Self::OutcomePromisedNotDelivered => "outcome promised but not delivered",
            Self::InterruptedNotResumed => "interrupted and not resumed",
            Self::FailureEndReached => "failure end reached",
            Self::CheckNoVerdict => "check had no verdict",
            Self::ServiceUnavailable => "service unavailable",
            Self::PostNotSent => "post not sent",
            Self::SandboxRequired => "needs an answer: no OS sandbox",
            Self::SandboxRefused => crate::unsandboxed::REFUSED_TEXT,
            Self::GraphEditRefused => "graph edit refused",
            Self::PartlyMerged => "partly merged",
            Self::PoolRefused => "pool request refused",
            Self::ProfileVerifyFailed => "project profile verify failed",
            Self::UsageLimit => "usage limit reached",
            Self::DiskBelowFloor => "disk below floor",
            Self::MountMissing => "mount missing",
            Self::NetworkUnavailable => "network unavailable",
            Self::RemoteUnreachable => "remote unreachable",
            Self::PoolUnavailable => "pool unavailable",
            Self::ClaimNotVerified => "claim not verified",
            Self::NoProgress => "no progress",
            Self::ChecksNotSatisfied => "checks not satisfied",
            Self::UnfinishedWork => "unfinished work",
            Self::VerificationFailed => "verification failed",
            Self::PolicyUnenforced => "policy not enforced",
            Self::ProgramDeclared => "program declared failure",
            Self::Stalled => "stalled",
            Self::Overrun => "overrun",
            Self::NoOutcomeReported => "no outcome reported",
            Self::JobTimeLimit => "job time limit reached",
            Self::RunnerLost => "runner lost",
            Self::HostingRateLimit => "hosting rate limit reached",
            Self::MissingSecret => "missing secret",
            Self::RepositoryUnavailable => "repository unavailable",
            Self::PushRejected => "push rejected",
            Self::ProtectedPath => "protected path touched",
            Self::GroupBranchMissing => "group branch missing",
            Self::LandingContended => "landing contended",
            Self::DocumentRefused => "document refused",
            Self::DocumentConflict => "document conflict",
            Self::QueuePushRefused => "queue push refused",
            Self::RecordRefused => "record refused",
            Self::RecordContended => "record contended",
            Self::TokenNotHeld => "token not held",
            Self::ForgeAccessRefused => "forge access refused",
        }
    }

    /// Whether this is a turn, cost or time cap or a stall, whose class depends on the node's
    /// retries.
    pub fn is_retry_dependent_cap(self) -> bool {
        matches!(
            self,
            Self::TurnCapHit | Self::CostCapHit | Self::TimeCapHit | Self::Stalled
        )
    }

    /// The class of this reason. A turn, cost or time cap or a stall is a task failure here; use
    /// [`FailureReason::class_for_cap`] when it is known whether every retry hit it.
    pub fn class(self) -> FailureClass {
        match self {
            Self::NodeOutputInvalid
            | Self::PermissionDenied
            | Self::OutcomePromisedNotDelivered
            | Self::ProgramResultInvalid
            | Self::NoRouteForResult
            | Self::BranchLimitExceeded
            | Self::PoolRefused => FailureClass::Definition,
            Self::AgentExitedNonzero
            | Self::ProgramExitedNonzero
            | Self::OutputFileInvalid
            | Self::TurnCapHit
            | Self::CostCapHit
            | Self::TimeCapHit
            | Self::OutputCapHit
            | Self::MergeConflict
            | Self::LoopBoundReached
            | Self::WaitTimedOut
            | Self::GateCancelled
            | Self::InterruptedNotResumed
            | Self::FailureEndReached
            | Self::ServiceUnavailable
            | Self::PostNotSent
            | Self::GraphEditRefused
            | Self::PartlyMerged
            | Self::ClaimNotVerified
            | Self::NoProgress
            | Self::ChecksNotSatisfied
            | Self::UnfinishedWork
            | Self::VerificationFailed
            | Self::Stalled
            | Self::Overrun
            // A declared reason's class comes from its declaration ([`Failure::declared`]); this
            // is only the fallback.
            | Self::ProgramDeclared
            | Self::NoOutcomeReported
            | Self::PushRejected
            | Self::ProtectedPath
            | Self::GroupBranchMissing
            | Self::LandingContended
            | Self::DocumentRefused
            | Self::DocumentConflict
            | Self::QueuePushRefused
            | Self::RecordRefused
            | Self::RecordContended
            | Self::TokenNotHeld => FailureClass::Task,
            Self::AgentNotInstalledOrLoggedOut
            | Self::ProgramInterpreterMissing
            | Self::McpServerUnavailable
            | Self::WorktreeUnavailable
            | Self::CheckNoVerdict
            | Self::ProfileVerifyFailed
            | Self::UsageLimit
            | Self::DiskBelowFloor
            | Self::MountMissing
            | Self::NetworkUnavailable
            | Self::RemoteUnreachable
            | Self::PoolUnavailable
            | Self::PolicyUnenforced
            | Self::JobTimeLimit
            | Self::RunnerLost
            | Self::HostingRateLimit
            | Self::MissingSecret
            | Self::RepositoryUnavailable
            | Self::ForgeAccessRefused => FailureClass::Environment,
            // A missing sandbox is the machine, not the definition. Both stay Task even if an
            // environment class appears: an unattended run must end, not wait for the machine.
            Self::SandboxRequired | Self::SandboxRefused => FailureClass::Task,
        }
    }

    /// The class when it is known whether every retry of the node hit this reason: a turn, cost
    /// or time cap is a definition failure only when every retry hit it. Other reasons ignore
    /// `every_retry_hit`.
    pub fn class_for_cap(self, every_retry_hit: bool) -> FailureClass {
        if self.is_retry_dependent_cap() && every_retry_hit {
            FailureClass::Definition
        } else {
            self.class()
        }
    }
}

impl fmt::Display for FailureReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.label())
    }
}

/// What a person may declare to do about a declared environment failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureWait {
    Wait,
    Cleanup,
    Ask,
}

/// One failure as the run record keeps it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Failure {
    pub reason: FailureReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<NodeKey>,
    #[serde(default)]
    pub detail: String,
    pub class: FailureClass,
    /// The same-failure key, computed once when the failure is built. Empty only in an old record,
    /// which replay fills in with [`Failure::ensure_key`].
    #[serde(default)]
    pub key: String,
}

/// The key two equal failures share across runs: `<class>:<reason label>:<node>` with every run
/// of digits replaced by `#` and every token containing `/` replaced by `<path>`.
pub fn same_failure_key(
    reason: FailureReason,
    class: FailureClass,
    node: Option<&NodeKey>,
) -> String {
    key_from_label(reason.label(), class, node)
}

fn key_from_label(label: &str, class: FailureClass, node: Option<&NodeKey>) -> String {
    let raw = format!(
        "{}:{}:{}",
        class.label(),
        label,
        node.map(|node| node.to_string()).unwrap_or_default()
    );
    let masked = raw
        .split(' ')
        .map(|token| if token.contains('/') { "<path>" } else { token })
        .collect::<Vec<_>>()
        .join(" ");
    let mut key = String::with_capacity(masked.len());
    let mut in_digits = false;
    for character in masked.chars() {
        if character.is_ascii_digit() {
            if !in_digits {
                key.push('#');
            }
            in_digits = true;
        } else {
            in_digits = false;
            key.push(character);
        }
    }
    key
}

impl Failure {
    fn build(
        reason: FailureReason,
        class: FailureClass,
        node: Option<NodeKey>,
        detail: String,
    ) -> Self {
        let key = same_failure_key(reason, class, node.as_ref());
        Self {
            reason,
            node,
            detail,
            class,
            key,
        }
    }

    /// A failure with the reason's own class (a cap counts as a task failure).
    pub fn new(reason: FailureReason, node: Option<NodeKey>, detail: impl Into<String>) -> Self {
        Self::build(reason, reason.class(), node, detail.into())
    }

    /// A failure whose class takes the node's retries into account ([`FailureReason::class_for_cap`]).
    pub fn after_retries(
        reason: FailureReason,
        node: Option<NodeKey>,
        detail: impl Into<String>,
        every_retry_hit: bool,
    ) -> Self {
        Self::build(
            reason,
            reason.class_for_cap(every_retry_hit),
            node,
            detail.into(),
        )
    }

    /// A failure of a reason the workflow declares: the class comes from the declaration and the
    /// detail is the declared name.
    pub fn declared(name: impl Into<String>, class: FailureClass, node: Option<NodeKey>) -> Self {
        let name = name.into();
        let key = key_from_label(&name, class, node.as_ref());
        Self {
            reason: FailureReason::ProgramDeclared,
            node,
            detail: name,
            class,
            key,
        }
    }

    /// Computes the key of a record written before keys existed.
    pub fn ensure_key(&mut self) {
        if !self.key.is_empty() {
            return;
        }
        self.key = if self.reason == FailureReason::ProgramDeclared {
            key_from_label(&self.detail, self.class, self.node.as_ref())
        } else {
            same_failure_key(self.reason, self.class, self.node.as_ref())
        };
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.reason)?;
        if let Some(node) = &self.node {
            write!(formatter, " at {node}")?;
        }
        if !self.detail.is_empty() {
            write!(formatter, ": {}", self.detail)?;
        }
        Ok(())
    }
}
