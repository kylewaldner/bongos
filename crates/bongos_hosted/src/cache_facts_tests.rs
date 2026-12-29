use std::collections::BTreeMap;

use bongos_forge::{CacheEntry, FakeForge, ForgeError, RepoInfo, RepoRef, TreeBlob};
use bongos_hosted_model::cache_key;
use bongos_project_profile_model::format::Cache;

use crate::cache_facts::{FactResult, cache_facts, cache_facts_with};
use crate::cache_words::{KeyRequest, KeyedCacheRequest, WarmRepository};

const TOKEN: &str = "s3cr3t-repository-token-value";
const ACTIONS_TOKEN: &str = "actions-token-value";

fn request() -> KeyRequest {
    KeyRequest {
        profile: "ci".into(),
        warm: Ok(WarmRepository {
            name: "app".into(),
            url: "https://github.com/owner/app.git".into(),
            token: "APP_TOKEN".into(),
        }),
        caches: vec![KeyedCacheRequest {
            name: "cargo".into(),
            key_files_in: vec!["crates".into()],
            restore: vec!["bongos.ci.cargo.".into()],
            namespace: "bongos.ci.cargo.".into(),
            ..KeyedCacheRequest::default()
        }],
        quota_bytes: 0,
        write_roots: None,
    }
}

fn env() -> impl Fn(&str) -> Option<String> {
    let vars: BTreeMap<&str, &str> =
        BTreeMap::from([("APP_TOKEN", TOKEN), ("GITHUB_TOKEN", ACTIONS_TOKEN)]);
    move |name| vars.get(name).map(|value| value.to_string())
}

fn forge(tree: &[(&str, &str)]) -> std::sync::Arc<FakeForge> {
    let forge = FakeForge::new();
    forge.default_repo_view(Ok(RepoInfo {
        default_branch: "trunk".into(),
        visibility: "private".into(),
        private: true,
        allow_merge_commit: false,
        allow_squash_merge: true,
        allow_rebase_merge: false,
    }));
    forge.set_tree(
        tree.iter()
            .map(|(path, sha)| TreeBlob {
                path: path.to_string(),
                sha: sha.to_string(),
            })
            .collect(),
    );
    forge
}

fn entry(id: u64, key: &str) -> CacheEntry {
    CacheEntry {
        id,
        key: key.into(),
        git_ref: "refs/heads/trunk".into(),
        size_in_bytes: 10,
        created_at: format!("offset-{id}"),
        last_accessed_at: format!("offset-{id}"),
    }
}

fn workflow() -> RepoRef {
    RepoRef::parse("owner/workflows").unwrap()
}

#[test]
fn cache_facts_give_the_key_of_cache_key_and_the_entries_under_the_namespace() {
    let forge = forge(&[("crates/a.rs", "sha-a")]);
    forge.seed_cache(entry(1, "bongos.ci.cargo.one"));
    forge.seed_cache(entry(2, "bongos.ci.cargo.two"));
    forge.seed_cache(entry(3, "bongos.ci.other.three"));
    let rows = cache_facts(forge.as_ref(), &request(), Some(&workflow()), &env());
    let model = Cache {
        name: "cargo".into(),
        key_files_in: vec!["crates".into()],
        ..Cache::default()
    };
    let blobs = BTreeMap::from([("crates/a.rs".to_string(), "sha-a".to_string())]);
    let key = cache_key::cache_key("ci", &model, &blobs).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].cache, "cargo");
    assert_eq!(rows[0].result, FactResult::Found { key, entries: 2 });
}

#[test]
fn cache_facts_name_the_file_and_cache_of_a_missing_key_file() {
    let forge = forge(&[("README.md", "sha-readme")]);
    let rows = cache_facts(forge.as_ref(), &request(), Some(&workflow()), &env());
    let FactResult::MissingFile(text) = &rows[0].result else {
        panic!("{rows:?}");
    };
    assert!(
        text.contains("`cargo`") && text.contains("`crates`"),
        "{text}"
    );
}

#[test]
fn cache_facts_with_an_unset_repository_token_are_unavailable_and_say_which() {
    let forge = forge(&[("crates/a.rs", "sha-a")]);
    let rows = cache_facts(forge.as_ref(), &request(), Some(&workflow()), &|_| None);
    assert_eq!(
        rows[0].result,
        FactResult::Unavailable("repository token `APP_TOKEN` of `app` is not set".into())
    );
}

#[test]
fn cache_facts_of_a_forge_without_a_tree_are_unavailable() {
    let forge = FakeForge::new();
    let rows = cache_facts(forge.as_ref(), &request(), Some(&workflow()), &env());
    assert!(
        matches!(rows[0].result, FactResult::Unavailable(_)),
        "{rows:?}"
    );
}

#[test]
fn cache_facts_without_a_workflow_repository_or_with_a_failed_list_are_unavailable() {
    let forge = forge(&[("crates/a.rs", "sha-a")]);
    let rows = cache_facts(forge.as_ref(), &request(), None, &env());
    assert!(
        matches!(rows[0].result, FactResult::Unavailable(_)),
        "{rows:?}"
    );
    forge.fail_once("caches_list", ForgeError::Unsupported);
    let rows = cache_facts(forge.as_ref(), &request(), Some(&workflow()), &env());
    let FactResult::Unavailable(text) = &rows[0].result else {
        panic!("{rows:?}");
    };
    assert!(text.contains("could not be listed"), "{text}");
}

#[test]
fn cache_facts_never_carry_a_token_value() {
    let forge = forge(&[("README.md", "sha-readme")]);
    let rows = cache_facts(forge.as_ref(), &request(), Some(&workflow()), &env());
    let text = format!("{rows:?}");
    assert!(
        !text.contains(TOKEN) && !text.contains(ACTIONS_TOKEN),
        "{text}"
    );
}

#[test]
fn cache_facts_do_not_run_toolchain_commands_and_say_the_key_is_not_known() {
    let forge = forge(&[("crates/a.rs", "sha-a")]);
    let mut request = request();
    request.caches[0].key_toolchain = vec!["rustc --version".into()];
    let rows = cache_facts(forge.as_ref(), &request, Some(&workflow()), &env());
    let FactResult::Unavailable(text) = &rows[0].result else {
        panic!("{rows:?}");
    };
    assert!(
        text.contains("`cargo`") && text.contains("toolchain not run here"),
        "{text}"
    );
    assert!(!text.contains(TOKEN), "{text}");
    // `cache_facts_with` with no tools is the same.
    let again = cache_facts_with(forge.as_ref(), &request, Some(&workflow()), &env(), None);
    assert_eq!(again, rows);
}

/// The text of the unavailable row when the tree read fails with `text`, the credentials being
/// `values` (the repository token, then the Actions token).
fn unavailable_text(values: &[&str], text: &str) -> String {
    let vars: BTreeMap<&str, &str> = ["APP_TOKEN", "GITHUB_TOKEN"]
        .into_iter()
        .zip(values.iter().copied())
        .collect();
    let env = move |name: &str| vars.get(name).map(|value| value.to_string());
    let forge = forge(&[("crates/a.rs", "sha-a")]);
    forge.fail_once("tree", ForgeError::Other(text.to_string()));
    let rows = cache_facts(forge.as_ref(), &request(), Some(&workflow()), &env);
    let FactResult::Unavailable(text) = &rows[0].result else {
        panic!("{rows:?}");
    };
    text.clone()
}

#[test]
fn cache_facts_hide_a_credential_that_holds_another_in_either_order() {
    for values in [["abc", "abcdef"], ["abcdef", "abc"]] {
        let text = unavailable_text(&values, "boom with xabcdefx");
        assert!(text.contains("x<redacted>x"), "{text}");
        assert!(!text.contains("def"), "{text}");
    }
}

#[test]
fn cache_facts_hide_the_token_rows_of_the_shared_table() {
    let mut ran = 0;
    for case in bongos_redact::cases::CASES
        .iter()
        .filter(|case| case.kind == bongos_redact::cases::Kind::Values)
        .filter(|case| case.name.starts_with("token-") && case.values.len() <= 2)
    {
        let text = unavailable_text(case.values, case.text);
        for hidden in case.hidden {
            assert!(
                !text.contains(hidden),
                "case {}: a hidden string",
                case.name
            );
        }
        ran += 1;
    }
    assert!(ran > 0);
}
