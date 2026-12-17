use std::collections::BTreeMap;
use std::path::Path;

use bongos_workflow_model::EnvEdit;

use crate::repo_access::{
    GitCredential, RepoAccess, add_credential_config, bound_variable, git_credential, task_access,
    use_repository_token,
};

fn access(name: &str, token: &str) -> RepoAccess {
    RepoAccess {
        name: name.to_string(),
        url: format!("https://example.test/{name}.git"),
        token: token.to_string(),
    }
}

fn bound(variable: &str, secret: &str) -> EnvEdit {
    EnvEdit::secret(
        variable.to_string(),
        secret.to_string(),
        "value".to_string(),
    )
}

fn no_remote() -> Option<String> {
    None
}

#[test]
fn the_wait_takes_the_task_repositorys_token_not_the_hosts() {
    let mut env = BTreeMap::from([
        ("PATH".to_string(), "/bin".to_string()),
        ("GH_TOKEN".to_string(), "host-token".to_string()),
        ("GITHUB_TOKEN".to_string(), "host-github-token".to_string()),
    ]);
    let vars = |name: &str| (name == "APP_TOKEN").then(|| "repo-token".to_string());
    use_repository_token(&mut env, Some(&access("app", "APP_TOKEN")), &vars);
    assert_eq!(env["GH_TOKEN"], "repo-token");
    assert!(!env.contains_key("GITHUB_TOKEN"));
    assert_eq!(env["PATH"], "/bin");
}

#[test]
fn a_repository_token_that_is_not_set_gives_no_token() {
    let mut env = BTreeMap::from([("GH_TOKEN".to_string(), "host-token".to_string())]);
    use_repository_token(&mut env, Some(&access("app", "APP_TOKEN")), &|_| None);
    assert!(!env.contains_key("GH_TOKEN"));
    let mut env = BTreeMap::from([("GH_TOKEN".to_string(), "host-token".to_string())]);
    use_repository_token(&mut env, Some(&access("app", "APP_TOKEN")), &|_| {
        Some(String::new())
    });
    assert!(!env.contains_key("GH_TOKEN"));
}

#[test]
fn with_no_declared_token_the_wait_keeps_the_hosts_environment() {
    let mut env = BTreeMap::from([
        ("GH_TOKEN".to_string(), "host-token".to_string()),
        ("GITHUB_TOKEN".to_string(), "host-github-token".to_string()),
    ]);
    let before = env.clone();
    use_repository_token(&mut env, None, &|_| Some("never".to_string()));
    assert_eq!(env, before);
}

#[test]
fn the_task_repository_is_the_first_of_the_task_then_the_remotes_then_the_only_one() {
    let declared = [access("app", "APP_TOKEN"), access("docs", "DOCS_TOKEN")];
    let first = |names: &[&str]| {
        names
            .iter()
            .map(|name| name.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        task_access(&declared, &first(&["docs", "app"]), &no_remote),
        Some(declared[1].clone())
    );
    assert_eq!(task_access(&declared, &first(&["other"]), &no_remote), None);
    let remote = || Some("https://example.test/app.git/".to_string());
    assert_eq!(
        task_access(&declared, &[], &remote),
        Some(declared[0].clone())
    );
    assert_eq!(task_access(&declared, &[], &no_remote), None);
    assert_eq!(
        task_access(&declared[..1], &[], &no_remote),
        Some(declared[0].clone())
    );
    // Nothing declared: the remote is not even asked.
    let never = || -> Option<String> { panic!("asked") };
    assert_eq!(task_access(&[], &[], &never), None);
}

#[test]
fn the_bound_variable_is_the_one_whose_secret_is_the_repositorys_token() {
    let edits = [
        bound("OTHER_PAT", "OTHER_TOKEN"),
        bound("REPO_PAT", "APP_TOKEN"),
    ];
    assert_eq!(bound_variable(&edits, "APP_TOKEN"), Some("REPO_PAT"));
    assert_eq!(bound_variable(&edits, "MISSING"), None);
    assert_eq!(bound_variable(&[], "APP_TOKEN"), None);
}

#[test]
fn a_node_with_no_bound_token_variable_gets_no_credential() {
    let edits = [bound("OTHER_PAT", "OTHER_TOKEN")];
    let access = access("app", "APP_TOKEN");
    assert_eq!(
        git_credential(&access, &edits, Path::new("/bin/bongos-headless")),
        None
    );
}

#[test]
fn the_git_config_names_the_declared_url_and_the_helper_with_the_bound_variable() {
    let access = access("app", "APP_TOKEN");
    let edits = [bound("REPO_PAT", "APP_TOKEN")];
    let credential =
        git_credential(&access, &edits, Path::new("/opt/bongos/bongos-headless")).unwrap();
    assert_eq!(credential.url, "https://example.test/app.git");
    assert_eq!(
        credential.helper,
        "!'/opt/bongos/bongos-headless' --git-credential 'REPO_PAT'"
    );

    let mut env = BTreeMap::from([
        ("GIT_CONFIG_COUNT".to_string(), "1".to_string()),
        ("GIT_CONFIG_KEY_0".to_string(), "core.x".to_string()),
        ("GIT_CONFIG_VALUE_0".to_string(), "y".to_string()),
    ]);
    add_credential_config(&mut env, &credential);
    assert_eq!(env["GIT_CONFIG_COUNT"], "4");
    let entries: Vec<(&str, &str)> = (1..4)
        .map(|n| {
            (
                env[&format!("GIT_CONFIG_KEY_{n}")].as_str(),
                env[&format!("GIT_CONFIG_VALUE_{n}")].as_str(),
            )
        })
        .collect();
    assert_eq!(
        entries,
        [
            ("remote.origin.url", "https://example.test/app.git"),
            ("credential.helper", ""),
            ("credential.helper", credential.helper.as_str()),
        ]
    );
    // The token's value is in no entry, only the variable's name.
    assert!(!env.values().any(|value| value == "value"));
}

#[test]
fn a_variable_name_git_cannot_run_makes_no_credential() {
    let access = access("app", "APP_TOKEN");
    let edits = [bound("BAD NAME", "APP_TOKEN")];
    assert_eq!(
        git_credential(&access, &edits, Path::new("/bin/headless")),
        None::<GitCredential>
    );
}
