use bongos_project_repo_model::checks::{
    HOSTED_PROTECTED_CHECK, PROTECTED_CHANGES_CHECK, RELEASE_PIN_CHECK,
};
use bongos_project_repo_model::{Author, ChangeMeta};
use futures::executor::block_on;
use tempfile::TempDir;

use crate::test_support::{
    PROJECT_TOML, fixture_definitions, git, land_as, location, new_copy, person, start,
    with_test_rules, with_test_signer, write_definition, writer,
};
use crate::{
    CheckOutcome, LandMode, LandOptions, LandRequest, LandingResult, ProjectRepo, StateApplyHooks,
};

const LOCAL_AT_1: &str = "[authority]\nsystem = \"local\"\nhandoff = 1\n";
const GITHUB_AT_1: &str =
    "[authority]\nsystem = \"github\"\nhandoff = 1\nremote = \"origin\"\nlanding = \"lock\"\n";
const RELEASE: &str = "[release]\nchannel = \"stable\"\n";

/// The fixture project with `extra` added to its `project.toml` on master, and project
/// authority on or off.
fn project_with(root: &TempDir, extra: &str, authority_enabled: bool) -> ProjectRepo {
    let location = location(root);
    let definitions = location.repository.join("definitions");
    for (path, text) in fixture_definitions() {
        let text = if path == "project.toml" {
            format!("{PROJECT_TOML}\n{extra}")
        } else {
            text
        };
        let path = definitions.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    std::fs::create_dir_all(&location.files).unwrap();
    let git = git();
    block_on(async {
        git.init_repo(&location.repository, crate::MAIN_BRANCH)
            .await
            .unwrap();
        git.commit_all(&location.repository, "create", &crate::Identity::default())
            .await
            .unwrap();
    });
    let writer = writer(&location, &StateApplyHooks::new());
    let repo = with_test_rules(with_test_signer(
        ProjectRepo::new(location, git).with_state(crate::StateHandle::Writer(writer)),
    ));
    repo.set_land_options(LandOptions {
        authority_enabled,
        ..LandOptions::default()
    });
    repo
}

/// A change by `author` whose `project.toml` is the fixture's with `extra`, committed in the
/// working copy with `message`; then its checks only, and the outcome of `protected-changes`.
fn outcome_of(repo: &ProjectRepo, author: &Author, extra: &str, message: &str) -> CheckOutcome {
    let copy = new_copy(repo, "amber-otter-0001", author);
    write_definition(&copy, "project.toml", &format!("{PROJECT_TOML}\n{extra}"));
    commit_in(repo, &copy, message);
    checked(repo, &copy, author)
}

fn commit_in(repo: &ProjectRepo, copy: &crate::WorkingCopy, message: &str) {
    block_on(async {
        repo.git().run(&copy.path, &["add", "-A"]).await.unwrap();
        repo.git()
            .run(
                &copy.path,
                &[
                    "-c",
                    "user.name=someone",
                    "-c",
                    "user.email=someone@example.com",
                    "-c",
                    "commit.gpgsign=false",
                    "commit",
                    "-q",
                    "-m",
                    message,
                ],
            )
            .await
            .unwrap();
    });
}

fn checked(repo: &ProjectRepo, copy: &crate::WorkingCopy, author: &Author) -> CheckOutcome {
    checked_check(repo, copy, author, PROTECTED_CHANGES_CHECK)
}

fn checked_check(
    repo: &ProjectRepo,
    copy: &crate::WorkingCopy,
    author: &Author,
    name: &str,
) -> CheckOutcome {
    let result = block_on(land_as(
        repo,
        &copy.change_id,
        LandRequest {
            meta: ChangeMeta::new("check", author.clone()),
            mode: LandMode::CheckOnly,
        },
        start(),
    ))
    .unwrap();
    let LandingResult::Checked { checks, .. } = result else {
        panic!("expected the checks only, got {result:?}");
    };
    checks
        .into_iter()
        .find(|result| result.check == name)
        .unwrap_or_else(|| panic!("{name} ran"))
        .outcome
}

fn refusal(outcome: CheckOutcome) -> String {
    match outcome {
        CheckOutcome::Fail { message, .. } => message,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn handoff(number: u64) -> String {
    format!("hand over\n\nBongos-Handoff: {number}\n")
}

fn github_at(number: u64) -> String {
    format!("[authority]\nsystem = \"github\"\nhandoff = {number}\nremote = \"origin\"\n")
}

#[test]
fn a_workflow_changing_the_authority_is_refused() {
    let root = TempDir::new().unwrap();
    let repo = project_with(&root, LOCAL_AT_1, true);
    let outcome = outcome_of(
        &repo,
        &Author::workflow("rebalance"),
        &github_at(2),
        &handoff(2),
    );
    let message = refusal(outcome);
    assert!(message.contains("only a person"), "{message}");
}

#[test]
fn a_person_handing_off_to_the_next_number_with_the_trailer_is_allowed() {
    let root = TempDir::new().unwrap();
    let repo = project_with(&root, LOCAL_AT_1, true);
    let outcome = outcome_of(&repo, &person(), &github_at(2), &handoff(2));
    assert_eq!(outcome, CheckOutcome::Pass);
}

#[test]
fn a_handoff_that_jumps_two_is_refused() {
    let root = TempDir::new().unwrap();
    let repo = project_with(&root, LOCAL_AT_1, true);
    let outcome = outcome_of(&repo, &person(), &github_at(3), &handoff(3));
    let message = refusal(outcome);
    assert!(message.contains("from 1 to 2, not to 3"), "{message}");
}

#[test]
fn a_peers_claimed_person_changing_the_authority_is_refused() {
    let root = TempDir::new().unwrap();
    let repo = project_with(&root, LOCAL_AT_1, true);
    let claimed: Author = toml::from_str(&toml::to_string(&person()).unwrap()).unwrap();
    let outcome = outcome_of(&repo, &claimed, &github_at(2), &handoff(2));
    let message = refusal(outcome);
    assert!(message.contains("only a person"), "{message}");
}

#[test]
fn a_malformed_authority_table_is_refused_with_its_parse_error() {
    let root = TempDir::new().unwrap();
    let repo = project_with(&root, LOCAL_AT_1, true);
    let outcome = outcome_of(
        &repo,
        &person(),
        "[authority]\nsystem = \"github\"\nhandoff = \"two\"\n",
        &handoff(2),
    );
    let message = refusal(outcome);
    assert!(
        message.contains("`handoff` must be a whole number"),
        "{message}"
    );
}

#[test]
fn a_job_editing_release_is_refused_under_github_and_allowed_under_local() {
    let job = Author::agent("chat 1");
    let edited = "[release]\nchannel = \"beta\"\n";

    let root = TempDir::new().unwrap();
    let github = project_with(&root, &format!("{GITHUB_AT_1}{RELEASE}"), true);
    let outcome = outcome_of(&github, &job, &format!("{GITHUB_AT_1}{edited}"), "edit");
    let message = refusal(outcome);
    assert!(message.contains("[release]"), "{message}");

    let root = TempDir::new().unwrap();
    let local = project_with(&root, &format!("{LOCAL_AT_1}{RELEASE}"), true);
    let outcome = outcome_of(&local, &job, &format!("{LOCAL_AT_1}{edited}"), "edit");
    assert_eq!(outcome, CheckOutcome::Pass);
}

#[test]
fn a_healer_editing_a_gate_key_is_not_refused_by_this_check() {
    let root = TempDir::new().unwrap();
    let base = format!("{GITHUB_AT_1}{RELEASE}[gates]\nreview = \"required\"\n");
    let repo = project_with(&root, &base, true);
    let healer = Author::healer("healer");
    let copy = new_copy(&repo, "amber-otter-0001", &healer);
    write_definition(
        &copy,
        "project.toml",
        &format!("{PROJECT_TOML}\n{GITHUB_AT_1}{RELEASE}[gates]\nreview = \"optional\"\n"),
    );
    write_definition(&copy, "supervision/policy.toml", "pause = true\n");
    commit_in(&repo, &copy, "heal");
    assert_eq!(checked(&repo, &copy, &healer), CheckOutcome::Pass);
}

#[test]
fn an_owners_commit_to_release_is_allowed() {
    let root = TempDir::new().unwrap();
    let repo = project_with(&root, &format!("{GITHUB_AT_1}{RELEASE}"), true);
    let outcome = outcome_of(
        &repo,
        &person(),
        &format!("{GITHUB_AT_1}[release]\nchannel = \"beta\"\n"),
        "ship beta",
    );
    assert_eq!(outcome, CheckOutcome::Pass);
}

#[test]
fn the_release_rule_is_absent_while_project_authority_is_off() {
    let root = TempDir::new().unwrap();
    let repo = project_with(&root, &format!("{GITHUB_AT_1}{RELEASE}"), false);
    let outcome = outcome_of(
        &repo,
        &Author::workflow("release"),
        &format!("{GITHUB_AT_1}[release]\nchannel = \"beta\"\n"),
        "edit",
    );
    assert_eq!(outcome, CheckOutcome::Pass);
}

#[test]
fn a_person_landing_a_jobs_change_to_release_is_refused() {
    let edited = format!("{GITHUB_AT_1}[release]\nchannel = \"beta\"\n");
    for job in [Author::agent("chat 1"), Author::workflow("release")] {
        let root = TempDir::new().unwrap();
        let repo = project_with(&root, &format!("{GITHUB_AT_1}{RELEASE}"), true);
        let copy = new_copy(&repo, "amber-otter-0001", &job);
        write_definition(&copy, "project.toml", &format!("{PROJECT_TOML}\n{edited}"));
        commit_in(&repo, &copy, "edit");
        let message = refusal(checked(&repo, &copy, &person()));
        assert!(message.contains("[release]"), "{job:?}: {message}");
    }
}

#[test]
fn a_handoff_trailer_in_an_older_commit_counts_when_the_newest_has_none() {
    let root = TempDir::new().unwrap();
    let repo = project_with(&root, LOCAL_AT_1, true);
    let copy = new_copy(&repo, "amber-otter-0001", &person());
    write_definition(
        &copy,
        "project.toml",
        &format!("{PROJECT_TOML}\n{}", github_at(2)),
    );
    commit_in(&repo, &copy, &handoff(2));
    std::fs::write(copy.path.join("notes.txt"), "after the handoff\n").unwrap();
    commit_in(&repo, &copy, "tidy up");
    assert_eq!(checked(&repo, &copy, &person()), CheckOutcome::Pass);
}

#[test]
fn a_first_authority_table_needs_a_person_at_handoff_1_with_the_trailer() {
    let root = TempDir::new().unwrap();
    let repo = project_with(&root, "", true);
    let outcome = outcome_of(&repo, &person(), &github_at(1), &handoff(1));
    assert_eq!(outcome, CheckOutcome::Pass);

    let root = TempDir::new().unwrap();
    let repo = project_with(&root, "", true);
    let outcome = outcome_of(&repo, &person(), &github_at(1), "hand over");
    let message = refusal(outcome);
    assert!(message.contains("no Bongos-Handoff trailer"), "{message}");
}

fn pin_outcome(extra: &str) -> CheckOutcome {
    let root = TempDir::new().unwrap();
    let repo = project_with(&root, LOCAL_AT_1, true);
    let author = person();
    let copy = new_copy(&repo, "amber-otter-0001", &author);
    write_definition(
        &copy,
        "project.toml",
        &format!("{PROJECT_TOML}\n{LOCAL_AT_1}{extra}"),
    );
    commit_in(&repo, &copy, "pin");
    checked_check(&repo, &copy, &author, RELEASE_PIN_CHECK)
}

#[test]
fn the_release_pin_check_refuses_a_malformed_pin_by_a_person() {
    let message = refusal(pin_outcome("[release]\nversion = \"v0.4.7\"\n"));
    assert!(message.starts_with("project.toml line "), "{message}");
    assert!(message.contains("v0.4.7"), "{message}");
}

#[test]
fn the_release_pin_check_passes_a_good_pin_and_no_pin() {
    assert_eq!(
        pin_outcome("[release]\nversion = \"0.4.7\"\n"),
        CheckOutcome::Pass
    );
    assert_eq!(pin_outcome(RELEASE), CheckOutcome::Pass);
}

/// The outcome of `hosted-protected` for `author` adding a `[self_healing]` table to the
/// hosted settings file.
fn self_healing_outcome(author: &Author) -> CheckOutcome {
    let root = TempDir::new().unwrap();
    let repo = project_with(&root, GITHUB_AT_1, true);
    let copy = new_copy(&repo, "amber-otter-0001", author);
    write_definition(
        &copy,
        "github/github.toml",
        "schema = 1\n\n[self_healing]\nmax_heals = 3\n",
    );
    commit_in(&repo, &copy, "tune self-healing");
    checked_check(&repo, &copy, author, HOSTED_PROTECTED_CHECK)
}

#[test]
fn a_job_changing_the_self_healing_table_is_refused_by_hosted_protected() {
    let message = refusal(self_healing_outcome(&Author::workflow("ship")));
    assert!(
        message.contains("definitions/github/github.toml"),
        "{message}"
    );
}

#[test]
fn a_job_changing_the_retry_keys_is_refused_by_hosted_protected() {
    let keys = [
        "retries = false",
        "environment_failures = 3",
        "retry_first_delay_minutes = 30",
        "retry_factor = 3",
        "retry_rounds = 2",
        "retry_on_release = false",
        "retry_on_definitions = false",
        "change_rounds = 4",
        "engine_queue = \"engine\"",
    ];
    for key in keys {
        let author = Author::workflow("ship");
        let root = TempDir::new().unwrap();
        let repo = project_with(&root, GITHUB_AT_1, true);
        let copy = new_copy(&repo, "amber-otter-0001", &author);
        write_definition(
            &copy,
            "github/github.toml",
            &format!("schema = 1\n\n[self_healing]\n{key}\n"),
        );
        commit_in(&repo, &copy, "tune retries");
        let message = refusal(checked_check(&repo, &copy, &author, HOSTED_PROTECTED_CHECK));
        assert!(
            message.contains("definitions/github/github.toml"),
            "{key}: {message}"
        );
    }
}

#[test]
fn a_job_changing_the_branch_fix_keys_is_refused_by_hosted_protected() {
    let keys = [
        "branch_fix = true",
        "branch_retries = 5",
        "base_failures = \"pass\"",
        "base_wait_hours = 8",
        "evidence_file_kib = 64",
        "evidence_value_kib = 16",
    ];
    for key in keys {
        let author = Author::workflow("ship");
        let root = TempDir::new().unwrap();
        let repo = project_with(&root, GITHUB_AT_1, true);
        let copy = new_copy(&repo, "amber-otter-0001", &author);
        write_definition(
            &copy,
            "github/github.toml",
            &format!("schema = 1\n\n[self_healing]\n{key}\n"),
        );
        commit_in(&repo, &copy, "tune branch fix");
        let message = refusal(checked_check(&repo, &copy, &author, HOSTED_PROTECTED_CHECK));
        assert!(
            message.contains("definitions/github/github.toml"),
            "{key}: {message}"
        );
    }
}

#[test]
fn a_persons_change_to_the_self_healing_table_is_allowed() {
    assert_eq!(self_healing_outcome(&person()), CheckOutcome::Pass);
}

/// The outcome of `hosted-protected` for `author` adding an `[approvals]` table to the hosted
/// settings file.
fn approvals_outcome(author: &Author) -> CheckOutcome {
    let root = TempDir::new().unwrap();
    let repo = project_with(&root, GITHUB_AT_1, true);
    let copy = new_copy(&repo, "amber-otter-0001", author);
    write_definition(
        &copy,
        "github/github.toml",
        "schema = 1\n\n[approvals]\nunattended = true\n",
    );
    commit_in(&repo, &copy, "turn on unattended approvals");
    checked_check(&repo, &copy, author, HOSTED_PROTECTED_CHECK)
}

#[test]
fn a_job_changing_the_approvals_table_is_refused_by_hosted_protected() {
    let message = refusal(approvals_outcome(&Author::workflow("ship")));
    assert!(
        message.contains("definitions/github/github.toml"),
        "{message}"
    );
}

#[test]
fn a_persons_change_to_the_approvals_table_is_allowed() {
    assert_eq!(approvals_outcome(&person()), CheckOutcome::Pass);
}

/// The outcome of `hosted-protected` for `author` adding an `[alerts]` table to the hosted
/// settings file.
fn alerts_outcome(author: &Author) -> CheckOutcome {
    let root = TempDir::new().unwrap();
    let repo = project_with(&root, GITHUB_AT_1, true);
    let copy = new_copy(&repo, "amber-otter-0001", author);
    write_definition(
        &copy,
        "github/github.toml",
        "schema = 1\n\n[alerts]\nassignees = [\"octocat\"]\n",
    );
    commit_in(&repo, &copy, "tune alerts");
    checked_check(&repo, &copy, author, HOSTED_PROTECTED_CHECK)
}

#[test]
fn a_job_changing_the_alerts_table_is_refused_by_hosted_protected() {
    let message = refusal(alerts_outcome(&Author::workflow("ship")));
    assert!(
        message.contains("definitions/github/github.toml"),
        "{message}"
    );
}

#[test]
fn a_persons_change_to_the_alerts_table_is_allowed() {
    assert_eq!(alerts_outcome(&person()), CheckOutcome::Pass);
}

#[test]
fn a_job_changing_the_release_pin_is_refused_under_github() {
    let job = Author::agent("chat 1");
    let root = TempDir::new().unwrap();
    let base = format!("{GITHUB_AT_1}[release]\nversion = \"0.4.7\"\n");
    let repo = project_with(&root, &base, true);
    let edited = format!("{GITHUB_AT_1}[release]\nversion = \"0.4.8\"\n");
    let message = refusal(outcome_of(&repo, &job, &edited, "bump"));
    assert!(message.contains("[release]"), "{message}");
}
