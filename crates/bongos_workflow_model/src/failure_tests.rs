use std::collections::HashSet;

use crate::failure::{Failure, FailureClass, FailureReason};
use crate::record::NodeKey;

use FailureClass::{Definition, Environment, Task};
use FailureReason::*;

/// Every reason with its class when not every retry hit it, from the product's closed list.
const EXPECTED: [(FailureReason, &str, FailureClass); 64] = [
    (NodeOutputInvalid, "node output invalid", Definition),
    (AgentExitedNonzero, "agent exited nonzero", Task),
    (ProgramExitedNonzero, "program exited nonzero", Task),
    (OutputFileInvalid, "output file invalid", Task),
    (ProgramResultInvalid, "program result invalid", Definition),
    (TurnCapHit, "turn cap hit", Task),
    (CostCapHit, "cost cap hit", Task),
    (TimeCapHit, "time cap hit", Task),
    (OutputCapHit, "output cap hit", Task),
    (PermissionDenied, "permission denied", Definition),
    (
        AgentNotInstalledOrLoggedOut,
        "agent not installed or logged out",
        Environment,
    ),
    (
        ProgramInterpreterMissing,
        "program interpreter missing",
        Environment,
    ),
    (McpServerUnavailable, "mcp server unavailable", Environment),
    (WorktreeUnavailable, "worktree unavailable", Environment),
    (MergeConflict, "merge conflict", Task),
    (NoRouteForResult, "no route for a result", Definition),
    (LoopBoundReached, "loop bound reached", Task),
    (BranchLimitExceeded, "branch limit exceeded", Definition),
    (WaitTimedOut, "wait timed out", Task),
    (GateCancelled, "gate cancelled", Task),
    (
        OutcomePromisedNotDelivered,
        "outcome promised but not delivered",
        Definition,
    ),
    (InterruptedNotResumed, "interrupted and not resumed", Task),
    (FailureEndReached, "failure end reached", Task),
    (CheckNoVerdict, "check had no verdict", Environment),
    (ServiceUnavailable, "service unavailable", Task),
    (PostNotSent, "post not sent", Task),
    (SandboxRequired, "needs an answer: no OS sandbox", Task),
    (SandboxRefused, "refused: no OS sandbox", Task),
    (GraphEditRefused, "graph edit refused", Task),
    (PartlyMerged, "partly merged", Task),
    (PoolRefused, "pool request refused", Definition),
    (
        ProfileVerifyFailed,
        "project profile verify failed",
        Environment,
    ),
    (UsageLimit, "usage limit reached", Environment),
    (DiskBelowFloor, "disk below floor", Environment),
    (MountMissing, "mount missing", Environment),
    (NetworkUnavailable, "network unavailable", Environment),
    (RemoteUnreachable, "remote unreachable", Environment),
    (PoolUnavailable, "pool unavailable", Environment),
    (ClaimNotVerified, "claim not verified", Task),
    (NoProgress, "no progress", Task),
    (ChecksNotSatisfied, "checks not satisfied", Task),
    (UnfinishedWork, "unfinished work", Task),
    (VerificationFailed, "verification failed", Task),
    (PolicyUnenforced, "policy not enforced", Environment),
    (ProgramDeclared, "program declared failure", Task),
    (Stalled, "stalled", Task),
    (Overrun, "overrun", Task),
    (NoOutcomeReported, "no outcome reported", Task),
    (JobTimeLimit, "job time limit reached", Environment),
    (RunnerLost, "runner lost", Environment),
    (HostingRateLimit, "hosting rate limit reached", Environment),
    (MissingSecret, "missing secret", Environment),
    (RepositoryUnavailable, "repository unavailable", Environment),
    (PushRejected, "push rejected", Task),
    (ProtectedPath, "protected path touched", Task),
    (GroupBranchMissing, "group branch missing", Task),
    (LandingContended, "landing contended", Task),
    (DocumentRefused, "document refused", Task),
    (DocumentConflict, "document conflict", Task),
    (QueuePushRefused, "queue push refused", Task),
    (RecordRefused, "record refused", Task),
    (RecordContended, "record contended", Task),
    (TokenNotHeld, "token not held", Task),
    (ForgeAccessRefused, "forge access refused", Environment),
];

/// Fails to compile when a reason is missing from [`FailureReason`]'s list of variants here.
#[allow(dead_code)]
fn every_variant_is_named(reason: FailureReason) {
    match reason {
        NodeOutputInvalid
        | AgentExitedNonzero
        | ProgramExitedNonzero
        | OutputFileInvalid
        | ProgramResultInvalid
        | TurnCapHit
        | CostCapHit
        | TimeCapHit
        | OutputCapHit
        | PermissionDenied
        | AgentNotInstalledOrLoggedOut
        | ProgramInterpreterMissing
        | McpServerUnavailable
        | WorktreeUnavailable
        | MergeConflict
        | NoRouteForResult
        | LoopBoundReached
        | BranchLimitExceeded
        | WaitTimedOut
        | GateCancelled
        | OutcomePromisedNotDelivered
        | InterruptedNotResumed
        | FailureEndReached
        | CheckNoVerdict
        | ServiceUnavailable
        | PostNotSent
        | SandboxRequired
        | SandboxRefused
        | GraphEditRefused
        | PartlyMerged
        | PoolRefused
        | ProfileVerifyFailed
        | UsageLimit
        | DiskBelowFloor
        | MountMissing
        | NetworkUnavailable
        | RemoteUnreachable
        | PoolUnavailable
        | ClaimNotVerified
        | NoProgress
        | ChecksNotSatisfied
        | UnfinishedWork
        | VerificationFailed
        | PolicyUnenforced
        | ProgramDeclared
        | Stalled
        | Overrun
        | NoOutcomeReported
        | JobTimeLimit
        | RunnerLost
        | HostingRateLimit
        | MissingSecret
        | RepositoryUnavailable
        | PushRejected
        | ProtectedPath
        | GroupBranchMissing
        | LandingContended
        | DocumentRefused
        | DocumentConflict
        | QueuePushRefused
        | RecordRefused
        | RecordContended
        | TokenNotHeld
        | ForgeAccessRefused => {}
    }
}

#[test]
fn every_reason_has_its_class_and_text() {
    assert_eq!(
        EXPECTED.map(|(reason, _, _)| reason),
        FailureReason::ALL,
        "the table covers every reason in order"
    );
    for (reason, text, class) in EXPECTED {
        assert_eq!(reason.class(), class, "{text}");
        assert_eq!(reason.class_for_cap(false), class, "{text}");
        assert_eq!(reason.to_string(), text);
    }
}

#[test]
fn a_cap_is_a_definition_failure_only_when_every_retry_hit_it() {
    for reason in [TurnCapHit, CostCapHit, TimeCapHit] {
        assert_eq!(reason.class_for_cap(true), Definition);
        assert_eq!(reason.class_for_cap(false), Task);
    }
    assert_eq!(OutputCapHit.class_for_cap(true), Task);
    // Other reasons keep their class either way.
    assert_eq!(MergeConflict.class_for_cap(true), Task);
    assert_eq!(PermissionDenied.class_for_cap(false), Definition);
}

#[test]
fn a_stall_is_a_definition_failure_only_when_every_retry_stalled() {
    assert_eq!(Stalled.class(), Task);
    assert_eq!(Stalled.class_for_cap(false), Task);
    assert_eq!(Stalled.class_for_cap(true), Definition);
    let key = NodeKey::new("write", 1);
    let once = Failure::after_retries(Stalled, Some(key.clone()), "no progress", false);
    assert_eq!(once.class, Task);
    let every = Failure::after_retries(Stalled, Some(key), "no progress", true);
    assert_eq!(every.class, Definition);
    assert!(every.key.starts_with("definition:stalled:"));
}

#[test]
fn an_overrun_stays_a_task_failure_even_when_every_retry_overran() {
    assert!(!Overrun.is_retry_dependent_cap());
    assert_eq!(Overrun.class(), Task);
    assert_eq!(Overrun.class_for_cap(true), Task);
    let every = Failure::after_retries(Overrun, Some(NodeKey::new("write", 1)), "overran", true);
    assert_eq!(every.class, Task);
    assert_eq!(serde_json::to_value(Overrun).unwrap(), "overrun");
}

#[test]
fn serde_names_are_stable_and_distinct() {
    assert_eq!(FailureReason::ALL.len(), 64);
    let mut names = HashSet::new();
    for reason in FailureReason::ALL {
        let name = serde_json::to_value(reason).unwrap();
        let name = name.as_str().unwrap().to_string();
        assert!(names.insert(name.clone()));
        assert_eq!(
            serde_json::from_value::<FailureReason>(serde_json::Value::String(name)).unwrap(),
            reason
        );
    }
    for (reason, name) in [
        (NodeOutputInvalid, "node_output_invalid"),
        (NoRouteForResult, "no_route_for_result"),
        (
            OutcomePromisedNotDelivered,
            "outcome_promised_not_delivered",
        ),
        (InterruptedNotResumed, "interrupted_not_resumed"),
        (CheckNoVerdict, "check_no_verdict"),
        (ServiceUnavailable, "service_unavailable"),
        (PostNotSent, "post_not_sent"),
        (SandboxRequired, "sandbox_required"),
        (SandboxRefused, "sandbox_refused"),
        (GraphEditRefused, "graph_edit_refused"),
        (PartlyMerged, "partly_merged"),
        (PoolRefused, "pool_refused"),
        (RemoteUnreachable, "remote_unreachable"),
        (ProfileVerifyFailed, "profile_verify_failed"),
        (NoOutcomeReported, "no_outcome_reported"),
        (JobTimeLimit, "job_time_limit"),
        (RunnerLost, "runner_lost"),
        (HostingRateLimit, "hosting_rate_limit"),
        (MissingSecret, "missing_secret"),
        (RepositoryUnavailable, "repository_unavailable"),
        (PushRejected, "push_rejected"),
        (ProtectedPath, "protected_path"),
        (GroupBranchMissing, "group_branch_missing"),
        (LandingContended, "landing_contended"),
        (DocumentRefused, "document_refused"),
        (DocumentConflict, "document_conflict"),
        (QueuePushRefused, "queue_push_refused"),
        (RecordRefused, "record_refused"),
        (RecordContended, "record_contended"),
        (TokenNotHeld, "token_not_held"),
        (ForgeAccessRefused, "forge_access_refused"),
    ] {
        assert_eq!(serde_json::to_value(reason).unwrap(), name);
        let back: FailureReason = serde_json::from_value(serde_json::json!(name)).unwrap();
        assert_eq!(back, reason);
    }
}

#[test]
fn failure_records_round_trip() {
    let failure =
        Failure::after_retries(TurnCapHit, Some(NodeKey::new("write", 1)), "50 turns", true);
    assert_eq!(failure.class, Definition);
    assert_eq!(failure.to_string(), "turn cap hit at write#1: 50 turns");
    let json = serde_json::to_string(&failure).unwrap();
    assert_eq!(serde_json::from_str::<Failure>(&json).unwrap(), failure);
    assert_eq!(Failure::new(TurnCapHit, None, "").class, Task);
}

#[test]
fn a_post_not_sent_is_never_retried_and_a_service_unavailable_is() {
    assert!(!crate::scheduler::is_retried(PostNotSent));
    assert!(crate::scheduler::is_retried(ServiceUnavailable));
}

#[test]
fn sandbox_failures_are_task_failures_and_never_retried() {
    for reason in [SandboxRequired, SandboxRefused] {
        assert_eq!(reason.class(), Task);
        assert!(!crate::scheduler::is_retried(reason), "{reason}");
    }
    assert_eq!(SandboxRefused.label(), crate::unsandboxed::REFUSED_TEXT);
    assert!(crate::scheduler::is_retried(ProgramExitedNonzero));
}

#[test]
fn a_partly_merged_merge_is_a_task_failure_and_never_retried() {
    assert_eq!(PartlyMerged.class(), Task);
    assert!(!crate::scheduler::is_retried(PartlyMerged));
}

#[test]
fn record_failures_are_task_failures_and_only_contention_is_retried() {
    assert_eq!(RecordRefused.class(), Task);
    assert_eq!(RecordContended.class(), Task);
    assert!(!crate::scheduler::is_retried(RecordRefused));
    assert!(crate::scheduler::is_retried(RecordContended));
}

#[test]
fn a_token_not_held_is_a_task_failure_and_never_retried() {
    assert_eq!(TokenNotHeld.label(), "token not held");
    assert_eq!(TokenNotHeld.class(), Task);
    assert!(!crate::scheduler::is_retried(TokenNotHeld));
}

#[test]
fn failures_differing_only_in_digits_and_paths_share_a_key() {
    let first = Failure::new(DiskBelowFloor, Some(NodeKey::new("build", 1)), "/mnt/a/b");
    let second = Failure::new(DiskBelowFloor, Some(NodeKey::new("build", 12)), "/var/x");
    assert_eq!(first.key, second.key);
    assert_eq!(first.key, "environment:disk below floor:build##");
    assert_ne!(
        first.key,
        Failure::new(NoProgress, first.node.clone(), "").key
    );
    assert_eq!(
        crate::failure::same_failure_key(NoProgress, Task, None),
        "task:no progress:"
    );
}

#[test]
fn a_declared_reason_takes_its_class() {
    let failure = Failure::declared("flaky_vpn", Environment, Some(NodeKey::new("sync", 2)));
    assert_eq!(failure.reason, ProgramDeclared);
    assert_eq!(failure.class, Environment);
    assert_eq!(failure.detail, "flaky_vpn");
    assert_eq!(failure.key, "environment:flaky_vpn:sync##");
    let other = Failure::declared("other", Environment, Some(NodeKey::new("sync", 2)));
    assert_ne!(failure.key, other.key);
}

#[test]
fn an_old_record_without_a_key_gets_one() {
    let mut failure: Failure = serde_json::from_str(
        r#"{"reason":"disk_below_floor","node":{"node": "build", "branch": [], "pass": 3},"detail":"x","class":"environment"}"#,
    )
    .unwrap();
    assert_eq!(failure.key, "");
    failure.ensure_key();
    assert_eq!(failure.key, "environment:disk below floor:build##");
}

#[test]
fn a_remote_unreachable_is_an_environment_failure_beside_the_network() {
    assert_eq!(RemoteUnreachable.class(), Environment);
    assert_eq!(RemoteUnreachable.class_for_cap(true), Environment);
    assert_eq!(RemoteUnreachable.label(), "remote unreachable");
    assert!(!RemoteUnreachable.is_retry_dependent_cap());
    let failure = Failure::new(RemoteUnreachable, None, "origin");
    assert_eq!(failure.class, Environment);
}

#[test]
fn the_hosted_reasons_are_listed_once_with_a_label_and_the_right_class() {
    let hosted = [
        (JobTimeLimit, Environment),
        (RunnerLost, Environment),
        (HostingRateLimit, Environment),
        (MissingSecret, Environment),
        (RepositoryUnavailable, Environment),
        (ForgeAccessRefused, Environment),
        (PushRejected, Task),
        (ProtectedPath, Task),
    ];
    for (reason, class) in hosted {
        assert_eq!(reason.class(), class);
        assert!(!reason.label().is_empty());
        assert_eq!(
            FailureReason::ALL.iter().filter(|r| **r == reason).count(),
            1
        );
    }
    let distinct: HashSet<FailureReason> = FailureReason::ALL.into_iter().collect();
    assert_eq!(distinct.len(), FailureReason::ALL.len());
}

#[test]
fn a_contended_landing_is_a_task_failure_with_its_own_words() {
    assert_eq!(LandingContended.label(), "landing contended");
    assert_eq!(LandingContended.class(), Task);
    assert_eq!(LandingContended.class_for_cap(true), Task);
    assert_eq!(
        Failure::new(LandingContended, None, "lost 2 races").class,
        Task
    );
}

#[test]
fn a_refused_forge_access_is_environment_and_a_denied_permission_stays_definition() {
    assert_eq!(ForgeAccessRefused.class(), Environment);
    assert_eq!(PermissionDenied.class(), Definition);
}
