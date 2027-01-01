//! The verify words of the headless set up: which record answers for the files, the plan's line,
//! the exit classes and the `--no-wait` flag.

use bongos_hosted::dispatch::VerifyRecord;
use bongos_hosted::verify_wait::VerifyKind;
use bongos_hosted_model::generate::content_hash;

use crate::plan::{Call, PlanVerb, parse_call};
use crate::verify::{exit_class, last_verify_line, record_for_files};

fn files() -> Vec<(String, String)> {
    vec![
        (".github/workflows/a.yml".into(), "name: a\n".into()),
        (".github/workflows/b.yml".into(), "name: b\n".into()),
    ]
}

fn body(nonce: &str, passed: bool, files: &[(String, String)]) -> String {
    toml::to_string(&VerifyRecord {
        nonce: nonce.into(),
        passed,
        contents: files
            .iter()
            .map(|(path, text)| (path.clone(), content_hash(text)))
            .collect(),
        ..VerifyRecord::default()
    })
    .unwrap()
}

#[test]
fn the_plan_line_is_none_yet_without_a_record_of_the_files() {
    let current = Ok(Some(files()));
    assert_eq!(last_verify_line(None, &current), "verify: none yet");
    assert_eq!(
        last_verify_line(Some("not a record ["), &current),
        "verify: none yet"
    );
    // A record of other files is not the last verify of these.
    let other = body("n", true, &[("x.yml".into(), "x\n".into())]);
    assert_eq!(last_verify_line(Some(&other), &current), "verify: none yet");
    // Files not on the host yet: nothing was verified.
    assert_eq!(
        last_verify_line(Some(&other), &Ok(None)),
        "verify: none yet"
    );
}

#[test]
fn the_plan_line_reports_the_last_verify_of_the_current_files() {
    let current = Ok(Some(files()));
    let passed = body("n-1", true, &files());
    assert_eq!(
        last_verify_line(Some(&passed), &current),
        "verify: passed (nonce n-1), it verified the files on the host now"
    );
    let failed = body("n-2", false, &files());
    assert_eq!(
        last_verify_line(Some(&failed), &current),
        "verify: FAILED (nonce n-2), it verified the files on the host now"
    );
    // One file edited since: no longer the verify of the current files.
    let mut edited = files();
    edited[1].1 = "name: b2\n".into();
    assert_eq!(
        last_verify_line(Some(&passed), &Ok(Some(edited))),
        "verify: none yet"
    );
    assert_eq!(
        last_verify_line(None, &Err("offline".into())),
        "verify: unknown, offline"
    );
}

#[test]
fn a_record_answers_only_for_every_one_of_the_files() {
    assert!(record_for_files(&body("n", true, &files()), &files()).is_some());
    // A record of a subset does not cover the files.
    assert!(record_for_files(&body("n", true, &files()[..1]), &files()).is_none());
    // A record before whole-content hashes were kept verifies nothing.
    let old = toml::to_string(&VerifyRecord {
        nonce: "n".into(),
        passed: true,
        ..VerifyRecord::default()
    })
    .unwrap();
    assert!(record_for_files(&old, &files()).is_none());
    // No files, nothing to verify.
    assert!(record_for_files(&body("n", true, &[]), &[]).is_none());
}

#[test]
fn the_wait_ends_in_the_exit_class_of_its_kind() {
    let code = |kind| exit_class(kind).code();
    assert_eq!(code(VerifyKind::Verified { passed: true }), 0);
    assert_eq!(code(VerifyKind::Pending), 5);
    assert_eq!(code(VerifyKind::NotStarted), 5);
    assert_eq!(code(VerifyKind::Verified { passed: false }), 1);
    assert_eq!(code(VerifyKind::DispatchFailed), 1);
    assert_eq!(code(VerifyKind::Failed), 1);
    assert_eq!(code(VerifyKind::Refused), 1);
}

#[test]
fn every_kind_has_its_label() {
    assert_eq!(VerifyKind::Verified { passed: true }.label(), "passed");
    assert_eq!(VerifyKind::Verified { passed: false }.label(), "FAILED");
    assert_eq!(VerifyKind::Pending.label(), "PENDING");
    assert_eq!(VerifyKind::NotStarted.label(), "NOT STARTED");
    assert_eq!(VerifyKind::DispatchFailed.label(), "FAILED");
    assert_eq!(VerifyKind::Failed.label(), "FAILED");
    assert_eq!(VerifyKind::Refused.label(), "REFUSED");
}

#[test]
fn no_wait_is_taken_by_set_up_apply_only() {
    let args = |words: &[&str]| words.iter().map(|w| w.to_string()).collect::<Vec<_>>();
    assert_eq!(
        parse_call(&args(&["set-up", "apply", "--no-wait"])).unwrap(),
        (PlanVerb::SetUp, Call::Apply, true)
    );
    assert_eq!(
        parse_call(&args(&["set-up", "apply"])).unwrap(),
        (PlanVerb::SetUp, Call::Apply, false)
    );
    for wrong in [
        &["set-up", "plan", "--no-wait"][..],
        &["regenerate", "apply", "--no-wait"],
        &["set-up", "apply", "--wait"],
        &["set-up", "--no-wait"],
        &["--no-wait"],
    ] {
        assert_eq!(parse_call(&args(wrong)).unwrap_err().code, 2, "{wrong:?}");
    }
}
