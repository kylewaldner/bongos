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
        other_tokens: Vec::new(),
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
    let app = [access("app", "APP_TOKEN")];
    use_repository_token(&mut env, &app, Some(&app[0]), &BTreeMap::new(), &vars);
    assert_eq!(env["GH_TOKEN"], "repo-token");
    assert!(!env.contains_key("GITHUB_TOKEN"));
    assert_eq!(env["PATH"], "/bin");
}

#[test]
fn a_repository_token_that_is_not_set_gives_no_token() {
    let mut env = BTreeMap::from([("GH_TOKEN".to_string(), "host-token".to_string())]);
    let app = [access("app", "APP_TOKEN")];
    use_repository_token(&mut env, &app, Some(&app[0]), &BTreeMap::new(), &|_| None);
    assert!(!env.contains_key("GH_TOKEN"));
    let mut env = BTreeMap::from([("GH_TOKEN".to_string(), "host-token".to_string())]);
    use_repository_token(&mut env, &app, Some(&app[0]), &BTreeMap::new(), &|_| {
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
    use_repository_token(&mut env, &[], None, &BTreeMap::new(), &|_| {
        Some("never".to_string())
    });
    assert_eq!(env, before);
}

#[test]
fn declared_tokens_with_no_task_repository_strip_the_hosts_tokens() {
    let mut env = BTreeMap::from([
        ("GH_TOKEN".to_string(), "host-token".to_string()),
        ("GITHUB_TOKEN".to_string(), "host-github-token".to_string()),
        ("PATH".to_string(), "/bin".to_string()),
    ]);
    let declared = [access("app", "APP_TOKEN"), access("docs", "DOCS_TOKEN")];
    use_repository_token(&mut env, &declared, None, &BTreeMap::new(), &|_| {
        Some("never".to_string())
    });
    assert!(!env.contains_key("GH_TOKEN"));
    assert!(!env.contains_key("GITHUB_TOKEN"));
    assert_eq!(env["PATH"], "/bin");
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

    assert!(!credential.origin_configured);

    let config = |credential: &GitCredential| {
        let mut env = BTreeMap::from([
            ("GIT_CONFIG_COUNT".to_string(), "1".to_string()),
            ("GIT_CONFIG_KEY_0".to_string(), "core.x".to_string()),
            ("GIT_CONFIG_VALUE_0".to_string(), "y".to_string()),
        ]);
        add_credential_config(&mut env, credential);
        // The token's value is in no entry, only the variable's name.
        assert!(!env.values().any(|value| value == "value"));
        let count: usize = env["GIT_CONFIG_COUNT"].parse().unwrap();
        (1..count)
            .map(|n| {
                (
                    env[&format!("GIT_CONFIG_KEY_{n}")].clone(),
                    env[&format!("GIT_CONFIG_VALUE_{n}")].clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    let entry = |key: &str, value: &str| (key.to_string(), value.to_string());

    // A repository with no `origin` of its own gets no empty reset entry.
    assert_eq!(
        config(&credential),
        [
            entry("remote.origin.url", "https://example.test/app.git"),
            entry("remote.origin.pushurl", "https://example.test/app.git"),
            entry("credential.helper", ""),
            entry("credential.helper", &credential.helper),
        ]
    );

    let configured = GitCredential {
        origin_configured: true,
        ..credential.clone()
    };
    assert_eq!(
        config(&configured),
        [
            entry("remote.origin.url", ""),
            entry("remote.origin.url", "https://example.test/app.git"),
            entry("remote.origin.pushurl", "https://example.test/app.git"),
            entry("credential.helper", ""),
            entry("credential.helper", &credential.helper),
        ]
    );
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

#[allow(clippy::disallowed_methods)]
fn run_git(dir: &Path, env: &BTreeMap<String, String>, args: &[&str]) -> std::process::Output {
    let isolation = bongos_test_support::git::Isolation::new();
    let output = isolation
        .command_in(dir)
        .envs(env)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

#[test]
fn a_push_from_the_node_reaches_only_the_declared_url() {
    let root = tempfile::tempdir().unwrap();
    let none = BTreeMap::new();
    let local = root.path().join("local.git");
    let declared = root.path().join("declared.git");
    for bare in [&local, &declared] {
        std::fs::create_dir(bare).unwrap();
        run_git(bare, &none, &["init", "-q", "--bare"]);
    }
    let tree = root.path().join("tree");
    std::fs::create_dir(&tree).unwrap();
    run_git(&tree, &none, &["init", "-q", "-b", "main"]);
    run_git(
        &tree,
        &none,
        &["remote", "add", "origin", local.to_str().unwrap()],
    );
    run_git(
        &tree,
        &none,
        &["commit", "-q", "--allow-empty", "-m", "one"],
    );

    let mut env = BTreeMap::new();
    let credential = GitCredential {
        url: declared.to_str().unwrap().to_string(),
        helper: String::new(),
        origin_configured: true,
    };
    add_credential_config(&mut env, &credential);
    assert_eq!(origin_url(&tree, &env), credential.url);
    run_git(&tree, &env, &["push", "-q", "origin", "main"]);

    assert!(has_main(&declared));
    assert!(!has_main(&local));
}

#[test]
fn a_node_in_a_repository_with_no_origin_fetches_and_pushes_the_declared_url() {
    let root = tempfile::tempdir().unwrap();
    let none = BTreeMap::new();
    let declared = root.path().join("declared.git");
    std::fs::create_dir(&declared).unwrap();
    run_git(&declared, &none, &["init", "-q", "--bare"]);
    let tree = root.path().join("tree");
    std::fs::create_dir(&tree).unwrap();
    run_git(&tree, &none, &["init", "-q", "-b", "main"]);
    run_git(
        &tree,
        &none,
        &["commit", "-q", "--allow-empty", "-m", "one"],
    );

    let mut env = BTreeMap::new();
    let credential = GitCredential {
        url: declared.to_str().unwrap().to_string(),
        helper: String::new(),
        origin_configured: false,
    };
    add_credential_config(&mut env, &credential);
    // `git remote get-url` knows only remotes of the repository's own files, so ask the URL git
    // resolves for `origin` and the whole list of its values.
    let output = run_git(&tree, &env, &["ls-remote", "--get-url", "origin"]);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        credential.url
    );
    let output = run_git(&tree, &env, &["config", "--get-all", "remote.origin.url"]);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        credential.url
    );
    run_git(&tree, &env, &["push", "-q", "origin", "main"]);
    run_git(&tree, &env, &["fetch", "-q", "origin", "main"]);
    assert!(has_main(&declared));
}

/// `git remote get-url origin` in `dir` with the node's environment `env`.
fn origin_url(dir: &Path, env: &BTreeMap<String, String>) -> String {
    let output = run_git(dir, env, &["remote", "get-url", "origin"]);
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn has_main(bare: &Path) -> bool {
    bongos_test_support::git::Isolation::new()
        .output_in(bare, &["rev-parse", "--verify", "-q", "refs/heads/main"])
        .status
        .success()
}

#[test]
fn a_projects_declaration_wins_over_the_settings_and_the_rest_are_kept() {
    let mut declared_url = access("demo", "DEMO_TOKEN");
    declared_url.url = "https://github.com/acme/demo.git".to_string();
    let merged = crate::repo_access::merge_declared(
        vec![declared_url.clone()],
        vec![access("demo", "OLD_TOKEN"), access("other", "OTHER_TOKEN")],
    );
    assert_eq!(merged, vec![declared_url, access("other", "OTHER_TOKEN")]);
    // With no project open the settings' entries are what is declared.
    assert_eq!(
        crate::repo_access::merge_declared(Vec::new(), vec![access("other", "T")]),
        vec![access("other", "T")]
    );
}

#[test]
fn merge_is_ship_is_the_tasks_own_then_its_repositorys_then_on() {
    use crate::repo_access::ships_on_merge;
    let known = vec![("demo".to_string(), false), ("site".to_string(), true)];
    let named = |name: &str| vec![name.to_string()];
    assert!(!ships_on_merge(&known, &named("demo"), None));
    assert!(ships_on_merge(&known, &named("site"), None));
    // The task's own value wins over its repository's.
    assert!(ships_on_merge(&known, &named("demo"), Some(true)));
    assert!(!ships_on_merge(&known, &named("site"), Some(false)));
    // A repository that is not known ships on merge, the default.
    assert!(ships_on_merge(&known, &named("other"), None));
    // A task that names none is in the only repository known, else ships on merge.
    assert!(!ships_on_merge(&known[..1], &[], None));
    assert!(ships_on_merge(&known, &[], None));
}

#[test]
fn a_runner_thread_reads_the_access_set_before_it_started() {
    let wiring = std::sync::Arc::new(crate::extensions::EngineWiring::new());
    assert!(wiring.declared().is_empty(), "no declared access is empty");
    wiring.set_declared(vec![access("app", "APP_TOKEN")]);
    wiring.set_open_declared(|| vec![access("site", "SITE_TOKEN")]);
    let (sender, receiver) = std::sync::mpsc::channel();
    let runner = wiring.clone();
    let thread = std::thread::spawn(move || {
        sender.send(runner.declared()).unwrap();
    });
    let seen = receiver
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("the runner thread reports what it read");
    thread.join().unwrap();
    assert_eq!(
        seen,
        vec![access("site", "SITE_TOKEN"), access("app", "APP_TOKEN")]
    );
    // A set during the run is seen by the next read.
    wiring.set_declared(Vec::new());
    assert_eq!(wiring.declared(), vec![access("site", "SITE_TOKEN")]);
}

#[test]
fn declared_names_leave_out_a_repository_with_named_tokens_not_declared() {
    use crate::repo_access::names_of;
    let known = vec!["app".to_string(), "lib".to_string(), "site".to_string()];
    let named = vec!["app".to_string(), "lib".to_string()];
    // "app" is declared, so its other tokens are known; "lib" has named tokens and no entry.
    assert_eq!(
        names_of(&[access("app", "T")], known, &named),
        vec!["app".to_string(), "site".to_string()]
    );
}

#[test]
fn the_wirings_declared_names_read_the_open_projects_then_the_settings() {
    let wiring = crate::extensions::EngineWiring::new();
    assert!(wiring.declared_names().is_empty());
    assert!(wiring.declared_with_named_tokens().is_empty());
    wiring.set_declared(vec![access("app", "APP_TOKEN")]);
    wiring.set_ships(vec![("site".to_string(), true), ("lib".to_string(), true)]);
    wiring.set_open_ships(|| vec![("docs".to_string(), false)]);
    wiring.set_named(vec!["lib".to_string()]);
    wiring.set_open_named(|| vec!["docs".to_string()]);
    assert_eq!(
        wiring.declared_with_named_tokens(),
        vec!["docs".to_string(), "lib".to_string()]
    );
    // "docs" and "lib" declare named tokens and have no entry with a token, so they are left out.
    assert_eq!(
        wiring.declared_names(),
        vec!["app".to_string(), "site".to_string()]
    );
}
