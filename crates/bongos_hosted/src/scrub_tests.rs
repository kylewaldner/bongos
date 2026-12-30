//! Tests of the scrub of printed lines built from a hosted plan. The environment is a map each
//! test passes in; nothing here reads the process's.

use std::collections::BTreeMap;

use bongos_forge::RepoRef;
use bongos_hosted_model::plan::HostedPlan;
use bongos_hosted_model::plan::fixtures::{host_is_project, private_with_host};

use crate::scrub::{SECRET, Scrub, for_alerts, for_plan};

fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

fn scrub_of(plan: &HostedPlan, project: Option<&str>, values: &BTreeMap<String, String>) -> Scrub {
    let project = project.map(|slug| RepoRef::parse(slug).expect("a slug"));
    for_plan(plan, project.as_ref(), |name| values.get(name).cloned())
}

#[test]
fn with_a_workflow_host_every_other_repository_reads_its_number() {
    let plan = private_with_host().build().unwrap();
    let scrub = scrub_of(&plan, Some("owner/project"), &env(&[]));
    let line = "pushed owner/project and owner/app; cloned https://example.com/owner/app.git and \
                git@example.com:owner/project.git; workflows on owner/actions-host at \
                https://example.com/owner/actions-host.git; apply the fix";
    assert_eq!(
        scrub.text(line),
        "pushed <repository 1> and <repository 2>; cloned https://example.com/<repository 2>.git \
         and git@example.com:<repository 1>.git; workflows on owner/actions-host at \
         https://example.com/owner/actions-host.git; apply the fix"
    );
    // The project repository known only by the URL its variable holds.
    let scrub = scrub_of(
        &plan,
        None,
        &env(&[("PROJECT_REPOSITORY", "git@example.com:owner/project.git")]),
    );
    assert_eq!(
        scrub.text("owner/project, owner/app, owner/actions-host"),
        "<repository 1>, <repository 2>, owner/actions-host"
    );
}

#[test]
fn with_the_project_host_unknown_code_repositories_are_still_private() {
    // The project repository hosts the workflows, and is not known: no host form is kept.
    let plan = host_is_project().build().unwrap();
    let scrub = scrub_of(&plan, None, &env(&[]));
    assert_eq!(
        scrub.text("cloned https://example.com/owner/app.git into owner/app"),
        "cloned https://example.com/<repository 1>.git into <repository 1>"
    );
    // Known, it is the host and keeps its name; the code repository is private.
    let scrub = scrub_of(&plan, Some("owner/project"), &env(&[]));
    assert_eq!(
        scrub.text("owner/project and owner/app"),
        "owner/project and <repository 1>"
    );
}

#[test]
fn a_token_value_from_the_environment_reads_secret() {
    let plan = private_with_host().build().unwrap();
    let values = env(&[
        ("APP_TOKEN", "ghp_app123"),
        ("WAKE_TOKEN", "ghp_wake456"),
        ("PROJECT_TOKEN", ""),
    ]);
    let scrub = scrub_of(&plan, Some("owner/project"), &values);
    assert_eq!(
        scrub.text("auth ghp_app123 then ghp_wake456"),
        format!("auth {SECRET} then {SECRET}")
    );
    // A value no variable of the plan holds is kept, and an empty one scrubs nothing.
    let scrub = scrub_of(&plan, None, &env(&[("OTHER", "ghp_other")]));
    assert_eq!(scrub.text("ghp_other here"), "ghp_other here");
}

#[test]
fn the_job_token_in_its_variables_reads_secret() {
    let mut plan = private_with_host().build().unwrap();
    plan.tokens.actions = Some(bongos_hosted_model::JOB_TOKEN.into());
    let values = env(&[
        ("GITHUB_TOKEN", "ghs_job789"),
        ("ACTIONS_API_TOKEN", "ghs_api456"),
    ]);
    let scrub = scrub_of(&plan, None, &values);
    assert_eq!(
        scrub.text("job ghs_job789 api ghs_api456"),
        format!("job {SECRET} api {SECRET}")
    );
}

#[test]
fn without_a_workflow_host_no_name_changes() {
    let scrub = Scrub::new(["ghp_x"], ["owner/project", "owner/app"], None);
    assert_eq!(
        scrub.text("owner/project owner/app ghp_x"),
        format!("owner/project owner/app {SECRET}")
    );
}

#[test]
fn a_line_with_no_secret_and_no_repository_is_unchanged() {
    let plan = private_with_host().build().unwrap();
    let scrub = scrub_of(
        &plan,
        Some("owner/project"),
        &env(&[("APP_TOKEN", "ghp_app123")]),
    );
    let line = "timer environment: done; the lane workflow was written";
    assert_eq!(scrub.text(line), line);
}

#[test]
fn secret_names_stay() {
    let plan = private_with_host().build().unwrap();
    let scrub = scrub_of(
        &plan,
        Some("owner/project"),
        &env(&[("APP_TOKEN", "ghp_app123")]),
    );
    assert_eq!(
        scrub.text("APP_TOKEN=ghp_app123; secrets to add (names only): WAKE_TOKEN, APP_READ_TOKEN"),
        format!("APP_TOKEN={SECRET}; secrets to add (names only): WAKE_TOKEN, APP_READ_TOKEN")
    );
}

#[test]
fn no_plan_passes_lines_unchanged() {
    let values = env(&[("APP_TOKEN", "ghp_app123"), ("PROJECT_TOKEN", "ghp_p")]);
    let line = "owner/app ghp_app123 ghp_p https://example.com/owner/project.git";
    let scrub = scrub_of(&HostedPlan::default(), None, &values);
    assert_eq!(scrub.text(line), line);
    assert_eq!(scrub, Scrub::default());
    assert_eq!(Scrub::default().text(line), line);
}

fn alerts_scrub_of(
    plan: &HostedPlan,
    project: Option<&str>,
    alert_repository: &str,
    values: &BTreeMap<String, String>,
) -> Scrub {
    let project = project.map(|slug| RepoRef::parse(slug).expect("a slug"));
    for_alerts(
        plan,
        project.as_ref(),
        alert_repository,
        Some("ALERTS_TOKEN"),
        |name| values.get(name).cloned(),
    )
}

#[test]
fn for_alerts_every_repository_but_the_alert_repository_reads_its_number() {
    // The workflow host is no exception: only the alert repository keeps its name.
    let plan = private_with_host().build().unwrap();
    let scrub = alerts_scrub_of(&plan, Some("owner/project"), "owner/alerts", &env(&[]));
    assert_eq!(
        scrub.text("owner/project, owner/app, owner/actions-host; issues on owner/alerts"),
        // The plan holds the host's repository before the app's.
        "<repository 1>, <repository 3>, <repository 2>; issues on owner/alerts"
    );
}

#[test]
fn for_alerts_keeps_the_alert_repository_without_a_workflow_host() {
    let plan = host_is_project().build().unwrap();
    let scrub = alerts_scrub_of(&plan, None, "owner/alerts", &env(&[]));
    assert_eq!(
        scrub.text("cloned owner/app; issues on owner/alerts"),
        "cloned <repository 1>; issues on owner/alerts"
    );
    // The project repository known only by the URL its variable holds.
    let values = env(&[("PROJECT_REPOSITORY", "git@example.com:owner/project.git")]);
    let scrub = alerts_scrub_of(&plan, None, "owner/alerts", &values);
    assert_eq!(
        scrub.text("owner/project, owner/app, owner/alerts"),
        "<repository 1>, <repository 2>, owner/alerts"
    );
}

#[test]
fn for_alerts_an_alert_repository_that_is_a_project_repository_keeps_its_name() {
    let plan = private_with_host().build().unwrap();
    let scrub = alerts_scrub_of(&plan, Some("owner/project"), "owner/app", &env(&[]));
    assert_eq!(
        scrub.text("owner/project and owner/app"),
        "<repository 1> and owner/app"
    );
}

#[test]
fn for_alerts_the_plans_secrets_and_the_alert_token_read_secret() {
    let plan = private_with_host().build().unwrap();
    let values = env(&[
        ("APP_TOKEN", "ghp_app123"),
        ("ALERTS_TOKEN", "github_pat_alerts789"),
        ("OTHER", "ghp_other"),
    ]);
    let scrub = alerts_scrub_of(&plan, Some("owner/project"), "owner/alerts", &values);
    assert_eq!(
        scrub.text("ghp_app123 github_pat_alerts789 ghp_other ALERTS_TOKEN"),
        format!("{SECRET} {SECRET} ghp_other ALERTS_TOKEN")
    );
    // An unset or empty alert token scrubs nothing of its own.
    let scrub = alerts_scrub_of(
        &plan,
        Some("owner/project"),
        "owner/alerts",
        &env(&[("ALERTS_TOKEN", "")]),
    );
    assert_eq!(scrub.text("a b"), "a b");
}

#[test]
fn with_secret_adds_the_call_token_and_keeps_the_rest() {
    let plan = private_with_host().build().unwrap();
    let scrub = for_plan(&plan, RepoRef::parse("owner/project").as_ref(), |name| {
        (name == "APP_TOKEN").then(|| "ghp_app123".to_string())
    });
    let token = bongos_forge::Token::new("ghp_call456");
    let extended = scrub.clone().with_secret(&token);
    assert_eq!(
        extended.text("ghp_call456 ghp_app123 owner/project"),
        format!("{SECRET} {SECRET} <repository 1>")
    );
    // A token that is already a secret, or an empty one, changes nothing.
    let again = scrub
        .clone()
        .with_secret(&bongos_forge::Token::new("ghp_app123"));
    assert_eq!(again, scrub);
    assert_eq!(
        scrub.clone().with_secret(&bongos_forge::Token::new("")),
        scrub
    );
}

#[test]
fn a_document_scrubs_repository_names_and_split_secrets_inside_its_strings() {
    let scrub = Scrub::new(["hunter2"], ["owner/app"], Some("owner/host"));
    let document = "id = \"run-7\"\nnote = \"cloned owner/app with hunter\\u0032\"\n";
    let scrubbed = scrub.document(document);
    assert_eq!(
        scrubbed,
        "id = \"run-7\"\nnote = \"cloned <repository 1> with <secret>\"\n"
    );
    assert!(toml::from_str::<toml::Table>(&scrubbed).is_ok());
    // Nothing to scrub: the document stays as written.
    assert_eq!(Scrub::default().document("a = \"\\q\""), "a = \"\\q\"");
}

#[test]
fn debug_of_a_scrub_never_shows_a_secret_value() {
    let scrub = Scrub::new(["hunter2-needle"], ["owner/app"], Some("owner/host"));
    let shown = format!("{scrub:?}");
    assert!(shown.contains("Redactor { values: 1,"), "{shown}");
    assert!(
        !shown.contains("hunter2") && !shown.contains("needle"),
        "{shown}"
    );
}
