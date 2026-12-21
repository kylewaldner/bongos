use bongos_forge::{FakeForge, RepoRef};
use bongos_hosted_model::plan::fixtures::host_is_project;
use bongos_hosted_model::requirements::{Kind, Presence};

use crate::github_words::{
    AUTHORITY_REFUSAL, BRANCH_PROCESS, ENVIRONMENT_NOTE, FINISH_PROCESS, HOST_ONLY, JOB_PROCESS,
    Loaded, VERBS, VERIFY_JOB_PROCESS, answer, requirements_list,
};
use crate::requirements::PresenceOptions;

fn loaded() -> Loaded {
    let fixture = host_is_project();
    Loaded {
        enabled: true,
        plan: fixture.build().unwrap(),
        hosted: fixture.hosted,
        options: PresenceOptions {
            project_repository: RepoRef::parse("owner/project"),
            ..PresenceOptions::default()
        },
        current_hash: Box::new(|_, _| None),
    }
}

fn no_args() -> Vec<String> {
    Vec::new()
}

#[test]
fn every_verb_refuses_under_local_authority_before_reading_anything() {
    let forge = FakeForge::new();
    for verb in VERBS {
        let refusal = answer(
            verb,
            &no_args(),
            true,
            || panic!("{verb} loaded the project under local authority"),
            forge.as_ref(),
        )
        .unwrap_err();
        assert_eq!(refusal.code, 1, "{verb}");
        assert_eq!(refusal.message, AUTHORITY_REFUSAL, "{verb}");
    }
}

#[test]
fn the_refusal_text_is_the_one_the_command_line_promises() {
    assert_eq!(
        AUTHORITY_REFUSAL,
        "hosted lanes need GitHub authority; run project: hand over authority first"
    );
}

#[test]
fn verify_job_says_where_it_runs_without_a_host() {
    let forge = FakeForge::new();
    let refusal = answer(
        "verify-job",
        &no_args(),
        false,
        || Ok(loaded()),
        forge.as_ref(),
    )
    .unwrap_err();
    assert_eq!(refusal.code, 1);
    assert!(
        refusal.message.contains(VERIFY_JOB_PROCESS),
        "{}",
        refusal.message
    );
}

#[test]
fn the_verbs_that_are_not_built_yet_say_so_under_github_authority() {
    // Every verb is built now; verify-job runs as a process mode and says where.
    let forge = FakeForge::new();
    let refusal = answer(
        "verify-job",
        &no_args(),
        false,
        || Ok(loaded()),
        forge.as_ref(),
    )
    .unwrap_err();
    assert_eq!(refusal.code, 1);
    assert!(
        refusal.message.contains(VERIFY_JOB_PROCESS),
        "{}",
        refusal.message
    );
}

#[test]
fn finish_says_where_it_runs_without_a_host() {
    let forge = FakeForge::new();
    let refusal = answer("finish", &no_args(), false, || Ok(loaded()), forge.as_ref()).unwrap_err();
    assert_eq!(refusal.code, 1);
    assert!(
        refusal.message.contains(FINISH_PROCESS),
        "{}",
        refusal.message
    );
}

#[test]
fn dispatch_says_where_it_runs_without_a_host() {
    let forge = FakeForge::new();
    let refusal = answer(
        "dispatch",
        &no_args(),
        false,
        || Ok(loaded()),
        forge.as_ref(),
    )
    .unwrap_err();
    assert_eq!(refusal.code, 1);
    assert_eq!(
        refusal.message,
        format!("github dispatch {}", crate::github_words::DISPATCH_PROCESS)
    );
}

#[test]
fn the_host_verbs_and_job_say_where_they_run_without_a_host() {
    let forge = FakeForge::new();
    for verb in [
        "prepare",
        "give-back",
        "preflight",
        "progress",
        "cancel-check",
        "firing",
    ] {
        let refusal = answer(verb, &no_args(), false, || Ok(loaded()), forge.as_ref()).unwrap_err();
        assert_eq!(refusal.code, 1, "{verb}");
        assert_eq!(refusal.message, format!("github {verb} {HOST_ONLY}"));
    }
    let refusal = answer("job", &no_args(), false, || Ok(loaded()), forge.as_ref()).unwrap_err();
    assert_eq!(refusal.message, format!("github job {JOB_PROCESS}"));
}

#[test]
fn branch_is_a_verb_and_says_where_it_runs_without_a_host() {
    assert!(VERBS.contains(&"branch"));
    let forge = FakeForge::new();
    let refusal = answer("branch", &no_args(), false, || Ok(loaded()), forge.as_ref()).unwrap_err();
    assert_eq!(refusal.code, 1);
    assert_eq!(refusal.message, format!("github branch {BRANCH_PROCESS}"));
    assert!(BRANCH_PROCESS.contains("--request <id> --round <round> --index <index>"));
}

#[test]
fn requirements_json_lists_the_fixture_with_where_keys() {
    let forge = FakeForge::new();
    let text = answer(
        "requirements",
        &["--json".to_string()],
        false,
        || Ok(loaded()),
        forge.as_ref(),
    )
    .unwrap();
    let list: serde_json::Value = serde_json::from_str(&text).unwrap();
    let list = list.as_array().unwrap();
    assert!(!list.is_empty());
    assert!(list.iter().all(|item| item.get("where").is_some()));
    assert!(list.iter().any(|item| item["name"] == "AGENT_TOKEN"));
}

#[test]
fn requirements_text_has_one_block_per_requirement() {
    let forge = FakeForge::new();
    let text = answer(
        "requirements",
        &no_args(),
        false,
        || Ok(loaded()),
        forge.as_ref(),
    )
    .unwrap();
    assert!(text.contains("    where: "));
    assert!(text.contains("AGENT_TOKEN"));
}

#[test]
fn the_timer_environment_is_not_checked_and_says_so() {
    let forge = FakeForge::new();
    let list = requirements_list(&loaded(), forge.as_ref());
    let environment = list
        .iter()
        .find(|requirement| requirement.kind == Kind::Environment)
        .expect("the fixture needs the timer environment");
    assert_eq!(environment.presence, Presence::NotChecked);
    assert!(
        environment
            .notes
            .iter()
            .any(|note| note == ENVIRONMENT_NOTE)
    );
}

#[test]
fn a_gate_rule_whose_workflow_changed_asks_again() {
    let forge = FakeForge::new();
    let mut changed = loaded();
    changed.current_hash = Box::new(|_, _| Some("another hash".to_string()));
    let list = requirements_list(&changed, forge.as_ref());
    let gate = list
        .iter()
        .find(|requirement| requirement.gate.is_some())
        .expect("the fixture has a gate rule");
    assert_eq!(gate.presence, Presence::AsksAgain);
}

#[test]
fn status_names_the_switches_and_caps() {
    let forge = FakeForge::new();
    let text = answer("status", &no_args(), false, || Ok(loaded()), forge.as_ref()).unwrap();
    assert!(text.contains("github lanes: on"));
    assert!(text.contains("dispatch on"));
    assert!(text.contains("cap of implement: 4"));
    let json = answer(
        "status",
        &["--json".to_string()],
        false,
        || Ok(loaded()),
        forge.as_ref(),
    )
    .unwrap();
    let doc: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(doc["caps"]["kind"]["implement"], 4);
}

#[test]
fn an_unknown_argument_is_a_usage_error() {
    let forge = FakeForge::new();
    let refusal = answer(
        "status",
        &["--bogus".to_string()],
        false,
        || Ok(loaded()),
        forge.as_ref(),
    )
    .unwrap_err();
    assert_eq!(refusal.code, 2);
}
