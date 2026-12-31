use bongos_checks_model::NoVerdictReason;

use crate::ChecksError as E;
use crate::Refusal;

fn s(text: &str) -> String {
    text.to_string()
}

#[test]
fn pin_checks_error_messages() {
    let cases: Vec<(E, &str)> = vec![
        (
            E::Refused(Refusal::NoChecks { task: s("t1") }),
            "t1 has no checks",
        ),
        (E::NoVerdict(NoVerdictReason::Cancelled), "cancelled"),
        (
            E::NoVerdict(NoVerdictReason::Killed { signal: 9 }),
            "killed by signal 9",
        ),
        (E::NoQueue, "no fix queue is available"),
        (E::NoRegistry, "no flaky.toml in the definitions"),
        (
            E::ProjectNotOpen { project: s("p") },
            "the project p is not open here",
        ),
        (
            E::ProjectStateNotOpen { project: s("p") },
            "the state of the project p is not open",
        ),
        (E::ReadingMaster(s("x")), "reading flaky.toml at master: x"),
        (E::ListingChanges(s("x")), "listing the changes: x"),
        (E::MakingWorkingCopy(s("x")), "making the working copy: x"),
        (
            E::NoWorkingCopy { change_id: s("c") },
            "no working copy of the change c is known",
        ),
        (
            E::CreatingFolder {
                path: s("/a"),
                why: s("w"),
            },
            "creating /a: w",
        ),
        (
            E::WritingFile {
                path: s("/a"),
                why: s("w"),
            },
            "writing /a: w",
        ),
        (
            E::Landing {
                change_id: s("c"),
                why: s("w"),
            },
            "landing the change c: w",
        ),
        (E::Abandoning(s("x")), "abandoning the change: x"),
        (
            E::ReadingPullRequest {
                change_id: s("c"),
                why: s("w"),
            },
            "reading the pull request of c: w",
        ),
        (
            E::MasterMoved {
                tries: 3,
                reason: s("r"),
            },
            "master moved at every landing (3 tries): r",
        ),
        (E::EngineNotRunning, "the checks engine is not running"),
        (E::EngineStopped, "the checks engine stopped"),
        (E::ReadingProofs(s("x")), "reading the flaky proofs: x"),
        (
            E::ReadingRegistry {
                path: s("f"),
                why: s("w"),
            },
            "reading f: w",
        ),
        (E::LandRefused(s("r")), "r"),
        (E::NoFilingQueue, "the filing names no fix queue"),
        (
            E::MasterInvalid {
                line: 4,
                message: s("m"),
            },
            "flaky.toml at master is invalid: line 4: m",
        ),
        (
            E::NoEvidence {
                subject: s("add x"),
            },
            "no evidence is known to add x",
        ),
        (
            E::WritingProof {
                subject: s("add x"),
                why: s("w"),
            },
            "writing the proof to add x: w",
        ),
        (
            E::Failed(anyhow::anyhow!("inner").context("outer")),
            "outer: inner",
        ),
    ];
    for (error, literal) in cases {
        assert_eq!(error.to_string(), literal);
    }
}
