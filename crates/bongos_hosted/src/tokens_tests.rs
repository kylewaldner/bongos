//! Tests of the one Actions token rule and of the secret lists built on it. Every lookup is a
//! closure over fixed pairs; nothing here reads the process's environment.

use bongos_forge::CallOptions;
use bongos_hosted_model::plan::fixtures::private_with_host;
use bongos_hosted_model::tokens::{EnvVar, TokenSource};

use crate::cache_words::{KeyRequest, RepositoryFailure, WarmRepository, redacted_vars};
use crate::scrub::plan_secret_vars;
use crate::tokens::{actions_options, actions_token};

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

fn key_request(warm: Result<WarmRepository, RepositoryFailure>) -> KeyRequest {
    KeyRequest {
        profile: "build".into(),
        warm,
        caches: Vec::new(),
        quota_bytes: 0,
        write_roots: None,
    }
}

#[test]
fn every_secret_list_keeps_its_names_in_order() {
    // The scrub of a plan: its secrets but the project repository's URL, in plan order.
    let plan = private_with_host().build().unwrap();
    assert_eq!(
        names(&plan_secret_vars(&plan)),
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
    // With the job token as the Actions credential, its two variables follow.
    let mut fixture = private_with_host();
    fixture.hosted.tokens.actions = Some(bongos_hosted_model::JOB_TOKEN.into());
    let plan = fixture.build().unwrap();
    assert_eq!(
        names(&plan_secret_vars(&plan)),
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
    // The cache words' redaction: the warm repository's token, then the Actions variables.
    let none = key_request(Err(RepositoryFailure::NoWarmRepository {
        profile: "build".into(),
    }));
    assert_eq!(
        names(&redacted_vars(&none)),
        ["ACTIONS_API_TOKEN", "GITHUB_TOKEN"]
    );
    let warm = key_request(Ok(WarmRepository {
        name: "app".into(),
        url: "https://github.com/acme/app".into(),
        token: "APP_TOKEN".into(),
    }));
    assert_eq!(
        names(&redacted_vars(&warm)),
        ["APP_TOKEN", "ACTIONS_API_TOKEN", "GITHUB_TOKEN"]
    );
    // The list scrubbed when no plan names the secrets (set up's fallback and the engine command
    // line's).
    assert_eq!(
        names(&TokenSource::ambient().all_secret_vars()),
        ["GITHUB_TOKEN", "ACTIONS_API_TOKEN", "GH_TOKEN"]
    );
}

#[test]
fn the_actions_options_take_the_actions_token_else_the_job_token() {
    let token = |options: CallOptions| options.token.map(|token| token.expose().to_string());
    let set = [
        ("ACTIONS_API_TOKEN", "v-actions"),
        ("GITHUB_TOKEN", "v-job"),
    ];
    assert_eq!(
        token(actions_options(&lookup(&set))),
        Some("v-actions".into())
    );
    // An empty actions token falls through to the job's own.
    let empty = [("ACTIONS_API_TOKEN", ""), ("GITHUB_TOKEN", "v-job")];
    assert_eq!(
        token(actions_options(&lookup(&empty))),
        Some("v-job".into())
    );
    // Neither set, or both empty: the provider's own sign-in.
    assert_eq!(actions_options(&lookup(&[])), CallOptions::default());
    let blank = [("ACTIONS_API_TOKEN", ""), ("GITHUB_TOKEN", "")];
    assert_eq!(actions_options(&lookup(&blank)), CallOptions::default());
    assert!(actions_token(&lookup(&blank)).is_none());
    // No other variable is read.
    let other = [("GH_TOKEN", "v-gh")];
    assert!(actions_token(&lookup(&other)).is_none());
}

/// The rule the dispatcher's process-environment reader used before it took the shared one: the
/// Actions variable, else the job's, skipping empty values; with neither, the default options.
fn reference_options(env: &dyn Fn(&str) -> Option<String>) -> CallOptions {
    ["ACTIONS_API_TOKEN", "GITHUB_TOKEN"]
        .iter()
        .find_map(|name| env(name).filter(|value| !value.is_empty()))
        .map(|token| CallOptions::with_token(bongos_forge::Token::new(token)))
        .unwrap_or_default()
}

#[test]
fn the_actions_options_agree_with_the_earlier_process_reader_over_every_lookup() {
    let table: [(&[(&str, &str)], Option<&str>); 6] = [
        (&[], None),
        (&[("ACTIONS_API_TOKEN", "v-actions")], Some("v-actions")),
        (&[("GITHUB_TOKEN", "v-job")], Some("v-job")),
        (
            &[
                ("ACTIONS_API_TOKEN", "v-actions"),
                ("GITHUB_TOKEN", "v-job"),
            ],
            Some("v-actions"),
        ),
        (
            &[("ACTIONS_API_TOKEN", ""), ("GITHUB_TOKEN", "v-job")],
            Some("v-job"),
        ),
        (&[("ACTIONS_API_TOKEN", ""), ("GITHUB_TOKEN", "")], None),
    ];
    for (pairs, expected) in table {
        let env = lookup(pairs);
        let options = actions_options(&env);
        assert_eq!(options, reference_options(&env), "{pairs:?}");
        assert_eq!(
            options.token.map(|token| token.expose().to_string()),
            expected.map(str::to_string),
            "{pairs:?}"
        );
    }
    // Neither variable set: the provider's own sign-in.
    assert_eq!(actions_options(&lookup(&[])), CallOptions::default());
}
