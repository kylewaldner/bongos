//! What an ended attempt of an item's job counts as: a verdict on the fix, an end its
//! environment caused, or a diagnosis that blames the engine or the project's definitions.
//! Pure: the caller passes what it knows of the attempt and of how its job was lost.

use bongos_workflow_model::FailureReason;

use crate::retry::Target;

/// The declared failure name with which a diagnosis blames the engine.
pub const DIAGNOSIS_ENGINE: &str = "diagnosis-engine";

/// The declared failure name with which a diagnosis blames the project's definitions.
pub const DIAGNOSIS_DEFINITIONS: &str = "diagnosis-definitions";

/// What the caller knows of an attempt's failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttemptFacts {
    /// Why the attempt's run failed.
    pub reason: FailureReason,
    /// The failure's detail text.
    pub detail: String,
    /// The declared failure name, for a `ProgramDeclared` reason.
    pub declared: Option<String>,
    /// Whether the run branch has a commit of its own; `None` when unknown.
    pub changed: Option<bool>,
}

/// What an attempt counts as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttemptKind {
    /// A failure of the fix: it counts against the item's attempts.
    Verdict,
    /// An end its environment caused, with a short text saying why. It does not count.
    Environment(String),
    /// A diagnosis that blamed the target.
    Diagnosis(Target),
}

/// How the hosting provider reported a lost job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LostClass {
    /// The runner went away before the job finished.
    RunnerLost,
    /// The job was cancelled.
    Cancelled,
    /// The job reached the provider's time limit.
    JobTimeLimit,
    /// Something else; the attempt's facts decide.
    Other,
}

/// The target a declared diagnosis name blames, if it is one.
pub fn diagnosis_target(declared: &str) -> Option<Target> {
    match declared {
        DIAGNOSIS_ENGINE => Some(Target::Engine),
        DIAGNOSIS_DEFINITIONS => Some(Target::Definitions),
        _ => None,
    }
}

/// What an attempt counts as. The first rule that matches wins:
///
/// 1. A job that lost its runner or was cancelled is an environment end. A job that reached the
///    time limit is a verdict, since the fix may be what hangs. Any other loss, or none, leaves
///    it to the facts.
/// 2. With no facts the attempt is a verdict: an unclear end counts.
/// 3. A declared failure named as a diagnosis blames its target; any other declared failure is a
///    verdict.
/// 4. A reason that is the machine or a service around it (a lost runner, a usage or rate
///    limit, no network, an unreachable remote, a full disk, no worktree, an unavailable MCP
///    server, a forge that refused the access token) is an environment end.
/// 5. A missing interpreter or agent is an environment end only when the run branch has no
///    commit of its own, so the fix cannot have removed it. Otherwise it is a verdict.
/// 6. Every other reason is a verdict.
pub fn classify(facts: Option<&AttemptFacts>, lost: Option<LostClass>) -> AttemptKind {
    match lost {
        Some(LostClass::RunnerLost) => return environment("lost its runner"),
        Some(LostClass::Cancelled) => return environment("its job was cancelled"),
        Some(LostClass::JobTimeLimit) => return AttemptKind::Verdict,
        Some(LostClass::Other) | None => {}
    }
    let Some(facts) = facts else {
        return AttemptKind::Verdict;
    };
    let missing_binary = |what: &str| {
        if facts.changed == Some(false) {
            environment(&format!(
                "{what}, and the run branch had no commit of its own"
            ))
        } else {
            AttemptKind::Verdict
        }
    };
    // Exhaustive on purpose: a new reason does not compile until it is classified here.
    match facts.reason {
        FailureReason::ProgramDeclared => facts
            .declared
            .as_deref()
            .and_then(diagnosis_target)
            .map_or(AttemptKind::Verdict, AttemptKind::Diagnosis),
        FailureReason::RunnerLost => environment("the runner was lost"),
        FailureReason::UsageLimit => environment("the usage limit was reached"),
        FailureReason::HostingRateLimit => environment("the hosting rate limit was reached"),
        FailureReason::NetworkUnavailable => environment("the network was unavailable"),
        FailureReason::RemoteUnreachable => environment("the remote was unreachable"),
        FailureReason::DiskBelowFloor => environment("free disk was below the floor"),
        FailureReason::WorktreeUnavailable => environment("the worktree was unavailable"),
        FailureReason::McpServerUnavailable => environment("an MCP server was unavailable"),
        FailureReason::ForgeAccessRefused => environment("the forge refused the access token"),
        FailureReason::ProgramInterpreterMissing => {
            missing_binary("the program interpreter was missing")
        }
        FailureReason::AgentNotInstalledOrLoggedOut => {
            missing_binary("the agent was not installed or logged out")
        }
        FailureReason::NodeOutputInvalid
        | FailureReason::AgentExitedNonzero
        | FailureReason::ProgramExitedNonzero
        | FailureReason::OutputFileInvalid
        | FailureReason::ProgramResultInvalid
        | FailureReason::TurnCapHit
        | FailureReason::CostCapHit
        | FailureReason::TimeCapHit
        | FailureReason::OutputCapHit
        | FailureReason::PermissionDenied
        | FailureReason::MergeConflict
        | FailureReason::NoRouteForResult
        | FailureReason::LoopBoundReached
        | FailureReason::BranchLimitExceeded
        | FailureReason::WaitTimedOut
        | FailureReason::GateCancelled
        | FailureReason::OutcomePromisedNotDelivered
        | FailureReason::InterruptedNotResumed
        | FailureReason::FailureEndReached
        | FailureReason::CheckNoVerdict
        | FailureReason::ServiceUnavailable
        | FailureReason::PostNotSent
        | FailureReason::SandboxRequired
        | FailureReason::SandboxRefused
        | FailureReason::GraphEditRefused
        | FailureReason::PartlyMerged
        | FailureReason::PoolRefused
        | FailureReason::ProfileVerifyFailed
        | FailureReason::MountMissing
        | FailureReason::PoolUnavailable
        | FailureReason::ClaimNotVerified
        | FailureReason::NoProgress
        | FailureReason::ChecksNotSatisfied
        | FailureReason::UnfinishedWork
        | FailureReason::VerificationFailed
        | FailureReason::PolicyUnenforced
        | FailureReason::Stalled
        | FailureReason::Overrun
        | FailureReason::NoOutcomeReported
        | FailureReason::JobTimeLimit
        | FailureReason::MissingSecret
        | FailureReason::RepositoryUnavailable
        | FailureReason::PushRejected
        | FailureReason::ProtectedPath
        | FailureReason::GroupBranchMissing
        | FailureReason::LandingContended
        | FailureReason::DocumentRefused
        | FailureReason::DocumentConflict
        | FailureReason::QueuePushRefused
        | FailureReason::RecordRefused
        | FailureReason::RecordContended
        | FailureReason::TokenNotHeld => AttemptKind::Verdict,
    }
}

fn environment(why: &str) -> AttemptKind {
    AttemptKind::Environment(why.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(reason: FailureReason) -> AttemptFacts {
        AttemptFacts {
            reason,
            detail: String::new(),
            declared: None,
            changed: None,
        }
    }

    fn declared(name: &str) -> AttemptFacts {
        AttemptFacts {
            declared: Some(name.to_string()),
            ..facts(FailureReason::ProgramDeclared)
        }
    }

    /// What each reason counts as with no loss, no declared name and unknown evidence. The match
    /// is exhaustive, so a new reason breaks this test until it is listed.
    fn expected_environment(reason: FailureReason) -> bool {
        match reason {
            FailureReason::RunnerLost
            | FailureReason::UsageLimit
            | FailureReason::HostingRateLimit
            | FailureReason::NetworkUnavailable
            | FailureReason::RemoteUnreachable
            | FailureReason::DiskBelowFloor
            | FailureReason::WorktreeUnavailable
            | FailureReason::McpServerUnavailable
            | FailureReason::ForgeAccessRefused => true,
            FailureReason::ProgramDeclared
            | FailureReason::ProgramInterpreterMissing
            | FailureReason::AgentNotInstalledOrLoggedOut
            | FailureReason::NodeOutputInvalid
            | FailureReason::AgentExitedNonzero
            | FailureReason::ProgramExitedNonzero
            | FailureReason::OutputFileInvalid
            | FailureReason::ProgramResultInvalid
            | FailureReason::TurnCapHit
            | FailureReason::CostCapHit
            | FailureReason::TimeCapHit
            | FailureReason::OutputCapHit
            | FailureReason::PermissionDenied
            | FailureReason::MergeConflict
            | FailureReason::NoRouteForResult
            | FailureReason::LoopBoundReached
            | FailureReason::BranchLimitExceeded
            | FailureReason::WaitTimedOut
            | FailureReason::GateCancelled
            | FailureReason::OutcomePromisedNotDelivered
            | FailureReason::InterruptedNotResumed
            | FailureReason::FailureEndReached
            | FailureReason::CheckNoVerdict
            | FailureReason::ServiceUnavailable
            | FailureReason::PostNotSent
            | FailureReason::SandboxRequired
            | FailureReason::SandboxRefused
            | FailureReason::GraphEditRefused
            | FailureReason::PartlyMerged
            | FailureReason::PoolRefused
            | FailureReason::ProfileVerifyFailed
            | FailureReason::MountMissing
            | FailureReason::PoolUnavailable
            | FailureReason::ClaimNotVerified
            | FailureReason::NoProgress
            | FailureReason::ChecksNotSatisfied
            | FailureReason::UnfinishedWork
            | FailureReason::VerificationFailed
            | FailureReason::PolicyUnenforced
            | FailureReason::Stalled
            | FailureReason::Overrun
            | FailureReason::NoOutcomeReported
            | FailureReason::JobTimeLimit
            | FailureReason::MissingSecret
            | FailureReason::RepositoryUnavailable
            | FailureReason::PushRejected
            | FailureReason::ProtectedPath
            | FailureReason::GroupBranchMissing
            | FailureReason::LandingContended
            | FailureReason::DocumentRefused
            | FailureReason::DocumentConflict
            | FailureReason::QueuePushRefused
            | FailureReason::RecordRefused
            | FailureReason::RecordContended
            | FailureReason::TokenNotHeld => false,
        }
    }

    #[test]
    fn every_reason_is_classified() {
        for reason in FailureReason::ALL {
            let kind = classify(Some(&facts(reason)), None);
            if expected_environment(reason) {
                assert!(
                    matches!(&kind, AttemptKind::Environment(why) if !why.is_empty()),
                    "{reason:?} gave {kind:?}"
                );
            } else {
                assert_eq!(kind, AttemptKind::Verdict, "{reason:?}");
            }
            assert_eq!(
                classify(Some(&facts(reason)), Some(LostClass::Other)),
                kind,
                "{reason:?} with another loss"
            );
        }
    }

    #[test]
    fn a_lost_runner_or_cancelled_job_is_environment() {
        for fact in [None, Some(facts(FailureReason::ProgramExitedNonzero))] {
            assert_eq!(
                classify(fact.as_ref(), Some(LostClass::RunnerLost)),
                AttemptKind::Environment("lost its runner".to_string())
            );
            assert_eq!(
                classify(fact.as_ref(), Some(LostClass::Cancelled)),
                AttemptKind::Environment("its job was cancelled".to_string())
            );
        }
    }

    #[test]
    fn a_job_time_limit_is_a_verdict_even_when_facts_say_environment() {
        assert_eq!(
            classify(
                Some(&facts(FailureReason::NetworkUnavailable)),
                Some(LostClass::JobTimeLimit)
            ),
            AttemptKind::Verdict
        );
        assert_eq!(
            classify(None, Some(LostClass::JobTimeLimit)),
            AttemptKind::Verdict
        );
    }

    #[test]
    fn another_loss_falls_through_to_the_facts() {
        assert!(matches!(
            classify(
                Some(&facts(FailureReason::UsageLimit)),
                Some(LostClass::Other)
            ),
            AttemptKind::Environment(_)
        ));
        assert_eq!(
            classify(Some(&declared(DIAGNOSIS_ENGINE)), Some(LostClass::Other)),
            AttemptKind::Diagnosis(Target::Engine)
        );
    }

    #[test]
    fn no_facts_is_a_verdict() {
        assert_eq!(classify(None, None), AttemptKind::Verdict);
        assert_eq!(classify(None, Some(LostClass::Other)), AttemptKind::Verdict);
    }

    #[test]
    fn a_missing_binary_is_environment_only_without_a_commit_of_its_own() {
        for reason in [
            FailureReason::ProgramInterpreterMissing,
            FailureReason::AgentNotInstalledOrLoggedOut,
        ] {
            let with = |changed| AttemptFacts {
                changed,
                ..facts(reason)
            };
            match classify(Some(&with(Some(false))), None) {
                AttemptKind::Environment(why) => {
                    assert!(why.contains("no commit of its own"), "{reason:?}: {why}")
                }
                other => panic!("{reason:?} gave {other:?}"),
            }
            assert_eq!(
                classify(Some(&with(Some(true))), None),
                AttemptKind::Verdict,
                "{reason:?}"
            );
            assert_eq!(
                classify(Some(&with(None)), None),
                AttemptKind::Verdict,
                "{reason:?}"
            );
        }
    }

    #[test]
    fn a_declared_diagnosis_blames_its_target() {
        assert_eq!(
            classify(Some(&declared(DIAGNOSIS_ENGINE)), None),
            AttemptKind::Diagnosis(Target::Engine)
        );
        assert_eq!(
            classify(Some(&declared(DIAGNOSIS_DEFINITIONS)), None),
            AttemptKind::Diagnosis(Target::Definitions)
        );
        assert_eq!(
            classify(Some(&declared("diagnosis-weather")), None),
            AttemptKind::Verdict
        );
        assert_eq!(
            classify(Some(&facts(FailureReason::ProgramDeclared)), None),
            AttemptKind::Verdict
        );
    }

    #[test]
    fn a_diagnosis_name_on_another_reason_is_ignored() {
        let fact = AttemptFacts {
            declared: Some(DIAGNOSIS_ENGINE.to_string()),
            ..facts(FailureReason::ProgramExitedNonzero)
        };
        assert_eq!(classify(Some(&fact), None), AttemptKind::Verdict);
    }
}
