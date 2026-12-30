use crate::landing::{LANDING_ABANDONED, LandingEvent};
use crate::{
    CheckFailure, LandingEnd, LandingRefusal, LandingWait, MASTER_IS_SPLIT, UNSAVED_EDITS,
    WAITING_MASTER_SPLIT,
};

fn s(text: &str) -> String {
    text.to_string()
}

fn waits() -> Vec<(LandingWait, String)> {
    vec![
        // LandingWait::AlreadyLanding: a second land or check waits.
        (
            LandingWait::AlreadyLanding,
            s("the change is already being landed or checked"),
        ),
        // landing.rs land: the working copy is not checked out.
        (
            LandingWait::NotCheckedOut { name: s("w") },
            s("the working copy w is not checked out"),
        ),
        // landing.rs / amending.rs UNSAVED_EDITS.
        (
            LandingWait::UnsavedEdits,
            s("working copy has unsaved edits"),
        ),
        // approval ApprovalVerdict::waiting_reason (APPROVAL_WAIT).
        (
            LandingWait::Approval { pending: s("a; b") },
            s("waiting for approval: a; b; run project: approve"),
        ),
        // landing.rs WAITING_MASTER_SPLIT.
        (LandingWait::MasterSplit, s("waiting: master is split")),
        // moves.rs gate: Gate::Wait.
        (
            LandingWait::MoveWaits {
                move_id: s("m1"),
                target: s("T"),
            },
            s("waiting: move m1 lands in T first"),
        ),
        // landing.rs the queue limit (two sites).
        (
            LandingWait::QueueLimit { seconds: 30 },
            s("the landing took longer than the queue limit of 30 seconds; land again"),
        ),
        // landing.rs LANDING_LOCK_HELD_BY.
        (
            LandingWait::LockHeldBy { engine: s("e1") },
            s("landing lock held by e1"),
        ),
        // landing.rs the remote lock could not be taken.
        (
            LandingWait::LockNotTaken { error: s("boom") },
            s("the landing lock could not be taken: boom; land again"),
        ),
        // landing.rs LockRefused::HeldBy, with and without a pid.
        (
            LandingWait::ProcessHoldsLock { pid: Some(7) },
            s("another process holds the landing lock (pid 7)"),
        ),
        (
            LandingWait::ProcessHoldsLock { pid: None },
            s("another process holds the landing lock (pid unknown)"),
        ),
        // landing.rs the fetch failed.
        (
            LandingWait::FetchFailed { error: s("e") },
            s("the remote main could not be fetched: e; land again"),
        ),
        // master.rs UNCONFIRMED_AUTHORITY_CHANGE.
        (
            LandingWait::UnconfirmedAuthority { commit: s("c1") },
            s(
                "the remote main changes [authority] without a handoff ref at c1; land again \
               once the handoff is confirmed",
            ),
        ),
        // landing.rs Adoption::Deferred.
        (
            LandingWait::AdoptionDeferred {
                main: s("m"),
                reason: s("r"),
            },
            s("the remote main m could not be adopted now (r); land again"),
        ),
        // landing.rs the adoption failed.
        (
            LandingWait::AdoptionFailed { error: s("e") },
            s("the remote main could not be adopted: e; land again"),
        ),
        // landing.rs the local main stayed short of the remote main.
        (
            LandingWait::ShortOfRemote {
                local: s("a"),
                remote: s("b"),
            },
            s(
                "this machine's main is a, short of the remote main b after adopting it; land \
               again",
            ),
        ),
        // landing.rs the retries ran out.
        (
            LandingWait::RemoteKeptMoving { tries: 3 },
            s("the remote main kept moving; gave up after 3 tries; land again"),
        ),
        // landing.rs the push failed.
        (
            LandingWait::RemoteWriteFailed { error: s("e") },
            s("the remote main could not be written: e; land again"),
        ),
        // landing.rs LANDED_ON_REMOTE, followed.
        (
            LandingWait::LandedNotRecorded {
                commit: s("c"),
                why: s("w"),
            },
            s(
                "landed on the remote main as c; this machine's main followed it, but the \
               landing is not recorded here (w)",
            ),
        ),
        // landing.rs LANDED_ON_REMOTE, not followed.
        (
            LandingWait::LandedNotFollowed {
                commit: s("c"),
                why: s("w"),
            },
            s("landed on the remote main as c; this machine's main did not follow (w)"),
        ),
        // landing.rs a pull request without a subject.
        (
            LandingWait::PullRequestNeedsSubject,
            s("a pull request needs a subject; give the change one and land again"),
        ),
        // landing.rs the request branch could not be read.
        (
            LandingWait::BranchUnreadable {
                branch: s("b"),
                error: s("e"),
            },
            s("the branch b could not be read on the remote: e; land again"),
        ),
        // landing.rs the request branch holds other commits.
        (
            LandingWait::BranchDiverged { branch: s("b") },
            s(
                "the branch b on the remote holds commits this change does not contain; rebase \
               the change onto it or remove the branch, then land again",
            ),
        ),
        // landing.rs the request branch could not be pushed.
        (
            LandingWait::BranchPushFailed {
                branch: s("b"),
                error: s("e"),
            },
            s("the branch b could not be pushed: e; land again"),
        ),
        // landing.rs SENT_AS_PULL_REQUEST.
        (
            LandingWait::SentAsPullRequest { number: 12 },
            s("sent as pull request #12"),
        ),
        // landing.rs the request could not be sent.
        (
            LandingWait::PullRequestFailed { error: s("e") },
            s("the pull request could not be sent: e; land again"),
        ),
        // landing.rs the landing transaction rolled back.
        (
            LandingWait::RolledBack {
                error: s("rolled back"),
            },
            s("rolled back"),
        ),
        // check_run.rs verdict and amending.rs: `{check}: {reason}`.
        (
            LandingWait::Check {
                check: s("c"),
                reason: s("r"),
            },
            s("c: r"),
        ),
        // amending.rs KEEPS_AMENDING.
        (
            LandingWait::KeepsAmending { check: s("c") },
            s("c: check keeps amending"),
        ),
        // amending.rs the amending checks loop.
        (
            LandingWait::AmendingLoop,
            s("the amending checks keep amending each other"),
        ),
        // amending.rs commits on top of the amendments.
        (
            LandingWait::AmendedNoWorkingCopy { branch: s("b") },
            s("b has commits on top of its amendments and no working copy"),
        ),
        // approval.rs LANDING_GOES_ON.
        (
            LandingWait::LandingGoesOn,
            s("approved; it lands in the bongos process that holds the project"),
        ),
        // approval.rs LANDING_ENDED_IN_THE_HOST.
        (
            LandingWait::EndedInTheHost,
            s(
                "the landing ended in the bongos process that holds the project; its landing \
               view says how",
            ),
        ),
        // bongos_unattended decisions.rs: no result to read yet.
        (
            LandingWait::StillUnderWay,
            s("the landing is still under way"),
        ),
        // bongos_supervision heal_recovery.rs: a stopped landing.
        (
            LandingWait::NoLongerLanding,
            s("the change is no longer landing"),
        ),
        // text from elsewhere.
        (LandingWait::Relayed { text: s("x: y") }, s("x: y")),
    ]
}

fn refusals() -> Vec<(LandingRefusal, String)> {
    vec![
        // landing.rs master moved during the landing; flaky_writer MASTER_MOVED_PREFIX.
        (
            LandingRefusal::MasterMoved { commit: s("c") },
            s("master moved to c during the landing; land again"),
        ),
        // landing.rs MAIN_DIVERGED.
        (
            LandingRefusal::MainDiverged {
                local: s("a"),
                remote: s("b"),
            },
            s(
                "the remote main does not hold this machine's main (this machine's main is a, \
               the remote main is b); bring the two together, then land again",
            ),
        ),
        // landing.rs MAIN_DIVERGED after an adoption.
        (
            LandingRefusal::MainRewritten {
                verified: s("v"),
                main: s("m"),
            },
            s(
                "the remote main does not hold this machine's main (this machine's verified \
               commit is v, the main is m); bring the two together, then land again",
            ),
        ),
        // landing.rs MASTER_IS_SPLIT.
        (
            LandingRefusal::MasterSplit,
            s("master is split; resolve it first"),
        ),
        // master.rs MasterStatus::refusal.
        (LandingRefusal::MasterClean, s("master is clean")),
        (
            LandingRefusal::LandingInFlight,
            s("a landing is still in flight; land again in a moment"),
        ),
        (
            LandingRefusal::UnapprovedOutsideChange,
            s("master has an unapproved outside change; approve or reset it"),
        ),
        (
            LandingRefusal::MasterRewritten { verified: s("v") },
            s("master was rewritten outside bongos; reset it to v or run project: add existing"),
        ),
        // moves.rs gate: Gate::Refuse, with and without a problem.
        (
            LandingRefusal::MoveDidNotLand {
                move_id: s("m1"),
                target: s("T"),
                problem: None,
            },
            s("move m1 did not land in T"),
        ),
        (
            LandingRefusal::MoveDidNotLand {
                move_id: s("m1"),
                target: s("T"),
                problem: Some(s("p")),
            },
            s("move m1 did not land in T: p"),
        ),
        // landing.rs a staged file operation was refused.
        (LandingRefusal::FileOperation { error: s("no") }, s("no")),
        // check_run.rs verdict: `{check}: {message}`.
        (
            LandingRefusal::Check {
                check: s("c"),
                message: s("m"),
                failure: CheckFailure::Other,
            },
            s("c: m"),
        ),
        // document_checks.rs route_refusal, four texts.
        (
            LandingRefusal::DocumentByPullRequest,
            s(
                "a document write lands only where the landing engine merges it itself, and \
               this project lands by pull request",
            ),
        ),
        (
            LandingRefusal::DocumentUnsquashed,
            s(
                "a document write lands only as a squashed commit, which carries its trailers, \
               and this project lands without squashing",
            ),
        ),
        (
            LandingRefusal::RecordByPullRequest,
            s(
                "a record append lands only where the landing engine merges it itself, and this \
               project lands by pull request",
            ),
        ),
        (
            LandingRefusal::RecordUnsquashed,
            s(
                "a record append lands only as one squashed commit, the one its checks judged, \
               and this project lands without squashing",
            ),
        ),
        // text from elsewhere.
        (LandingRefusal::Relayed { text: s("t") }, s("t")),
    ]
}

#[test]
fn landing_wait_display_and_debug() {
    for (wait, text) in waits() {
        assert_eq!(wait.to_string(), text, "{text}");
        assert_eq!(format!("{wait:?}"), format!("{text:?}"), "{text}");
    }
}

#[test]
fn landing_refusal_display_and_debug() {
    for (refusal, text) in refusals() {
        assert_eq!(refusal.to_string(), text, "{text}");
        assert_eq!(format!("{refusal:?}"), format!("{text:?}"), "{text}");
    }
}

#[test]
fn debug_prints_as_the_string_field_did() {
    let wait = vec![LandingWait::UnsavedEdits];
    assert_eq!(format!("{wait:?}"), r#"["working copy has unsaved edits"]"#);
    let refusals = vec![LandingRefusal::MasterSplit];
    assert_eq!(
        format!("{refusals:?}"),
        r#"["master is split; resolve it first"]"#
    );
}

#[test]
fn constants_are_the_texts() {
    assert_eq!(LandingWait::UnsavedEdits.to_string(), UNSAVED_EDITS);
    assert_eq!(LandingWait::MasterSplit.to_string(), WAITING_MASTER_SPLIT);
    assert_eq!(LandingRefusal::MasterSplit.to_string(), MASTER_IS_SPLIT);
    assert_eq!(LandingEnd::Abandoned.to_string(), LANDING_ABANDONED);
}

#[test]
fn check_failure_display_and_debug() {
    // (case, display, debug)
    let table = [
        (
            CheckFailure::RecordChanged,
            "RECORD_CHANGED",
            "RecordChanged",
        ),
        (
            CheckFailure::DocumentChanged,
            "DOCUMENT_CHANGED",
            "DocumentChanged",
        ),
        (CheckFailure::TooManyLogs, "too many logs", "TooManyLogs"),
        (CheckFailure::Other, "other", "Other"),
    ];
    for (failure, display, debug) in table {
        assert_eq!(failure.to_string(), display);
        assert_eq!(format!("{failure:?}"), debug);
    }
}

#[test]
fn classify_the_message_each_check_writes() {
    // (check, message, expected); each message is the one the check writes today.
    let table = [
        // record_checks.rs unchanged_outcome, changed log.
        (
            "record-unchanged",
            "RECORD_CHANGED: log a changed on main since this append read it; append again on \
             the newer version",
            CheckFailure::RecordChanged,
        ),
        // record_checks.rs unchanged_outcome, base not in main's history.
        (
            "record-unchanged",
            "RECORD_CHANGED: the append read its log at b, which is not in the history of main \
             (m); append again on main",
            CheckFailure::RecordChanged,
        ),
        // document_checks.rs unchanged_outcome, changed document.
        (
            "document-unchanged",
            "DOCUMENT_CHANGED: d changed since this run read it; rerun to build on the newer \
             version",
            CheckFailure::DocumentChanged,
        ),
        // document_checks.rs unchanged_outcome, base not in main's history.
        (
            "document-unchanged",
            "DOCUMENT_CHANGED: the run read its documents at b, which is not in the history of \
             main (m); rerun on main",
            CheckFailure::DocumentChanged,
        ),
        // record_checks.rs confined: too many logs.
        (
            "record-confined",
            "creating log x would make 101 logs; a project has at most 100 logs",
            CheckFailure::TooManyLogs,
        ),
        // The same words from another check are not this failure.
        (
            "records-by-append",
            "creating log x would make 101 logs; a project has at most 100 logs",
            CheckFailure::Other,
        ),
        // record_checks.rs confined: another refusal.
        (
            "record-confined",
            "a: b; a record append adds exactly one line at the end",
            CheckFailure::Other,
        ),
    ];
    for (check, message, expected) in table {
        assert_eq!(
            CheckFailure::classify(check, message),
            expected,
            "{message}"
        );
    }
}

#[test]
fn landing_wait_relayed_decodes_the_three_it_names() {
    // (text, expected decode)
    let table = [
        // Approval round trips.
        (
            "waiting for approval: a; b; run project: approve",
            LandingWait::Approval { pending: s("a; b") },
        ),
        // Without the closing words it is not what the approval wait wrote.
        (
            "waiting for approval: a",
            LandingWait::Relayed {
                text: s("waiting for approval: a"),
            },
        ),
        (UNSAVED_EDITS, LandingWait::UnsavedEdits),
        // Variants it does not name decode as relayed text.
        (
            "sent as pull request #3",
            LandingWait::Relayed {
                text: s("sent as pull request #3"),
            },
        ),
        (
            "waiting: master is split",
            LandingWait::Relayed {
                text: s("waiting: master is split"),
            },
        ),
        ("", LandingWait::Relayed { text: s("") }),
    ];
    for (text, expected) in table {
        assert_eq!(LandingWait::relayed(s(text)), expected, "{text}");
    }
    for (wait, text) in waits() {
        let named = matches!(
            wait,
            LandingWait::Approval { .. } | LandingWait::UnsavedEdits | LandingWait::Relayed { .. }
        );
        let decoded = LandingWait::relayed(text.clone());
        if named {
            // `Relayed { "x: y" }` is the only relayed row here, and it stays relayed.
            assert_eq!(decoded, wait, "{text}");
        } else {
            assert_eq!(
                decoded,
                LandingWait::Relayed { text: text.clone() },
                "{text}"
            );
        }
    }
}

#[test]
fn landing_refusal_relayed_decodes_the_four_it_names() {
    // (text, expected decode)
    let table = [
        (
            "master moved to abc during the landing; land again",
            LandingRefusal::MasterMoved { commit: s("abc") },
        ),
        // The prefix without the ending is other text.
        (
            "master moved to abc",
            LandingRefusal::Relayed {
                text: s("master moved to abc"),
            },
        ),
        (MASTER_IS_SPLIT, LandingRefusal::MasterSplit),
        (
            "record-unchanged: RECORD_CHANGED: log a changed",
            LandingRefusal::Check {
                check: s("record-unchanged"),
                message: s("RECORD_CHANGED: log a changed"),
                failure: CheckFailure::RecordChanged,
            },
        ),
        (
            "record-unchanged: x",
            LandingRefusal::Check {
                check: s("record-unchanged"),
                message: s("x"),
                failure: CheckFailure::Other,
            },
        ),
        (
            "document-unchanged: DOCUMENT_CHANGED: d changed",
            LandingRefusal::Check {
                check: s("document-unchanged"),
                message: s("DOCUMENT_CHANGED: d changed"),
                failure: CheckFailure::DocumentChanged,
            },
        ),
        (
            "record-confined: creating log x would make 101 logs; a project has at most 100 \
             logs",
            LandingRefusal::Check {
                check: s("record-confined"),
                message: s("creating log x would make 101 logs; a project has at most 100 logs"),
                failure: CheckFailure::TooManyLogs,
            },
        ),
        // A first part with spaces is not a check name.
        (
            "move m1 did not land in T: p",
            LandingRefusal::Relayed {
                text: s("move m1 did not land in T: p"),
            },
        ),
        // Variants it does not name decode as relayed text.
        (
            "master is clean",
            LandingRefusal::Relayed {
                text: s("master is clean"),
            },
        ),
    ];
    for (text, expected) in table {
        assert_eq!(LandingRefusal::relayed(s(text)), expected, "{text}");
    }
    for (refusal, text) in refusals() {
        let named = matches!(
            refusal,
            LandingRefusal::MasterMoved { .. }
                | LandingRefusal::MasterSplit
                | LandingRefusal::Check { .. }
                | LandingRefusal::Relayed { .. }
        );
        let decoded = LandingRefusal::relayed(text.clone());
        if named {
            assert_eq!(decoded, refusal, "{text}");
        } else {
            assert_eq!(
                decoded,
                LandingRefusal::Relayed { text: text.clone() },
                "{text}"
            );
        }
    }
}

#[test]
fn landing_end_display_and_debug() {
    // (end, display); the first four are the `Ended` reasons landing.rs event_for builds.
    let table = [
        // event_for: Err(error) => `the landing failed: {error:#}`.
        (
            LandingEnd::Failed { error: s("boom") },
            "the landing failed: boom",
        ),
        // event_for: NoVerdict { reason } => Ended { reason }.
        (
            LandingEnd::NoVerdict(LandingWait::UnsavedEdits),
            "working copy has unsaved edits",
        ),
        // event_for: LandingResult::Abandoned (LANDING_ABANDONED).
        (LandingEnd::Abandoned, "the change was abandoned"),
        // event_for: LandingResult::NotRequested.
        (LandingEnd::NotRequested, "the change was not asked to land"),
        // event_for: Refused { reasons } joined with `; ` by the consumers.
        (LandingEnd::Refused(vec![]), ""),
        (
            LandingEnd::Refused(vec![
                LandingRefusal::MasterSplit,
                LandingRefusal::MasterClean,
            ]),
            "master is split; resolve it first; master is clean",
        ),
    ];
    for (end, display) in table {
        assert_eq!(end.to_string(), display);
    }
    assert_eq!(
        format!("{:?}", LandingEnd::NoVerdict(LandingWait::UnsavedEdits)),
        r#"NoVerdict("working copy has unsaved edits")"#
    );
}

#[test]
fn of_event_for_every_ended_kind_and_refusal() {
    let ended = |end: &LandingEnd| LandingEvent::Ended {
        reason: end.to_string(),
    };
    // (the end the engine emits, the end decoded from its event)
    let table = [
        (
            LandingEnd::Failed { error: s("a: b") },
            LandingEnd::Failed { error: s("a: b") },
        ),
        (LandingEnd::Abandoned, LandingEnd::Abandoned),
        (LandingEnd::NotRequested, LandingEnd::NotRequested),
        (
            LandingEnd::NoVerdict(LandingWait::UnsavedEdits),
            LandingEnd::NoVerdict(LandingWait::UnsavedEdits),
        ),
        (
            LandingEnd::NoVerdict(LandingWait::Approval { pending: s("p") }),
            LandingEnd::NoVerdict(LandingWait::Approval { pending: s("p") }),
        ),
        // A wait the decoder does not name comes back as relayed text.
        (
            LandingEnd::NoVerdict(LandingWait::SentAsPullRequest { number: 4 }),
            LandingEnd::NoVerdict(LandingWait::Relayed {
                text: s("sent as pull request #4"),
            }),
        ),
    ];
    for (end, expected) in table {
        assert_eq!(LandingEnd::of_event(&ended(&end)), Some(expected), "{end}");
    }
    let refused = LandingEvent::Refused {
        reasons: vec![
            s("master is split; resolve it first"),
            s("master moved to c during the landing; land again"),
            s("c: m"),
            s("master is clean"),
        ],
    };
    assert_eq!(
        LandingEnd::of_event(&refused),
        Some(LandingEnd::Refused(vec![
            LandingRefusal::MasterSplit,
            LandingRefusal::MasterMoved { commit: s("c") },
            LandingRefusal::Check {
                check: s("c"),
                message: s("m"),
                failure: CheckFailure::Other,
            },
            LandingRefusal::Relayed {
                text: s("master is clean"),
            },
        ]))
    );
}

#[test]
fn of_event_is_none_while_the_landing_goes_on() {
    let table = [
        LandingEvent::Waiting {
            reason: LandingWait::MasterSplit,
            approvals: 0,
        },
        LandingEvent::Checking,
        LandingEvent::Landed { commit: s("c") },
        LandingEvent::Conflict { files: vec![] },
    ];
    for event in table {
        assert_eq!(LandingEnd::of_event(&event), None, "{event:?}");
    }
}
