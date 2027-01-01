//! Tests of the token grant source: it reads what the project's verified `project.toml` declares,
//! afresh at every call, and answers off while `workflows.scoped_tokens` is off. And of the
//! node's edits: each node of a run gets exactly the token its statement chooses among those the
//! run holds.

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;

use bongos_project_repo_model::RepositoryToken;
use bongos_workflow_model::{Definition, EnvEdit, parse};
use tempfile::TempDir;

use crate::extensions::EngineWiring;
use crate::gate_policy::GateFacts;
use crate::gate_policy_tests::{RUN, set_verified, verified_project};
use crate::repo_access::RepoAccess;
use crate::runtime::RunBinding;
use crate::token_policy::{
    DeclaredRepository, GrantSource, TokenGrant, TokenGrantSource, TokenGrants, TokenRefusal,
    VerifiedTokenGrants, node_edits, node_edits_for, token_in_with_env,
};

/// The value of the `work` token: fake, shaped as a real one.
pub(crate) const WORK_VALUE: &str = "ghp_wrk7Qd2LxN4pV9sB1mZ6cT3yH8fK5jR0aE2u";
/// The value of the `ship` token: fake, shaped as a real one.
pub(crate) const SHIP_VALUE: &str = "ghp_shp3Mv8KcR1nX6tB9qL4wZ2dJ7hF0sY5pA1g";

/// Repository `app` with the default token `work` (secret `WORK_TOKEN`) and the merging token
/// `ship` (secret `SHIP_TOKEN`).
pub(crate) fn app_repository() -> DeclaredRepository {
    let token = |name: &str, secret: &str, merges: bool, default: bool| RepositoryToken {
        name: name.to_string(),
        secret: secret.to_string(),
        purpose: name.to_string(),
        merges,
        default,
    };
    DeclaredRepository {
        name: "app".to_string(),
        url: "https://example.test/o/app.git".to_string(),
        default_branch: None,
        setup_command: None,
        merge_method: "merge".to_string(),
        merge_is_ship: false,
        deployments: false,
        branch_template: None,
        token: Some("WORK_TOKEN".to_string()),
        read_token: None,
        named_tokens: vec![
            token("ship", "SHIP_TOKEN", true, false),
            token("work", "WORK_TOKEN", false, true),
        ],
    }
}

/// The profile's edits: `GH_TOKEN` bound to `work`, `SHIP_PAT` to `ship`, and one more variable.
pub(crate) fn token_edits() -> Vec<EnvEdit> {
    vec![
        EnvEdit::Set {
            name: "CARGO_TERM_COLOR".to_string(),
            value: "never".to_string(),
        },
        EnvEdit::secret(
            "GH_TOKEN".to_string(),
            "WORK_TOKEN".to_string(),
            WORK_VALUE.to_string(),
        ),
        EnvEdit::secret(
            "SHIP_PAT".to_string(),
            "SHIP_TOKEN".to_string(),
            SHIP_VALUE.to_string(),
        ),
    ]
}

/// The facts of a run of `workflow` from the `layer` layer at hash `h1`, in `app`.
pub(crate) fn token_facts(workflow: &str, layer: &str) -> GateFacts {
    GateFacts {
        workflow: workflow.to_string(),
        layer: layer.to_string(),
        definition_hash: "h1".to_string(),
        repository: Some("app".to_string()),
    }
}

/// A grant of `ship` of `app` to `workflow` of `layer` at `hash`.
pub(crate) fn ship_grant(workflow: &str, layer: &str, hash: &str) -> TokenGrant {
    TokenGrant {
        repository: "app".to_string(),
        token: "ship".to_string(),
        workflow: workflow.to_string(),
        layer: layer.to_string(),
        hash: hash.to_string(),
    }
}

/// The grants as read from a project declaring [`app_repository`] and `grants`.
pub(crate) fn read_grants(grants: Vec<TokenGrant>) -> TokenGrants {
    TokenGrants::Read {
        repositories: vec![app_repository()],
        grants,
        source: GrantSource::VerifiedProjectFile,
    }
}

/// The environment `edits` give over an empty one.
pub(crate) fn applied(edits: &[EnvEdit]) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    crate::runner_claude::apply_env_edits(&mut env, edits);
    env
}

const SHIP_PR: &str = r#"
schema = 1
name = "ship PR"
start = "publish"

[nodes.publish]
kind = "program"
script = "publish.py"
routes = [{ to = "wait" }]

[nodes.wait]
kind = "program"
script = "wait.py"
routes = [{ to = "merge" }]

[nodes.merge]
kind = "program"
script = "merge.py"
token = "ship"
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

#[test]
fn node_token_of_ship_pr_with_a_grant_is_ship_at_the_merge_and_work_elsewhere() {
    let root = TempDir::new().unwrap();
    let definition = parse(SHIP_PR).unwrap();
    let mut binding: RunBinding = crate::dispatch_tests::binding(root.path(), "ship PR");
    binding.setup.env = token_edits();
    binding.setup.repositories = vec!["app".to_string()];
    binding.setup.gate = Some(token_facts("ship PR", "shipped"));
    binding.setup.token_grants = read_grants(vec![ship_grant("ship PR", "shipped", "h1")]);
    let wiring = EngineWiring::new();

    for (node, secret, value, other) in [
        ("publish", "WORK_TOKEN", WORK_VALUE, SHIP_VALUE),
        ("wait", "WORK_TOKEN", WORK_VALUE, SHIP_VALUE),
        ("merge", "SHIP_TOKEN", SHIP_VALUE, WORK_VALUE),
    ] {
        let tokens = node_edits_for(&binding, &definition, node, &wiring).unwrap();
        assert_eq!(
            tokens.chosen,
            BTreeMap::from([("app".to_string(), secret.to_string())]),
            "{node}"
        );
        let env = applied(&tokens.edits);
        assert_eq!(
            env.get("GH_TOKEN").map(String::as_str),
            Some(value),
            "{node}"
        );
        assert!(!env.contains_key("SHIP_PAT"), "{node}: {env:?}");
        assert!(
            env.values().all(|seen| !seen.contains(other)),
            "{node} sees the token it did not choose"
        );
        assert_eq!(env["CARGO_TERM_COLOR"], "never", "{node}");
        let token_edits = tokens
            .edits
            .iter()
            .filter(|edit| matches!(edit, EnvEdit::SetSecret { .. }))
            .count();
        assert_eq!(token_edits, 1, "{node}: exactly one token");
    }
}

/// A wiring whose declared repositories with a token are `declared`, which also knows the
/// repositories `names` (declared without a URL or a token) and marks `named` as declaring a
/// `tokens` table.
fn wiring_with(declared: Vec<RepoAccess>, names: &[&str], named: &[&str]) -> EngineWiring {
    let wiring = EngineWiring::new();
    wiring.set_declared(declared);
    wiring.set_ships(names.iter().map(|name| (name.to_string(), true)).collect());
    wiring.set_named(named.iter().map(|name| name.to_string()).collect());
    wiring
}

/// `app` as [`EngineWiring::declared`] gives it: default `WORK_TOKEN`, other `SHIP_TOKEN`.
fn app_access() -> RepoAccess {
    RepoAccess {
        name: "app".to_string(),
        url: "https://example.test/o/app.git".to_string(),
        token: "WORK_TOKEN".to_string(),
        other_tokens: vec!["SHIP_TOKEN".to_string()],
    }
}

#[test]
fn node_token_unread_without_a_statement_keeps_only_the_default() {
    let root = TempDir::new().unwrap();
    let definition = parse(SHIP_PR).unwrap();
    let mut binding: RunBinding = crate::dispatch_tests::binding(root.path(), "ship PR");
    binding.setup.env = token_edits();
    binding.setup.repositories = vec!["app".to_string()];
    binding.setup.gate = Some(token_facts("ship PR", "shipped"));
    binding.setup.token_grants = TokenGrants::Unread("not readable".to_string());
    let wiring = wiring_with(vec![app_access()], &[], &[]);

    let tokens = node_edits_for(&binding, &definition, "publish", &wiring).unwrap();
    let env = applied(&tokens.edits);
    assert_eq!(env.get("GH_TOKEN").map(String::as_str), Some(WORK_VALUE));
    assert!(!env.contains_key("SHIP_PAT"), "{env:?}");
    assert!(env.values().all(|seen| !seen.contains(SHIP_VALUE)));
    assert_eq!(env["CARGO_TERM_COLOR"], "never");
    // A node asking for a token by name is still refused.
    assert!(matches!(
        node_edits_for(&binding, &definition, "merge", &wiring),
        Err(TokenRefusal::Unread { token, .. }) if token == "ship"
    ));
}

/// The shipped workflows whose merge node asks for `ship`.
const SHIPPED_MERGING: [&str; 3] = ["ship-pr", "babysit-pr", "ship-group"];

/// The shipped definition in `dir`.
fn shipped_definition(dir: &str) -> Definition {
    let path = format!("{dir}/{}", bongos_workflow_model::layers::DEFINITION_FILE);
    let file = crate::shipped::FILES
        .iter()
        .find(|file| file.path == path)
        .unwrap_or_else(|| panic!("{path} is not shipped"));
    parse(file.contents).unwrap()
}

/// `app` declared with its one `token` (`WORK_TOKEN`) and no `tokens` table.
fn single_token_access() -> RepoAccess {
    RepoAccess {
        other_tokens: Vec::new(),
        ..app_access()
    }
}

/// A binding of a run of the shipped `dir` in `app` whose grants were not read, with the profile
/// binding `GH_TOKEN` to `WORK_TOKEN`.
fn unread_shipped_binding(root: &std::path::Path, dir: &str) -> RunBinding {
    let mut binding: RunBinding = crate::dispatch_tests::binding(root, dir);
    binding.setup.env = token_edits()
        .into_iter()
        .filter(|edit| !matches!(edit, EnvEdit::SetSecret { secret, .. } if secret == "SHIP_TOKEN"))
        .collect();
    binding.setup.repositories = vec!["app".to_string()];
    binding.setup.gate = Some(token_facts(dir, "shipped"));
    binding.setup.token_grants = TokenGrants::Unread("not readable".to_string());
    binding
}

#[test]
fn node_token_read_shipped_merge_with_a_grant_receives_ship() {
    let root = TempDir::new().unwrap();
    let wiring = EngineWiring::new();
    for dir in SHIPPED_MERGING {
        let definition = shipped_definition(dir);
        let mut binding = unread_shipped_binding(root.path(), dir);
        binding.setup.env = token_edits();
        binding.setup.token_grants = read_grants(vec![ship_grant(dir, "shipped", "h1")]);
        let tokens = node_edits_for(&binding, &definition, "merge", &wiring)
            .unwrap_or_else(|refusal| panic!("{dir}: {refusal}"));
        assert_eq!(
            tokens.chosen,
            BTreeMap::from([("app".to_string(), "SHIP_TOKEN".to_string())]),
            "{dir}"
        );
        let env = applied(&tokens.edits);
        assert_eq!(
            env.get("GH_TOKEN").map(String::as_str),
            Some(SHIP_VALUE),
            "{dir}"
        );
    }
}

#[test]
fn node_token_unread_shipped_merge_of_a_single_token_repository_takes_the_default() {
    let root = TempDir::new().unwrap();
    let wiring = wiring_with(vec![single_token_access()], &[], &[]);
    for dir in SHIPPED_MERGING {
        let definition = shipped_definition(dir);
        let merge = definition.node("merge").expect("a merge node");
        assert_eq!(
            merge.token.as_ref().map(|token| token.value.as_str()),
            Some("ship"),
            "{dir}"
        );
        let binding = unread_shipped_binding(root.path(), dir);
        let tokens = node_edits_for(&binding, &definition, "merge", &wiring)
            .unwrap_or_else(|refusal| panic!("{dir}: {refusal}"));
        assert!(tokens.chosen.is_empty(), "{dir}: {:?}", tokens.chosen);
        let env = applied(&tokens.edits);
        assert_eq!(
            env.get("GH_TOKEN").map(String::as_str),
            Some(WORK_VALUE),
            "{dir}"
        );
        assert_eq!(env["CARGO_TERM_COLOR"], "never", "{dir}");
    }
}

#[test]
fn node_token_unread_shipped_merge_of_a_repository_with_a_tokens_table_is_refused() {
    let root = TempDir::new().unwrap();
    let refused =
        |binding: &RunBinding, definition: &Definition, dir: &str, wiring: &EngineWiring| {
            let refusal = node_edits_for(binding, definition, "merge", wiring).unwrap_err();
            let TokenRefusal::Unread { token, reason, .. } = &refusal else {
                panic!("{dir}: refused as unread: {refusal:?}");
            };
            assert_eq!(token, "ship", "{dir}");
            assert!(reason.contains("not readable"), "{dir}: {reason}");
            assert!(!refusal.to_string().contains(SHIP_VALUE), "{dir}");
        };
    for dir in SHIPPED_MERGING {
        let definition = shipped_definition(dir);
        let binding = unread_shipped_binding(root.path(), dir);
        // `app` declares a `tokens` table with a second token.
        {
            let wiring = wiring_with(vec![app_access()], &[], &[]);
            refused(&binding, &definition, dir, &wiring);
        }
        // `app` declares a `tokens` table holding only its default.
        {
            let wiring = wiring_with(vec![single_token_access()], &[], &["app"]);
            refused(&binding, &definition, dir, &wiring);
        }
        // Another declaration of `app` has a second token. The wiring keeps one entry of a name
        // from the settings, so both are given as the open projects' reads.
        {
            let wiring = EngineWiring::new();
            wiring.set_open_declared(|| vec![single_token_access(), app_access()]);
            refused(&binding, &definition, dir, &wiring);
        }
        // `app` is known only by name (no token or no URL), so its tokens cannot be seen.
        {
            let wiring = wiring_with(Vec::new(), &["app"], &[]);
            refused(&binding, &definition, dir, &wiring);
        }
        // The run's repository is not known.
        {
            let wiring = wiring_with(vec![single_token_access()], &[], &[]);
            let mut binding = unread_shipped_binding(root.path(), dir);
            binding.setup.gate = None;
            refused(&binding, &definition, dir, &wiring);
        }
    }
}

/// The value of a profile's API key: fake.
const API_VALUE: &str = "model-api-key-value-for-tests";

/// [`token_edits`] with a profile-bound API key that is no repository's token.
fn edits_with_an_api_key() -> Vec<EnvEdit> {
    let mut edits = token_edits();
    edits.push(EnvEdit::secret(
        "MODEL_API_KEY".to_string(),
        "MODEL_KEY".to_string(),
        API_VALUE.to_string(),
    ));
    edits
}

/// Asserts the edits of a node whose grants were not read keep the default and the API key and
/// drop the other token.
fn assert_unread_keeps_the_default_and_the_api_key(edits: &[EnvEdit]) {
    let env = applied(edits);
    assert_eq!(env.get("GH_TOKEN").map(String::as_str), Some(WORK_VALUE));
    assert_eq!(
        env.get("MODEL_API_KEY").map(String::as_str),
        Some(API_VALUE)
    );
    assert!(!env.contains_key("SHIP_PAT"), "{env:?}");
    assert!(env.values().all(|seen| !seen.contains(SHIP_VALUE)));
    assert_eq!(env["CARGO_TERM_COLOR"], "never");
}

#[test]
fn node_token_unread_for_an_undeclared_repository_is_refused() {
    // The run's repository (`lib`) is not among the declared ones, so a profile-bound token of it
    // cannot be told from any other secret: the node is refused rather than run with it.
    let mut facts = token_facts("plain", "project");
    facts.repository = Some("lib".to_string());
    let mut edits = edits_with_an_api_key();
    edits.push(EnvEdit::secret(
        "LIB_SHIP_PAT".to_string(),
        "LIB_SHIP_TOKEN".to_string(),
        "lib-ship-value".to_string(),
    ));
    let refusal = node_edits(
        edits,
        &[app_access()],
        &[],
        &[],
        &TokenGrants::Unread("not readable".to_string()),
        Some(&facts),
        None,
        None,
    )
    .unwrap_err();
    let TokenRefusal::Unread {
        workflow, reason, ..
    } = &refusal
    else {
        panic!("refused as unread: {refusal:?}");
    };
    assert_eq!(workflow, "plain");
    assert!(reason.contains("not readable"), "{reason}");
    assert!(reason.contains("repository lib"), "{reason}");
    assert!(!refusal.to_string().contains("lib-ship-value"));
}

#[test]
fn node_token_unread_for_a_repository_declared_without_a_token_is_not_refused() {
    // `lib` is declared (by an open project or the settings) but has no token or no URL, so
    // `declared` leaves it out: nothing of it can leak, so its node runs and keeps the API key.
    let mut facts = token_facts("plain", "project");
    facts.repository = Some("lib".to_string());
    let unread = TokenGrants::Unread("not readable".to_string());
    let names = ["app".to_string(), "lib".to_string()];
    let tokens = node_edits(
        edits_with_an_api_key(),
        &[app_access()],
        &names,
        &[],
        &unread,
        Some(&facts),
        None,
        None,
    )
    .unwrap();
    assert_unread_keeps_the_default_and_the_api_key(&tokens.edits);
    // A repository no declaration names at all is still refused.
    facts.repository = Some("other".to_string());
    assert!(matches!(
        node_edits(
            edits_with_an_api_key(),
            &[app_access()],
            &names,
            &[],
            &unread,
            Some(&facts),
            None,
            None,
        ),
        Err(TokenRefusal::Unread { reason, .. }) if reason.contains("repository other")
    ));
}

#[test]
fn node_token_unread_reads_the_repositories_declared_without_a_token() {
    let root = TempDir::new().unwrap();
    let definition = parse(SHIP_PR).unwrap();
    let mut binding: RunBinding = crate::dispatch_tests::binding(root.path(), "ship PR");
    binding.setup.env = edits_with_an_api_key();
    binding.setup.repositories = vec!["lib".to_string()];
    let mut facts = token_facts("ship PR", "shipped");
    facts.repository = Some("lib".to_string());
    binding.setup.gate = Some(facts);
    binding.setup.token_grants = TokenGrants::Unread("not readable".to_string());
    {
        let wiring = wiring_with(vec![app_access()], &[], &[]);
        assert!(matches!(
            node_edits_for(&binding, &definition, "publish", &wiring),
            Err(TokenRefusal::Unread { reason, .. }) if reason.contains("repository lib")
        ));
    }
    let wiring = wiring_with(vec![app_access()], &["lib"], &[]);
    let tokens = node_edits_for(&binding, &definition, "publish", &wiring).unwrap();
    assert_unread_keeps_the_default_and_the_api_key(&tokens.edits);
}

#[test]
fn node_token_unread_refuses_a_repository_with_named_tokens_and_no_url() {
    let root = TempDir::new().unwrap();
    let definition = parse(SHIP_PR).unwrap();
    let mut binding: RunBinding = crate::dispatch_tests::binding(root.path(), "ship PR");
    binding.setup.env = token_edits();
    binding.setup.repositories = vec!["lib".to_string()];
    let mut facts = token_facts("ship PR", "shipped");
    facts.repository = Some("lib".to_string());
    binding.setup.gate = Some(facts);
    binding.setup.token_grants = TokenGrants::Unread("not readable".to_string());
    {
        let wiring = wiring_with(vec![app_access()], &["lib"], &["lib"]);
        assert!(matches!(
            node_edits_for(&binding, &definition, "publish", &wiring),
            Err(TokenRefusal::Unread { reason, .. }) if reason.contains("repository lib")
        ));
    }
    let wiring = wiring_with(vec![app_access()], &["lib"], &[]);
    assert!(node_edits_for(&binding, &definition, "publish", &wiring).is_ok());
}

#[test]
fn token_in_with_env_names_only_a_token_not_held() {
    let edits = token_edits();
    let read = read_grants(Vec::new());
    let work = BTreeMap::from([("app".to_string(), "WORK_TOKEN".to_string())]);
    let ship = BTreeMap::from([("app".to_string(), "SHIP_TOKEN".to_string())]);
    let check = |name: &str, grants: &TokenGrants, chosen: &BTreeMap<String, String>| {
        token_in_with_env(name, &edits, &[app_access()], grants, chosen)
    };
    let not_ship = Some("token ship of app".to_string());
    assert_eq!(check("SHIP_TOKEN", &read, &work), not_ship);
    assert_eq!(check("SHIP_PAT", &read, &work), not_ship);
    assert_eq!(check("SHIP_TOKEN", &read, &BTreeMap::new()), not_ship);
    assert_eq!(check("SHIP_TOKEN", &read, &ship), None);
    assert_eq!(
        check("WORK_TOKEN", &read, &ship),
        Some("token work of app".to_string())
    );
    assert_eq!(check("WORK_TOKEN", &read, &work), None);
    assert_eq!(check("ORDINARY", &read, &work), None);
    let unread = TokenGrants::Unread("not readable".to_string());
    assert_eq!(
        check("SHIP_PAT", &unread, &BTreeMap::new()),
        Some("token SHIP_TOKEN of app".to_string())
    );
    assert_eq!(check("GH_TOKEN", &unread, &BTreeMap::new()), None);
    assert_eq!(check("SHIP_TOKEN", &TokenGrants::Off, &work), None);
}

#[test]
fn token_in_with_env_names_a_token_of_a_repository_only_another_project_declares() {
    // The run's project declares `app`; `lib` is declared by another open project (or the
    // settings), and its second token is as out of reach as `app`'s.
    let lib = RepoAccess {
        name: "lib".to_string(),
        url: "https://example.test/o/lib.git".to_string(),
        token: "LIB_WORK".to_string(),
        other_tokens: vec!["LIB_SHIP".to_string()],
    };
    let read = read_grants(Vec::new());
    let check = |name: &str| {
        token_in_with_env(
            name,
            &[],
            &[app_access(), lib.clone()],
            &read,
            &BTreeMap::new(),
        )
    };
    assert_eq!(check("LIB_SHIP"), Some("token LIB_SHIP of lib".to_string()));
    assert_eq!(check("LIB_WORK"), None);
    assert_eq!(check("ORDINARY"), None);
}

#[test]
fn node_token_unread_for_a_declared_repository_keeps_unrelated_secrets() {
    // The run's repository (`app`) is declared: an API key is no token of it and is kept, and
    // `app`'s other token is dropped.
    let facts = token_facts("plain", "project");
    let tokens = node_edits(
        edits_with_an_api_key(),
        &[app_access()],
        &[],
        &[],
        &TokenGrants::Unread("not readable".to_string()),
        Some(&facts),
        None,
        None,
    )
    .unwrap();
    assert_unread_keeps_the_default_and_the_api_key(&tokens.edits);
}

#[test]
fn node_token_unread_for_a_run_with_no_repository_drops_other_tokens() {
    let root = TempDir::new().unwrap();
    let definition = parse(SHIP_PR).unwrap();
    let mut binding: RunBinding = crate::dispatch_tests::binding(root.path(), "ship PR");
    binding.setup.env = edits_with_an_api_key();
    binding.setup.repositories = Vec::new();
    binding.setup.gate = None;
    binding.setup.token_grants = TokenGrants::Unread("not readable".to_string());
    let wiring = wiring_with(vec![app_access()], &[], &[]);

    let tokens = node_edits_for(&binding, &definition, "publish", &wiring).unwrap();
    assert_unread_keeps_the_default_and_the_api_key(&tokens.edits);
}

#[test]
fn node_token_unread_for_a_repository_known_only_from_settings_drops_other_tokens() {
    // The settings were read while the project declaring `app` was open; it has closed since, so
    // only the settings' snapshot knows `app`, and it still names its other token.
    let repository = bongos_work::settings::Repository {
        name: "app".to_string(),
        path: String::new(),
        setup_command: None,
        merge_is_ship: false,
        deployments: false,
        branch_template: "{slug}".to_string(),
        worktree_root: None,
        url: Some("https://example.test/o/app.git".to_string()),
        default_branch: None,
        merge_method: Some("merge".to_string()),
        token: Some("WORK_TOKEN".to_string()),
    };
    let snapshot = crate::builtin_run::settings_access(vec![repository], &[app_access()]);
    assert_eq!(snapshot, vec![app_access()]);
    let declared = crate::repo_access::merge_declared(Vec::new(), snapshot);

    let facts = token_facts("plain", "project");
    let tokens = node_edits(
        edits_with_an_api_key(),
        &declared,
        &[],
        &[],
        &TokenGrants::Unread("not readable".to_string()),
        Some(&facts),
        None,
        None,
    )
    .unwrap();
    assert_unread_keeps_the_default_and_the_api_key(&tokens.edits);
}

#[test]
fn node_token_statement_names_the_primary_token_and_a_secondary_takes_its_default() {
    let lib = DeclaredRepository {
        name: "lib".to_string(),
        url: "https://example.test/o/lib.git".to_string(),
        token: Some("LIB_TOKEN".to_string()),
        named_tokens: vec![RepositoryToken {
            name: "read".to_string(),
            secret: "LIB_TOKEN".to_string(),
            purpose: "read".to_string(),
            merges: false,
            default: true,
        }],
        ..app_repository()
    };
    let grants = TokenGrants::Read {
        repositories: vec![app_repository(), lib],
        grants: vec![ship_grant("ship PR", "shipped", "h1")],
        source: GrantSource::VerifiedProjectFile,
    };
    let mut edits = token_edits();
    edits.push(EnvEdit::secret(
        "LIB_PAT".to_string(),
        "LIB_TOKEN".to_string(),
        "lib-value".to_string(),
    ));
    let facts = token_facts("ship PR", "shipped");
    let tokens = node_edits(
        edits,
        &[],
        &[],
        &[],
        &grants,
        Some(&facts),
        None,
        Some("ship"),
    )
    .unwrap();
    assert_eq!(
        tokens.chosen,
        BTreeMap::from([
            ("app".to_string(), "SHIP_TOKEN".to_string()),
            ("lib".to_string(), "LIB_TOKEN".to_string()),
        ])
    );
    let env = applied(&tokens.edits);
    assert_eq!(env.get("GH_TOKEN").map(String::as_str), Some(SHIP_VALUE));
    assert_eq!(env.get("LIB_PAT").map(String::as_str), Some("lib-value"));
    assert!(env.values().all(|seen| !seen.contains(WORK_VALUE)));
}

const PROJECT: &str = r#"schema = 1
title = "P"
repositories = ["app"]

[code_repository.app]
url = "https://h/x.git"

[code_repository.app.tokens.work]
secret = "WORK"
purpose = "push work branches"
default = true

[code_repository.app.tokens.ship]
secret = "SHIP"
purpose = "merge"
merges = true
"#;

const GRANT: &str = r#"
[[token_grants]]
repository = "app"
token = "ship"
workflow = "ship"
layer = "shipped"
hash = "h1"
"#;

#[test]
fn the_verified_source_reads_a_landed_grant_and_sees_it_withdrawn_at_the_next_read() {
    let temp = TempDir::new().unwrap();
    let (projects, writer) = verified_project(temp.path(), &format!("{PROJECT}{GRANT}"));
    let source = VerifiedTokenGrants::new(projects);
    source.enabled().store(true, Ordering::SeqCst);

    let TokenGrants::Read {
        repositories,
        grants,
        source: read_from,
    } = source.grants(RUN)
    else {
        panic!("the landed project.toml is read");
    };
    assert_eq!(read_from, GrantSource::VerifiedProjectFile);
    assert_eq!(repositories.len(), 1);
    assert_eq!(repositories[0].name, "app");
    assert_eq!(repositories[0].tokens().len(), 2);
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0].token, "ship");
    assert_eq!(grants[0].hash, "h1");

    set_verified(&writer, PROJECT);
    let TokenGrants::Read {
        repositories,
        grants,
        ..
    } = source.grants(RUN)
    else {
        panic!("the project.toml without grants is read");
    };
    assert!(grants.is_empty());
    assert_eq!(repositories.len(), 1);
}

#[test]
fn an_unknown_project_reads_unread() {
    let temp = TempDir::new().unwrap();
    let (projects, _writer) = verified_project(temp.path(), &format!("{PROJECT}{GRANT}"));
    let source = VerifiedTokenGrants::new(projects);
    source.enabled().store(true, Ordering::SeqCst);
    match source.grants("another-run") {
        TokenGrants::Unread(why) => assert!(why.contains("another-run"), "{why}"),
        other => panic!("an unknown project is not read: {other:?}"),
    }
}

#[test]
fn the_setting_off_reads_off_and_on_reads_the_grants() {
    let temp = TempDir::new().unwrap();
    let (projects, _writer) = verified_project(temp.path(), &format!("{PROJECT}{GRANT}"));
    let source = VerifiedTokenGrants::new(projects);
    let enabled = source.enabled();
    assert_eq!(source.grants(RUN), TokenGrants::Off);
    enabled.store(true, Ordering::SeqCst);
    assert!(matches!(source.grants(RUN), TokenGrants::Read { .. }));
    enabled.store(false, Ordering::SeqCst);
    assert_eq!(source.grants(RUN), TokenGrants::Off);
}
