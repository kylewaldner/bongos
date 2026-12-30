//! Tests of the typed token names. Every lookup is a closure over fixed pairs; nothing here reads
//! the process's environment.

use std::ffi::OsString;

use bongos_project_repo_model::DeclaredRepository;

use crate::Tokens;
use crate::plan::fixtures::private_with_host;
use crate::plan::{HostedPlan, PlanRepository, PlanSecret, SecretHome, SecretRole};
use crate::tokens::{EnvVar, SecretName, TokenRef, TokenRole, TokenSource};

fn lookup<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
    move |name| {
        pairs
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.to_string())
    }
}

fn names(vars: &[EnvVar]) -> Vec<&str> {
    vars.iter().map(EnvVar::as_str).collect()
}

fn secret(name: &str, role: SecretRole) -> PlanSecret {
    PlanSecret {
        name: name.into(),
        role,
        purpose: String::new(),
        scope: String::new(),
        repository: None,
        token: None,
        home: SecretHome::Host,
        in_lane_env: true,
        engine_only: false,
        receivers: Vec::new(),
    }
}

fn repository(name: &str, token: &str, read_token: Option<&str>) -> PlanRepository {
    PlanRepository {
        name: name.into(),
        url: format!("https://example.com/owner/{name}.git"),
        default_branch: None,
        merge_method: "squash".into(),
        merge_is_ship: false,
        deployments: false,
        token: token.into(),
        read_token: read_token.map(str::to_string),
        is_host: false,
        tokens: Vec::new(),
    }
}

/// A plan that names a variable for every role.
fn every_role_plan() -> HostedPlan {
    HostedPlan {
        repositories: vec![
            repository("app", "APP_TOK", Some("APP_READ_TOK")),
            repository("docs", "DOCS_TOK", None),
        ],
        secrets: vec![secret("ALERT_TOK", SecretRole::AlertToken)],
        tokens: Tokens {
            project: Some("PROJECT_TOK".into()),
            project_repository: Some("PROJECT_REPO".into()),
            actions: Some("ACTIONS_TOK".into()),
            wake: Some("WAKE_TOK".into()),
            agent: Some("AGENT_TOK".into()),
        },
        ..HostedPlan::default()
    }
}

#[test]
fn resolve_reads_the_variable_of_each_role() {
    let source = TokenSource::for_plan(&every_role_plan());
    let values = [
        ("PROJECT_TOK", "v-project"),
        ("PROJECT_REPO", "v-project-repository"),
        ("ACTIONS_API_TOKEN", "v-actions"),
        ("WAKE_TOK", "v-wake"),
        ("AGENT_TOK", "v-agent"),
        ("APP_TOK", "v-app"),
        ("APP_READ_TOK", "v-app-read"),
        ("DOCS_TOK", "v-docs"),
        ("ALERT_TOK", "v-alert"),
        // The variable of the Actions secret's name is not where the credential is read.
        ("ACTIONS_TOK", "v-not-read"),
    ];
    let lookup = lookup(&values);
    for (role, expected) in [
        (TokenRole::Project, "v-project"),
        (TokenRole::ProjectRepository, "v-project-repository"),
        (TokenRole::Actions, "v-actions"),
        (TokenRole::Wake, "v-wake"),
        (TokenRole::Agent, "v-agent"),
        (TokenRole::Repository("app".into()), "v-app"),
        (TokenRole::RepositoryRead("app".into()), "v-app-read"),
        (TokenRole::Repository("docs".into()), "v-docs"),
        (TokenRole::Alert, "v-alert"),
    ] {
        let token = source.resolve(&role, &lookup);
        assert_eq!(
            token.as_ref().map(|t| t.expose()),
            Some(expected),
            "{role:?}"
        );
    }
    // A repository with no read token, and one the plan does not declare, have none.
    assert!(
        source
            .resolve(&TokenRole::RepositoryRead("docs".into()), &lookup)
            .is_none()
    );
    assert!(
        source
            .resolve(&TokenRole::Repository("other".into()), &lookup)
            .is_none()
    );
    // The ambient source names only the Actions variables.
    let ambient = TokenSource::ambient();
    assert!(ambient.resolve(&TokenRole::Project, &lookup).is_none());
    assert!(ambient.env_vars(&TokenRole::Wake).is_empty());
    // A role of the plan's secrets maps to the token role, and a profile's secret to none.
    assert_eq!(
        SecretRole::RepositoryToken.token_role(Some("app")),
        Some(TokenRole::Repository("app".into()))
    );
    assert_eq!(
        SecretRole::RepositoryReadToken.token_role(Some("app")),
        Some(TokenRole::RepositoryRead("app".into()))
    );
    assert_eq!(SecretRole::RepositoryToken.token_role(None), None);
    assert_eq!(SecretRole::Profile.token_role(None), None);
    assert_eq!(
        SecretRole::AlertToken.token_role(None),
        Some(TokenRole::Alert)
    );
    assert_eq!(
        SecretRole::ProjectToken.token_role(None),
        Some(TokenRole::Project)
    );
}

#[test]
fn actions_reads_the_api_variable_then_the_job_token_and_skips_empty() {
    let sources = [
        TokenSource::ambient(),
        TokenSource::for_plan(&every_role_plan()),
        TokenSource::for_warm(None),
        TokenSource::for_warm(Some(&TokenRef::from("WARM_TOK"))),
    ];
    for source in &sources {
        assert_eq!(
            names(&source.env_vars(&TokenRole::Actions)),
            ["ACTIONS_API_TOKEN", "GITHUB_TOKEN"]
        );
        let both = [("ACTIONS_API_TOKEN", "api"), ("GITHUB_TOKEN", "job")];
        assert_eq!(
            source
                .resolve(&TokenRole::Actions, &lookup(&both))
                .map(|t| t.expose().to_string()),
            Some("api".to_string())
        );
        let empty_api = [("ACTIONS_API_TOKEN", ""), ("GITHUB_TOKEN", "job")];
        assert_eq!(
            source
                .resolve(&TokenRole::Actions, &lookup(&empty_api))
                .map(|t| t.expose().to_string()),
            Some("job".to_string())
        );
        let unset_api = [("GITHUB_TOKEN", "job")];
        assert_eq!(
            source
                .resolve(&TokenRole::Actions, &lookup(&unset_api))
                .map(|t| t.expose().to_string()),
            Some("job".to_string())
        );
        let none_set = [("ACTIONS_API_TOKEN", ""), ("GITHUB_TOKEN", "")];
        assert!(
            source
                .resolve(&TokenRole::Actions, &lookup(&none_set))
                .is_none()
        );
    }
}

#[test]
fn ambient_secret_variables_are_pinned() {
    assert_eq!(
        names(&TokenSource::ambient().all_secret_vars()),
        ["GITHUB_TOKEN", "ACTIONS_API_TOKEN", "GH_TOKEN"]
    );
    // The warm source lists the repository's token first, then the Actions variables.
    assert_eq!(
        names(&TokenSource::for_warm(Some(&TokenRef::from("WARM_TOK"))).all_secret_vars()),
        ["WARM_TOK", "ACTIONS_API_TOKEN", "GITHUB_TOKEN"]
    );
    assert_eq!(
        names(&TokenSource::for_warm(None).all_secret_vars()),
        ["ACTIONS_API_TOKEN", "GITHUB_TOKEN"]
    );
}

#[test]
fn plan_secret_variables_are_the_plans_secrets_and_the_job_token_variables() {
    // The secrets of the plan, but the project repository's URL, in plan order.
    let plan = private_with_host().build().unwrap();
    assert_eq!(
        names(&TokenSource::for_plan(&plan).all_secret_vars()),
        [
            "PROJECT_TOKEN",
            "ACTIONS_TOKEN",
            "WAKE_TOKEN",
            "HOST_TOKEN",
            "APP_TOKEN",
            "APP_READ_TOKEN",
            "DEPLOY_TOKEN",
        ]
    );
    // With the job's own token as the Actions credential, the plan names no secret for it and
    // its two variables follow.
    let mut fixture = private_with_host();
    fixture.hosted.tokens.actions = Some(crate::JOB_TOKEN.into());
    let plan = fixture.build().unwrap();
    assert!(plan.tokens.actions_uses_job_token());
    assert_eq!(
        names(&TokenSource::for_plan(&plan).all_secret_vars()),
        [
            "PROJECT_TOKEN",
            "WAKE_TOKEN",
            "HOST_TOKEN",
            "APP_TOKEN",
            "APP_READ_TOKEN",
            "DEPLOY_TOKEN",
            "GITHUB_TOKEN",
            "ACTIONS_API_TOKEN",
        ]
    );
    // A plan with no hosted kind names nothing.
    assert!(
        TokenSource::for_plan(&HostedPlan::default())
            .all_secret_vars()
            .is_empty()
    );
}

#[test]
fn a_token_ref_reads_a_set_value_and_skips_an_empty_or_unset_one() {
    let token = TokenRef::from("APP_TOK");
    let os = |value: &'static str| move |_: &str| Some(OsString::from(value));
    assert_eq!(token.read_os(&os("secret")), Some(OsString::from("secret")));
    assert_eq!(token.read_os(&os("")), None);
    assert_eq!(token.read_os(&|_: &str| None), None);
    // Only its own variable is read.
    let other = |name: &str| (name == "OTHER").then(|| OsString::from("secret"));
    assert_eq!(token.read_os(&other), None);
    let values = [("APP_TOK", "v-app"), ("EMPTY", "")];
    let read = lookup(&values);
    assert_eq!(
        token.read(&read).map(|t| t.expose().to_string()),
        Some("v-app".into())
    );
    assert!(TokenRef::from("EMPTY").read(&read).is_none());
    // The name is all a reference holds or prints.
    assert_eq!(token.to_string(), "APP_TOK");
    assert_eq!(format!("{token:?}"), "TokenRef(APP_TOK)");
    assert_eq!(token.env_var(), EnvVar::new("APP_TOK"));
    assert_eq!(SecretName::new("APP_TOK").env_var().as_str(), "APP_TOK");
}

#[test]
fn a_plan_repository_declares_itself_with_both_callers_token_forms() {
    for (token, read_token) in [("APP_TOKEN", Some("APP_READ")), ("", None)] {
        let repository = PlanRepository {
            name: "app".into(),
            url: "https://github.com/o/app.git".into(),
            default_branch: Some("trunk".into()),
            merge_method: "rebase".into(),
            merge_is_ship: false,
            deployments: true,
            token: token.into(),
            read_token: read_token.map(str::to_string),
            is_host: true,
            tokens: Vec::new(),
        };
        let by_hand = DeclaredRepository {
            name: repository.name.clone(),
            url: repository.url.clone(),
            default_branch: repository.default_branch.clone(),
            setup_command: None,
            merge_method: repository.merge_method.clone(),
            merge_is_ship: repository.merge_is_ship,
            deployments: repository.deployments,
            branch_template: None,
            token: Some(repository.token.clone()),
            read_token: repository.read_token.clone(),
            named_tokens: Vec::new(),
        };
        let declared = repository.to_declared();
        // The requirements list names the token as it is, even when it is empty.
        assert_eq!(declared, by_hand);
        // The branch job keeps only a token that names something.
        assert_eq!(
            declared.token.filter(|token| !token.is_empty()),
            Some(token.to_string()).filter(|token| !token.is_empty())
        );
        assert_eq!(repository.token_ref(), TokenRef::new(token));
        assert_eq!(repository.read_token_ref(), read_token.map(TokenRef::new));
    }
}
