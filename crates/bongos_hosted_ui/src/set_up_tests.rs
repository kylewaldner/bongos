use bongos_forge::RepoRef;
use bongos_hosted::set_up::{Outcome, Refusal, Report, Step, Writes};

use crate::set_up::{GitWrites, refusal_text, report_text};

#[test]
fn the_report_buffer_has_one_line_per_step_and_the_secret_names() {
    let report = Report {
        steps: vec![Step {
            name: "timer environment".into(),
            outcome: Outcome::Failed("access denied".into()),
        }],
        pull_request: None,
        missing_secrets: vec!["WAKE_TOKEN".into()],
    };
    assert_eq!(
        report_text(&report),
        "timer environment: FAILED, access denied\nsecrets to add (names only): WAKE_TOKEN\n"
    );
}

#[test]
fn a_refusal_shows_its_reason() {
    assert!(refusal_text(&Refusal::MissingReleaseSource).contains("release_source"));
}

#[test]
fn the_git_writes_that_do_not_exist_yet_say_so() {
    let repo = RepoRef::parse("o/r").unwrap();
    assert!(GitWrites.push_branch(&repo, "main", "b", &[], "m").is_err());
    assert!(GitWrites.land(&[], "m").is_err());
}
