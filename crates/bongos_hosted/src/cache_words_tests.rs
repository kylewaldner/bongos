use std::cell::RefCell;
use std::collections::BTreeMap;

use bongos_forge::{CacheEntry, FakeForge, ForgeCall, ForgeError, RepoInfo, TreeBlob};
use bongos_hosted_model::cache_key;
use bongos_hosted_model::plan::HostedPlan;
use bongos_hosted_model::plan::fixtures::host_is_project;
use bongos_project_profile_model::format::{Cache, CacheBudget};
use bongos_project_profile_model::validate::{Rules, validate};
use serde_json::json;

use crate::cache_place::Kind;
use crate::cache_words::{
    CacheKeys, KeyFailure, KeyRequest, Measured, OUTPUT_ENV, RepositoryFailure, SizeFs, answer_of,
    key_request, keys_from_forge, measure, parse_profile, parse_profile_index_of, parse_profile_of,
    render_outputs, run_answer, run_budget_answer, run_cache_budget, run_cache_fit, run_cache_key,
    run_cache_prune, run_fit_answer, run_prune_answer, whole_seconds,
};

const TOKEN: &str = "s3cr3t-repository-token-value";
const ACTIONS_TOKEN: &str = "actions-token-value";
const DELIMITER: &str = "EOF_TEST";

/// A profile validation accepts: two keyed caches (key folders, a warm writer, no `save`) and a
/// plain one, with the `[warm]` run they need.
const PROFILE: &str = r#"
schema = 1
name = "ci"
[runner]
labels = ["ubuntu-24.04"]
[[cache]]
name = "cargo"
paths = ["{home}/.cargo/registry"]
key_files_in = ["crates", "tools"]
restore_prefixes = ["{cache}", "bongos.ci.old."]
writer = "warm"
[[cache]]
name = "plain"
paths = ["{home}/.plain"]
[[cache]]
name = "npm"
paths = ["{home}/.npm"]
key_files_in = ["web"]
writer = "warm"
keep = 2
[warm]
run = "cargo build"
repository = "app"
every_hours = 6
"#;

const PLAIN_PROFILE: &str = r#"
schema = 1
name = "ci"
[runner]
labels = ["ubuntu-24.04"]
[[cache]]
name = "plain"
paths = ["{home}/.plain"]
"#;

/// The profile, refused by the test when validation finds any problem with it.
fn valid_profile(text: &str) -> bongos_project_profile_model::Profile {
    let profile = bongos_project_profile_model::parse_profile("profile.toml", text).unwrap();
    let problems = validate("profile.toml", &profile, &Rules::with_defaults(Vec::new()));
    assert!(problems.is_empty(), "{problems:?}");
    profile
}

fn plan_of(profile: &str, keyed: bool) -> HostedPlan {
    let mut fixture = host_is_project();
    fixture.profiles = vec![valid_profile(profile)];
    fixture.hosted.cache.keyed = keyed;
    fixture.project = toml::from_str(
        "title = \"x\"\nrepositories = [\"app\"]\n[code_repository.app]\nurl = \"https://github.com/owner/app.git\"\ntoken = \"APP_TOKEN\"\n",
    )
    .unwrap();
    fixture.build().unwrap()
}

fn request() -> KeyRequest {
    key_request(&plan_of(PROFILE, true), "ci")
}

/// The environment of a job: the repository token, the Actions token and the output file.
struct Job {
    vars: BTreeMap<String, String>,
    asked: RefCell<Vec<String>>,
    _dir: tempfile::TempDir,
    output: std::path::PathBuf,
}

impl Job {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("github_output");
        let mut vars = BTreeMap::new();
        vars.insert("APP_TOKEN".to_string(), TOKEN.to_string());
        vars.insert("GITHUB_TOKEN".to_string(), ACTIONS_TOKEN.to_string());
        vars.insert(OUTPUT_ENV.to_string(), output.display().to_string());
        Self {
            vars,
            asked: RefCell::new(Vec::new()),
            _dir: dir,
            output,
        }
    }

    fn lookup(&self) -> impl Fn(&str) -> Option<String> + '_ {
        |name| {
            self.asked.borrow_mut().push(name.to_string());
            self.vars.get(name).cloned()
        }
    }

    fn output(&self) -> String {
        std::fs::read_to_string(&self.output).unwrap_or_default()
    }

    fn run(&self, forge: &FakeForge, request: &KeyRequest) -> (i32, Vec<String>) {
        let mut lines = Vec::new();
        let lookup = self.lookup();
        let code = run_cache_key(forge, request, &lookup, DELIMITER, &mut |line| {
            lines.push(line.to_string())
        });
        (code, lines)
    }

    fn run_answer(&self, forge: &FakeForge, answer: &serde_json::Value) -> (i32, Vec<String>) {
        let mut lines = Vec::new();
        let lookup = self.lookup();
        let code = run_answer(forge, answer, &lookup, DELIMITER, &mut |line| {
            lines.push(line.to_string())
        });
        (code, lines)
    }
}

fn repo_info() -> RepoInfo {
    RepoInfo {
        default_branch: "trunk".into(),
        visibility: "private".into(),
        private: true,
        allow_merge_commit: false,
        allow_squash_merge: true,
        allow_rebase_merge: false,
    }
}

/// The tree of the warm repository: nested files under the key folders, a sibling folder whose
/// name starts like one, and a file at the root.
const TREE: [(&str, &str); 6] = [
    ("README.md", "sha-readme"),
    ("crates/a/src/lib.rs", "sha-a"),
    ("crates/b/Cargo.toml", "sha-b"),
    ("cratesx/other.rs", "sha-other"),
    ("tools/gen.py", "sha-gen"),
    ("web/package-lock.json", "sha-web"),
];

fn tree_of(entries: &[(&str, &str)]) -> Vec<TreeBlob> {
    entries
        .iter()
        .map(|(path, sha)| TreeBlob {
            path: path.to_string(),
            sha: sha.to_string(),
        })
        .collect()
}

/// A forge whose default branch holds [`TREE`].
fn full_forge() -> std::sync::Arc<FakeForge> {
    let forge = FakeForge::new();
    forge.default_repo_view(Ok(repo_info()));
    forge.set_tree(tree_of(&TREE));
    forge
}

/// The key `cache_key::cache_key` gives the cache keyed by `folders` over `entries`.
fn expected_key(cache: &str, folders: &[&str], entries: &[(&str, &str)]) -> String {
    let model = Cache {
        name: cache.into(),
        key_files_in: folders.iter().map(|folder| folder.to_string()).collect(),
        ..Cache::default()
    };
    let blobs = entries
        .iter()
        .map(|(path, sha)| (path.to_string(), sha.to_string()))
        .collect();
    cache_key::cache_key("ci", &model, &blobs).unwrap()
}

fn empty_outputs() -> String {
    format!(
        "key-0=\nrestore-0<<{DELIMITER}\n{DELIMITER}\nkey-1=\nrestore-1<<{DELIMITER}\n{DELIMITER}\n"
    )
}

fn assert_no_secret(job: &Job, lines: &[String]) {
    for secret in [TOKEN, ACTIONS_TOKEN] {
        assert!(!job.output().contains(secret), "{}", job.output());
        assert!(!lines.iter().any(|line| line.contains(secret)), "{lines:?}");
    }
}

#[test]
fn cache_key_request_holds_the_keyed_caches_of_a_valid_profile() {
    let request = request();
    let names: Vec<(&str, &[String])> = request
        .caches
        .iter()
        .map(|cache| (cache.name.as_str(), cache.key_files_in.as_slice()))
        .collect();
    assert_eq!(
        names,
        [
            ("cargo", &["crates".to_string(), "tools".to_string()][..]),
            ("npm", &["web".to_string()][..]),
        ]
    );
    let warm = request.warm.unwrap();
    assert_eq!(warm.name, "app");
    assert_eq!(warm.token, "APP_TOKEN");
}

#[test]
fn cache_key_a_folder_hit_writes_the_key_cache_key_gives() {
    let job = Job::new();
    let forge = full_forge();
    let (code, lines) = job.run(&forge, &request());
    assert_eq!(code, 0);
    let cargo = expected_key("cargo", &["crates", "tools"], &TREE);
    let npm = expected_key("npm", &["web"], &TREE);
    // Every file under the folders, nested ones too; never the sibling `cratesx` or the root.
    assert_eq!(
        cargo,
        cache_key::key(
            "ci",
            "cargo",
            [
                ("crates/a/src/lib.rs", "sha-a"),
                ("crates/b/Cargo.toml", "sha-b"),
                ("tools/gen.py", "sha-gen"),
            ]
        )
    );
    assert_eq!(
        job.output(),
        format!(
            "key-0={cargo}\nrestore-0<<{DELIMITER}\nbongos.ci.cargo.\nbongos.ci.old.\n{DELIMITER}\n\
             key-1={npm}\nrestore-1<<{DELIMITER}\nbongos.ci.npm.\n{DELIMITER}\n"
        )
    );
    assert!(lines.iter().any(|line| line.contains(&cargo)), "{lines:?}");
    assert_no_secret(&job, &lines);
}

#[test]
fn cache_key_the_calls_carry_the_repository_token_and_slug() {
    let job = Job::new();
    let forge = full_forge();
    job.run(&forge, &request());
    let calls: Vec<ForgeCall> = forge.calls();
    let methods: Vec<&str> = calls.iter().map(|call| call.method).collect();
    // One tree for every cache: no call per file or per folder.
    assert_eq!(methods, ["repo_view", "tree"]);
    assert!(calls.iter().all(|call| call.had_token), "{calls:?}");
    assert_eq!(calls[0].args, ["owner/app"]);
    assert_eq!(calls[1].args, ["owner/app", "trunk"]);
    // The token is the warm repository's own; the Actions token is never read.
    let asked = job.asked.borrow();
    assert!(asked.contains(&"APP_TOKEN".to_string()), "{asked:?}");
    assert!(!asked.contains(&"GITHUB_TOKEN".to_string()), "{asked:?}");
}

#[test]
fn cache_key_a_folder_with_no_file_writes_an_empty_key_and_names_cache_and_folder() {
    let job = Job::new();
    let forge = FakeForge::new();
    forge.default_repo_view(Ok(repo_info()));
    let without_web: Vec<(&str, &str)> = TREE
        .iter()
        .copied()
        .filter(|(path, _)| !path.starts_with("web/"))
        .collect();
    forge.set_tree(tree_of(&without_web));
    let (code, lines) = job.run(&forge, &request());
    assert_eq!(code, 0);
    let output = job.output();
    let cargo = expected_key("cargo", &["crates", "tools"], &without_web);
    assert!(output.starts_with(&format!("key-0={cargo}\n")), "{output}");
    assert!(
        output.ends_with(&format!("key-1=\nrestore-1<<{DELIMITER}\n{DELIMITER}\n")),
        "{output}"
    );
    let message = cache_key::KeyError::MissingFile {
        cache: "npm".into(),
        file: "web".into(),
    }
    .to_string();
    assert!(
        lines
            .iter()
            .any(|line| line.contains("key-1 is empty") && line.contains(&message)),
        "{lines:?}"
    );
    assert_no_secret(&job, &lines);
}

#[test]
fn cache_key_a_tree_that_fails_once_writes_empty_keys_and_a_log_line() {
    let job = Job::new();
    let forge = full_forge();
    forge.fail_once("tree", ForgeError::Other(format!("boom with {TOKEN}")));
    let (code, lines) = job.run(&forge, &request());
    assert_eq!(code, 0);
    assert_eq!(job.output(), empty_outputs());
    assert!(
        lines.iter().any(|line| line.contains("cache `cargo`")
            && line.contains("the tree of `app` could not be read")),
        "{lines:?}"
    );
    assert_no_secret(&job, &lines);
    // The failure was the call's own: the next run reads the tree.
    let again = Job::new();
    again.run(&forge, &request());
    assert!(
        again.output().starts_with("key-0=bongos.ci.cargo."),
        "{}",
        again.output()
    );
}

#[test]
fn cache_key_a_truncated_tree_writes_empty_keys_and_says_truncated() {
    let job = Job::new();
    let forge = full_forge();
    forge.set_tree_truncated(true);
    let (code, lines) = job.run(&forge, &request());
    assert_eq!(code, 0);
    assert_eq!(job.output(), empty_outputs());
    assert!(
        lines
            .iter()
            .any(|line| line.contains("cache `npm`") && line.contains("truncated")),
        "{lines:?}"
    );
    assert_no_secret(&job, &lines);
}

#[test]
fn cache_key_an_unset_token_writes_empty_keys_and_names_the_variable() {
    for value in [None, Some("")] {
        let mut job = Job::new();
        match value {
            None => job.vars.remove("APP_TOKEN"),
            Some(empty) => job.vars.insert("APP_TOKEN".into(), empty.into()),
        };
        let forge = FakeForge::new();
        let (code, lines) = job.run(&forge, &request());
        assert_eq!(code, 0);
        assert!(forge.calls().is_empty(), "{:?}", forge.calls());
        assert_eq!(job.output(), empty_outputs());
        assert!(
            lines.iter().any(|line| line.contains("cache `cargo`")
                && line.contains("repository token `APP_TOKEN` of `app` is not set")),
            "{lines:?}"
        );
        assert_no_secret(&job, &lines);
    }
}

#[test]
fn cache_key_a_failed_repo_view_writes_empty_keys_and_a_log_line() {
    let job = Job::new();
    let forge = FakeForge::new();
    forge.push_repo_view(Err(ForgeError::Other(format!("boom with {TOKEN}"))));
    let (code, lines) = job.run(&forge, &request());
    assert_eq!(code, 0);
    assert_eq!(job.output(), empty_outputs());
    assert!(
        lines.iter().any(|line| line.contains("cache `cargo`")
            && line.contains("the default branch of `app` could not be read")),
        "{lines:?}"
    );
    assert!(
        forge.calls().iter().all(|call| call.method == "repo_view"),
        "{:?}",
        forge.calls()
    );
    assert_no_secret(&job, &lines);
}

#[test]
fn cache_key_no_warm_repository_writes_empty_keys_and_says_why() {
    let job = Job::new();
    let mut request = request();
    request.warm = Err(RepositoryFailure::UnknownRepository {
        repository: "gone".into(),
    });
    let forge = FakeForge::new();
    let (code, lines) = job.run(&forge, &request);
    assert_eq!(code, 0);
    assert!(forge.calls().is_empty());
    assert_eq!(job.output(), empty_outputs());
    assert!(
        lines
            .iter()
            .any(|line| line.contains("warm repository `gone` is not declared")),
        "{lines:?}"
    );
}

#[test]
fn cache_key_a_profile_with_no_keyed_cache_writes_nothing() {
    let job = Job::new();
    let forge = FakeForge::new();
    let request = key_request(&plan_of(PLAIN_PROFILE, false), "ci");
    let (code, lines) = job.run(&forge, &request);
    assert_eq!(code, 0);
    assert!(!job.output.exists());
    assert!(forge.calls().is_empty());
    assert!(
        lines.iter().any(|line| line.contains("no keyed cache")),
        "{lines:?}"
    );
}

#[test]
fn cache_key_outputs_are_appended_after_what_the_file_holds() {
    let job = Job::new();
    std::fs::write(&job.output, "earlier=1\n").unwrap();
    job.run(&full_forge(), &request());
    let output = job.output();
    assert!(
        output.starts_with("earlier=1\nkey-0=bongos.ci.cargo."),
        "{output}"
    );
}

#[test]
fn cache_key_keys_from_forge_names_each_keyed_cache_by_index() {
    let job = Job::new();
    let lookup = job.lookup();
    let outcomes = keys_from_forge(full_forge().as_ref(), &request(), &lookup);
    let names: Vec<(usize, &str)> = outcomes
        .iter()
        .map(|outcome| (outcome.index, outcome.cache.as_str()))
        .collect();
    assert_eq!(names, [(0, "cargo"), (1, "npm")]);
    assert!(outcomes.iter().all(|outcome| outcome.keys.is_ok()));
}

#[test]
fn cache_key_the_host_answer_gives_the_same_outputs_as_the_request() {
    let plan = plan_of(PROFILE, true);
    let direct = Job::new();
    direct.run(&full_forge(), &key_request(&plan, "ci"));
    let answered = Job::new();
    let answer = answer_of(Ok(&plan), "ci", 10);
    let (code, lines) = answered.run_answer(&full_forge(), &answer);
    assert_eq!(code, 0);
    assert_eq!(answered.output(), direct.output());
    assert!(!answer.to_string().contains(TOKEN));
    assert_no_secret(&answered, &lines);
}

#[test]
fn cache_key_a_plan_that_does_not_load_writes_nothing_and_exits_zero() {
    let job = Job::new();
    let forge = FakeForge::new();
    let answer = answer_of(Err(&"profile.toml: bad".to_string()), "ci", 10);
    let (code, lines) = job.run_answer(&forge, &answer);
    assert_eq!(code, 0);
    assert!(!job.output.exists());
    assert!(forge.calls().is_empty());
    assert!(
        lines
            .iter()
            .any(|line| line.contains("plan could not be loaded")
                && line.contains("profile.toml: bad")),
        "{lines:?}"
    );
    // An answer of another version is the same: a line, nothing written, exit 0.
    for answer in [json!({ "request": 3 }), json!({})] {
        let job = Job::new();
        let (code, lines) = job.run_answer(&forge, &answer);
        assert_eq!(code, 0);
        assert!(!job.output.exists());
        assert!(
            lines.iter().any(|line| line.contains("nothing written")),
            "{lines:?}"
        );
    }
}

#[test]
fn cache_key_render_lengthens_a_delimiter_a_value_holds() {
    let outcome = crate::cache_words::KeyedOutcome {
        index: 0,
        cache: "c".into(),
        keys: Ok(CacheKeys {
            key: "k".into(),
            restore: vec![format!("x{DELIMITER}")],
        }),
    };
    let text = render_outputs(&[outcome], DELIMITER);
    assert_eq!(
        text,
        format!("key-0=k\nrestore-0<<{DELIMITER}_\nx{DELIMITER}\n{DELIMITER}_\n")
    );
    let failed = crate::cache_words::KeyedOutcome {
        index: 3,
        cache: "c".into(),
        keys: Err(KeyFailure::Tree {
            repository: "app".into(),
            error: "offline".into(),
        }),
    };
    assert_eq!(render_outputs(&[failed], "D"), "key-3=\nrestore-3<<D\nD\n");
}

#[test]
fn cache_key_parse_profile_needs_a_profile() {
    assert_eq!(
        parse_profile(&["--profile".into(), "ci".into()]),
        Ok("ci".to_string())
    );
    assert!(parse_profile(&[]).unwrap_err().contains("--profile"));
    assert!(
        parse_profile(&["--nope".into()])
            .unwrap_err()
            .contains("unknown argument --nope")
    );
}

/// A job that also knows the repository the workflows run in.
fn actions_job() -> Job {
    let mut job = Job::new();
    job.vars
        .insert("GITHUB_REPOSITORY".to_string(), "owner/app".to_string());
    job
}

/// One entry of the Actions cache, created on day `id` of a fixed month.
fn entry(id: u64, key: String, size: u64) -> CacheEntry {
    CacheEntry {
        id,
        key,
        git_ref: "refs/heads/trunk".into(),
        size_in_bytes: size,
        created_at: format!("2026-01-{id:02}T00:00:00Z"),
        last_accessed_at: format!("2026-01-{id:02}T00:00:00Z"),
    }
}

fn versioned(cache: &str, id: u64) -> String {
    format!("bongos.ci.{cache}.{id:032x}")
}

fn cargo_key() -> String {
    expected_key("cargo", &["crates", "tools"], &TREE)
}

fn npm_key() -> String {
    expected_key("npm", &["web"], &TREE)
}

/// The forge of [`full_forge`] holding five cargo entries (the newest is the current key), four
/// npm entries (the newest is the current key) and a foreign entry.
fn forge_with_entries() -> std::sync::Arc<FakeForge> {
    let forge = full_forge();
    for id in 1..=4 {
        forge.seed_cache(entry(id, versioned("cargo", id), 10));
    }
    forge.seed_cache(entry(5, cargo_key(), 10));
    for id in 11..=13 {
        forge.seed_cache(entry(id, versioned("npm", id), 10));
    }
    forge.seed_cache(entry(14, npm_key(), 10));
    forge.seed_cache(entry(99, "setup-node-linux-npm-abc".into(), 10));
    forge
}

fn ids(forge: &FakeForge) -> Vec<u64> {
    let call = bongos_forge::CallOptions::default();
    let slug = bongos_forge::RepoRef::parse("owner/app").unwrap();
    let mut ids: Vec<u64> = bongos_forge::Forge::caches_list(forge, &call, &slug, "")
        .unwrap()
        .iter()
        .map(|entry| entry.id)
        .collect();
    ids.sort_unstable();
    ids
}

fn prune(job: &Job, forge: &FakeForge) -> (i32, Vec<String>) {
    let mut lines = Vec::new();
    let lookup = job.lookup();
    let code = run_cache_prune(forge, &request(), &lookup, &mut |line| {
        lines.push(line.to_string())
    });
    (code, lines)
}

#[test]
fn cache_prune_keeps_each_caches_newest_and_leaves_a_foreign_cache() {
    let job = actions_job();
    let forge = forge_with_entries();
    let (code, lines) = prune(&job, &forge);
    assert_eq!(code, 0);
    // cargo keeps 3 (5, 4, 3), npm keeps 2 (14, 13), the foreign entry stays.
    assert_eq!(ids(&forge), [3, 4, 5, 13, 14, 99]);
    assert!(
        lines.iter().any(|line| line.contains("`cargo`")),
        "{lines:?}"
    );
    assert_no_secret(&job, &lines);
}

#[test]
fn cache_prune_never_deletes_a_current_key() {
    let job = actions_job();
    let forge = full_forge();
    // The current key is the oldest entry, beyond `keep`.
    forge.seed_cache(entry(1, cargo_key(), 10));
    for id in 2..=6 {
        forge.seed_cache(entry(id, versioned("cargo", id), 10));
    }
    let (code, _) = prune(&job, &forge);
    assert_eq!(code, 0);
    assert_eq!(ids(&forge), [1, 4, 5, 6]);
}

#[test]
fn cache_prune_a_delete_that_fails_once_leaves_extra_entries_and_exits_zero() {
    let job = actions_job();
    let forge = forge_with_entries();
    forge.fail_once("cache_delete", ForgeError::Other("boom".into()));
    let (code, lines) = prune(&job, &forge);
    assert_eq!(code, 0);
    // One entry that should have gone is still there; the rest went.
    let left = ids(&forge);
    assert_eq!(left.len(), 7, "{left:?}");
    assert!(left.contains(&99));
    assert!(
        lines
            .iter()
            .any(|line| line.contains("could not be deleted")),
        "{lines:?}"
    );
    // The next run prunes the rest.
    let (code, _) = prune(&job, &forge);
    assert_eq!(code, 0);
    assert_eq!(ids(&forge), [3, 4, 5, 13, 14, 99]);
}

#[test]
fn cache_prune_a_list_that_fails_deletes_nothing_and_exits_zero() {
    let job = actions_job();
    let forge = forge_with_entries();
    forge.fail_once("caches_list", ForgeError::Offline);
    let (code, lines) = prune(&job, &forge);
    assert_eq!(code, 0);
    // The failed list is the first cache's: that one is left whole, the other is pruned.
    assert_eq!(ids(&forge), [1, 2, 3, 4, 5, 13, 14, 99]);
    assert!(
        lines
            .iter()
            .any(|line| line.contains("could not be listed")),
        "{lines:?}"
    );
}

#[test]
fn cache_prune_a_delete_that_finds_the_entry_gone_counts_as_deleted() {
    let job = actions_job();
    let forge = forge_with_entries();
    forge.fail_once("cache_delete", ForgeError::NotFound);
    let (code, lines) = prune(&job, &forge);
    assert_eq!(code, 0);
    assert!(
        lines.iter().any(|line| line.contains("already deleted")),
        "{lines:?}"
    );
    assert!(
        !lines
            .iter()
            .any(|line| line.contains("could not be deleted")),
        "{lines:?}"
    );
    let first = ids(&forge);
    assert!(first.contains(&99));
    // The first delete found nothing to remove: it counts as done, so its entry was not retried.
    assert_eq!(first.len(), 7, "{first:?}");
}

#[test]
fn cache_prune_without_a_known_key_leaves_the_cache_alone() {
    let mut job = actions_job();
    job.vars.remove("APP_TOKEN");
    let forge = forge_with_entries();
    let (code, lines) = prune(&job, &forge);
    assert_eq!(code, 0);
    assert_eq!(ids(&forge).len(), 10);
    assert!(
        lines.iter().any(|line| line.contains("not known")),
        "{lines:?}"
    );
}

#[test]
fn cache_prune_a_plan_that_does_not_load_does_nothing() {
    let job = actions_job();
    let forge = forge_with_entries();
    let mut lines = Vec::new();
    let lookup = job.lookup();
    let answer = answer_of(Err(&"bad".to_string()), "ci", 10);
    let code = run_prune_answer(&*forge, &answer, &lookup, &mut |line| {
        lines.push(line.to_string())
    });
    assert_eq!(code, 0);
    assert_eq!(ids(&forge).len(), 10);
    assert!(
        lines.iter().any(|line| line.contains("github cache-prune")),
        "{lines:?}"
    );
}

fn budgeted(first_last: [CacheBudget; 2]) -> KeyRequest {
    let mut request = request();
    request.quota_bytes = 100;
    for (cache, budget) in request.caches.iter_mut().zip(first_last) {
        cache.budget = budget;
    }
    request
}

fn budget(job: &Job, forge: &FakeForge, request: &KeyRequest) -> (i32, Vec<String>) {
    let mut lines = Vec::new();
    let lookup = job.lookup();
    let code = run_cache_budget(forge, request, &lookup, &mut |line| {
        lines.push(line.to_string())
    });
    (code, lines)
}

#[test]
fn cache_budget_writes_a_save_output_for_each_cache_from_the_decision() {
    let job = actions_job();
    let forge = FakeForge::new();
    // Usage 20 of 100: a last cache with a 10 byte newest entry has room (30 < 90).
    forge.seed_cache(entry(1, versioned("npm", 1), 10));
    forge.seed_cache(entry(2, versioned("cargo", 2), 10));
    let (code, lines) = budget(
        &job,
        &forge,
        &budgeted([CacheBudget::First, CacheBudget::Last]),
    );
    assert_eq!(code, 0);
    assert_eq!(job.output(), "save-0=true\nsave-1=true\n");
    assert_no_secret(&job, &lines);
}

#[test]
fn cache_budget_a_last_cache_without_room_does_not_save() {
    let job = actions_job();
    let forge = FakeForge::new();
    forge.seed_cache(entry(1, versioned("npm", 1), 95));
    let (code, _) = budget(
        &job,
        &forge,
        &budgeted([CacheBudget::First, CacheBudget::Last]),
    );
    assert_eq!(code, 0);
    assert_eq!(job.output(), "save-0=true\nsave-1=false\n");
}

#[test]
fn cache_budget_a_usage_that_fails_saves_first_caches_only() {
    let job = actions_job();
    let forge = FakeForge::new();
    forge.fail_once("cache_usage", ForgeError::Offline);
    let (code, lines) = budget(
        &job,
        &forge,
        &budgeted([CacheBudget::First, CacheBudget::Last]),
    );
    assert_eq!(code, 0);
    assert_eq!(job.output(), "save-0=true\nsave-1=false\n");
    assert!(
        lines
            .iter()
            .any(|line| line.contains("usage could not be read")),
        "{lines:?}"
    );
}

#[test]
fn cache_budget_a_list_that_fails_has_no_newest_size() {
    let job = actions_job();
    let forge = FakeForge::new();
    // Usage 60 is past half the quota: a last cache with no entry known does not save.
    forge.seed_cache(entry(1, versioned("cargo", 1), 60));
    forge.fail_once("caches_list", ForgeError::Offline);
    let (code, _) = budget(
        &job,
        &forge,
        &budgeted([CacheBudget::Last, CacheBudget::First]),
    );
    assert_eq!(code, 0);
    assert_eq!(job.output(), "save-0=false\nsave-1=true\n");
}

#[test]
fn cache_budget_the_host_answer_carries_the_quota() {
    let job = actions_job();
    let forge = FakeForge::new();
    let answer = answer_of(Ok(&plan_of(PROFILE, true)), "ci", 1);
    let lookup = job.lookup();
    let code = run_budget_answer(&*forge, &answer, &lookup, &mut |_| {});
    assert_eq!(code, 0);
    assert_eq!(job.output(), "save-0=true\nsave-1=true\n");
    assert_eq!(
        answer["request"]["quota_bytes"],
        json!(1024u64 * 1024 * 1024)
    );
}

#[test]
fn cache_budget_and_prune_parse_their_profile() {
    assert_eq!(
        parse_profile_of("cache-budget", &["--profile".into(), "ci".into()]),
        Ok("ci".to_string())
    );
    assert!(
        parse_profile_of("cache-prune", &[])
            .unwrap_err()
            .contains("github cache-prune needs --profile")
    );
}

const GIB: u64 = 1024 * 1024 * 1024;
const HOME: &str = "/home/runner";

/// A file system held in memory: what each path is and its size.
#[derive(Default)]
struct Disk {
    entries: BTreeMap<std::path::PathBuf, (Kind, u64)>,
    looked: RefCell<Vec<std::path::PathBuf>>,
}

impl Disk {
    fn with(mut self, path: &str, kind: Kind, bytes: u64) -> Self {
        self.entries.insert(path.into(), (kind, bytes));
        self
    }

    /// The cargo cache's folder holding one file of `bytes`.
    fn cargo(bytes: u64) -> Self {
        Disk::default()
            .with("/home/runner/.cargo/registry", Kind::Directory, 0)
            .with("/home/runner/.cargo/registry/index", Kind::File, bytes)
    }
}

impl SizeFs for Disk {
    fn entry(&self, path: &std::path::Path) -> std::io::Result<(Kind, u64)> {
        self.looked.borrow_mut().push(path.to_path_buf());
        self.entries
            .get(path)
            .copied()
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
    }

    fn read_dir(&self, path: &std::path::Path) -> std::io::Result<Vec<std::path::PathBuf>> {
        Ok(self
            .entries
            .keys()
            .filter(|child| child.parent() == Some(path))
            .cloned()
            .collect())
    }
}

/// [`request`] with a 10 GiB quota, the budget of the cargo cache and its `max_bytes`.
fn fit_request(budget: CacheBudget, max_bytes: Option<u64>) -> KeyRequest {
    let mut request = request();
    request.quota_bytes = 10 * GIB;
    request.caches[0].budget = budget;
    request.caches[0].max_bytes = max_bytes;
    request
}

/// A job of [`actions_job`] with a home.
fn fit_job() -> Job {
    let mut job = actions_job();
    job.vars.insert("HOME".to_string(), HOME.to_string());
    job
}

fn fit(job: &Job, forge: &FakeForge, request: &KeyRequest, disk: &Disk) -> (i32, Vec<String>) {
    let mut lines = Vec::new();
    let lookup = job.lookup();
    let code = run_cache_fit(forge, request, 0, &lookup, disk, &mut |line| {
        lines.push(line.to_string())
    });
    (code, lines)
}

fn deletes(forge: &FakeForge) -> Vec<String> {
    forge
        .calls()
        .into_iter()
        .filter(|call| call.method == "cache_delete")
        .map(|call| call.args[1].clone())
        .collect()
}

/// The forge of [`full_forge`] whose usage is 9 GiB of a 10 GiB quota: the current cargo and npm
/// keys of 4 GiB each and one old cargo entry of 1 GiB.
fn full_quota_forge() -> std::sync::Arc<FakeForge> {
    let forge = full_forge();
    forge.seed_cache(entry(1, versioned("cargo", 1), GIB));
    forge.seed_cache(entry(2, cargo_key(), 4 * GIB));
    forge.seed_cache(entry(3, npm_key(), 4 * GIB));
    forge
}

#[test]
fn cache_fit_over_the_cap_is_not_saved_with_the_exact_message() {
    let job = fit_job();
    let forge = full_quota_forge();
    let disk = Disk::cargo(60)
        .with("/home/runner/.cargo/registry/more", Kind::File, 50)
        .with("/home/runner/.cargo/registry/later", Kind::File, 1);
    let (code, lines) = fit(
        &job,
        &forge,
        &fit_request(CacheBudget::First, Some(100)),
        &disk,
    );
    assert_eq!(code, 0);
    assert_eq!(job.output(), "fit-0=false\n");
    assert!(
        lines.contains(
            &"github cache-fit: cache `cargo`: over max_bytes (100 bytes); not saved".to_string()
        ),
        "{lines:?}"
    );
    assert!(deletes(&forge).is_empty());
    assert_no_secret(&job, &lines);
}

#[test]
fn cache_fit_measure_follows_no_symlink_and_stops_past_the_cap() {
    let disk = Disk::cargo(10)
        .with("/home/runner/.cargo/registry/link", Kind::Symlink, 0)
        .with("/home/runner/.cargo/registry/link/huge", Kind::File, 1000);
    let paths = vec![std::path::PathBuf::from("/home/runner/.cargo/registry")];
    assert_eq!(measure(&paths, 100, &disk), Measured::Under(10));
    assert!(
        !disk
            .looked
            .borrow()
            .iter()
            .any(|path| path.ends_with("huge")),
        "{:?}",
        disk.looked.borrow()
    );
    // Past the cap the walk stops: the files after the first one over it are never looked at.
    let disk = Disk::default()
        .with("/a", Kind::Directory, 0)
        .with("/a/1", Kind::File, 60)
        .with("/a/2", Kind::File, 60)
        .with("/a/3", Kind::File, 60);
    assert_eq!(measure(&["/a".into()], 100, &disk), Measured::Over);
    assert!(disk.looked.borrow().len() < 4, "{:?}", disk.looked.borrow());
    // A path that does not exist counts nothing.
    assert_eq!(
        measure(&["/missing".into()], 0, &Disk::default()),
        Measured::Under(0)
    );
}

#[test]
fn cache_fit_still_too_big_after_eviction_saves_a_first_cache_and_not_a_last_one() {
    for (budget, saved) in [(CacheBudget::Last, false), (CacheBudget::First, true)] {
        let job = fit_job();
        let forge = full_quota_forge();
        // 9 GiB used and 1 GiB incoming: evicting the old 1 GiB entry leaves 9 GiB, not under 90%.
        let (code, lines) = fit(&job, &forge, &fit_request(budget, None), &Disk::cargo(GIB));
        assert_eq!(code, 0);
        assert_eq!(job.output(), format!("fit-0={saved}\n"), "{lines:?}");
        assert_eq!(deletes(&forge), ["1"]);
        // The current keys are never evicted.
        assert_eq!(ids(&forge), [2, 3]);
        assert!(
            lines.iter().any(|line| line.contains("do not fit")),
            "{lines:?}"
        );
    }
}

#[test]
fn cache_fit_evicts_oldest_first_until_it_fits_and_never_a_current_key() {
    let job = fit_job();
    let forge = full_forge();
    // The current cargo key is the oldest entry; the others are old versions.
    forge.seed_cache(entry(1, cargo_key(), 5 * GIB));
    forge.seed_cache(entry(2, versioned("npm", 2), GIB));
    forge.seed_cache(entry(3, versioned("cargo", 3), GIB));
    forge.seed_cache(entry(4, versioned("npm", 4), GIB));
    forge.seed_cache(entry(99, "setup-node-linux-npm-abc".into(), GIB));
    // 9 GiB used, 1 GiB incoming: two oldest evictable entries go (8 GiB < 9 GiB).
    let (code, lines) = fit(
        &job,
        &forge,
        &fit_request(CacheBudget::Last, None),
        &Disk::cargo(GIB),
    );
    assert_eq!(code, 0);
    assert_eq!(job.output(), "fit-0=true\n", "{lines:?}");
    assert_eq!(deletes(&forge), ["2", "3"]);
    assert_eq!(ids(&forge), [1, 4, 99]);
}

#[test]
fn cache_fit_an_empty_cache_store_saves_a_cache_under_its_cap() {
    let job = fit_job();
    let forge = full_forge();
    let (code, _) = fit(
        &job,
        &forge,
        &fit_request(CacheBudget::Last, None),
        &Disk::cargo(GIB),
    );
    assert_eq!(code, 0);
    assert_eq!(job.output(), "fit-0=true\n");
    assert!(deletes(&forge).is_empty());
}

#[test]
fn cache_fit_unknown_usage_deletes_nothing_and_the_cap_alone_answers() {
    for budget in [CacheBudget::First, CacheBudget::Last] {
        let job = fit_job();
        let forge = full_quota_forge();
        forge.fail_once("cache_usage", ForgeError::Offline);
        let (code, lines) = fit(&job, &forge, &fit_request(budget, None), &Disk::cargo(GIB));
        assert_eq!(code, 0);
        // Under its cap, the fit says yes whatever the budget.
        assert_eq!(job.output(), "fit-0=true\n");
        assert!(deletes(&forge).is_empty(), "{:?}", forge.calls());
        assert!(
            lines
                .iter()
                .any(|line| line.contains("usage could not be read")
                    && line.contains("nothing evicted")),
            "{lines:?}"
        );
    }
    // The `last` cache still does not save with an unknown usage: the budget rule says so.
    let caches = [
        bongos_hosted_model::cache_budget::BudgetCache {
            budget: CacheBudget::First,
            newest_size: None,
        },
        bongos_hosted_model::cache_budget::BudgetCache {
            budget: CacheBudget::Last,
            newest_size: Some(1),
        },
    ];
    assert_eq!(
        bongos_hosted_model::cache_budget::decide(None, 10 * GIB, &caches),
        [true, false]
    );
}

#[test]
fn cache_fit_a_failed_list_or_unknown_key_deletes_nothing() {
    let job = fit_job();
    let forge = full_quota_forge();
    forge.fail_once("caches_list", ForgeError::Offline);
    let (code, lines) = fit(
        &job,
        &forge,
        &fit_request(CacheBudget::Last, None),
        &Disk::cargo(GIB),
    );
    assert_eq!(code, 0);
    assert_eq!(job.output(), "fit-0=true\n");
    assert!(deletes(&forge).is_empty());
    assert!(
        lines
            .iter()
            .any(|line| line.contains("could not be listed")),
        "{lines:?}"
    );
    let mut job = fit_job();
    job.vars.remove("APP_TOKEN");
    let forge = full_quota_forge();
    let (code, lines) = fit(
        &job,
        &forge,
        &fit_request(CacheBudget::Last, None),
        &Disk::cargo(GIB),
    );
    assert_eq!(code, 0);
    assert_eq!(job.output(), "fit-0=true\n");
    assert!(deletes(&forge).is_empty());
    assert!(
        lines.iter().any(|line| line.contains("is not known")),
        "{lines:?}"
    );
}

#[test]
fn cache_fit_a_not_found_delete_counts_as_deleted() {
    // 9 GiB used, 1 GiB incoming: evicting the old 2 GiB entry makes room (8 GiB < 9 GiB).
    let forge_of = || {
        let forge = full_forge();
        forge.seed_cache(entry(1, versioned("cargo", 1), 2 * GIB));
        forge.seed_cache(entry(2, cargo_key(), 4 * GIB));
        forge.seed_cache(entry(3, npm_key(), 3 * GIB));
        forge
    };
    let job = fit_job();
    let forge = forge_of();
    forge.fail_once("cache_delete", ForgeError::NotFound);
    let (code, lines) = fit(
        &job,
        &forge,
        &fit_request(CacheBudget::Last, None),
        &Disk::cargo(GIB),
    );
    assert_eq!(code, 0);
    assert_eq!(job.output(), "fit-0=true\n", "{lines:?}");
    assert!(
        lines.iter().any(|line| line.contains("already deleted")),
        "{lines:?}"
    );
    // A delete that failed otherwise frees nothing: the `last` cache does not fit this run.
    let job = fit_job();
    let forge = forge_of();
    forge.fail_once("cache_delete", ForgeError::Other("boom".into()));
    let (code, lines) = fit(
        &job,
        &forge,
        &fit_request(CacheBudget::Last, None),
        &Disk::cargo(GIB),
    );
    assert_eq!(code, 0);
    assert_eq!(job.output(), "fit-0=false\n");
    assert!(
        lines
            .iter()
            .any(|line| line.contains("the next run evicts again")),
        "{lines:?}"
    );
    assert_eq!(ids(&forge), [1, 2, 3]);
}

#[test]
fn cache_fit_exits_zero_on_every_forge_failure_and_leaves_the_verdict_alone() {
    // PRD 24: the word never fails its step, whatever the provider answers.
    for method in [
        "repo_view",
        "tree",
        "cache_usage",
        "caches_list",
        "cache_delete",
    ] {
        for disk in [Disk::cargo(GIB), Disk::cargo(6 * GIB)] {
            let job = fit_job();
            let forge = full_quota_forge();
            if method == "repo_view" {
                forge.push_repo_view(Err(ForgeError::Offline));
            } else {
                forge.fail_once(method, ForgeError::Offline);
            }
            let (code, lines) = fit(&job, &forge, &fit_request(CacheBudget::First, None), &disk);
            assert_eq!(code, 0, "{method}: {lines:?}");
            assert_no_secret(&job, &lines);
        }
    }
    // No repository, no home, an index out of range, a plan that did not load: still 0.
    let mut job = fit_job();
    job.vars.remove("GITHUB_REPOSITORY");
    let (code, _) = fit(
        &job,
        &full_quota_forge(),
        &fit_request(CacheBudget::First, None),
        &Disk::cargo(GIB),
    );
    assert_eq!(code, 0);
    assert_eq!(job.output(), "fit-0=true\n");
    let mut job = fit_job();
    job.vars.remove("HOME");
    let (code, _) = fit(
        &job,
        &full_quota_forge(),
        &fit_request(CacheBudget::First, None),
        &Disk::cargo(GIB),
    );
    assert_eq!(code, 0);
    assert_eq!(job.output(), "");
    let job = fit_job();
    let lookup = job.lookup();
    let forge = full_quota_forge();
    let code = run_cache_fit(
        &*forge,
        &fit_request(CacheBudget::First, None),
        7,
        &lookup,
        &Disk::default(),
        &mut |_| {},
    );
    assert_eq!(code, 0);
    let answer = answer_of(Err(&"bad".to_string()), "ci", 10);
    let code = run_fit_answer(&*forge, &answer, 0, &lookup, &Disk::default(), &mut |_| {});
    assert_eq!(code, 0);
    assert_eq!(job.output(), "");
    assert!(deletes(&forge).is_empty());
}

#[test]
fn cache_fit_reads_max_bytes_only_under_the_cache_limits() {
    let text = PROFILE.replace(
        "writer = \"warm\"\n[[cache]]\nname = \"plain\"",
        "writer = \"warm\"\nmax_bytes = 1000\n[[cache]]\nname = \"plain\"",
    );
    assert_ne!(text, PROFILE);
    let plan = plan_of(&text, true);
    assert_eq!(key_request(&plan, "ci").caches[0].max_bytes, None);
    let answer = answer_of(Ok(&plan), "ci", 10);
    assert!(answer["request"]["caches"][0].get("max_bytes").is_none());
    let plan = plan.with_cache_limits(true);
    assert_eq!(key_request(&plan, "ci").caches[0].max_bytes, Some(1000));
    let answer = answer_of(Ok(&plan), "ci", 10);
    assert_eq!(answer["request"]["caches"][0]["max_bytes"], json!(1000));
}

#[test]
fn cache_fit_parses_its_profile_and_index() {
    assert_eq!(
        parse_profile_index_of(
            "cache-fit",
            &[
                "--profile".into(),
                "ci".into(),
                "--index".into(),
                "1".into()
            ]
        ),
        Ok(("ci".to_string(), 1))
    );
    assert!(
        parse_profile_index_of("cache-fit", &["--profile".into(), "ci".into()])
            .unwrap_err()
            .contains("github cache-fit needs --index")
    );
    assert!(
        parse_profile_index_of("cache-fit", &["--index".into(), "x".into()])
            .unwrap_err()
            .contains("github cache-fit: --index needs a number")
    );
}

fn entry_at(id: u64, key: String, size: u64, created_at: &str) -> CacheEntry {
    let mut made = entry(id, key, size);
    made.created_at = created_at.to_string();
    made
}

#[test]
fn cache_fit_whole_seconds_drops_only_a_well_formed_fraction() {
    assert_eq!(
        whole_seconds("2019-01-24T22:45:36.000Z"),
        "2019-01-24T22:45:36Z"
    );
    assert_eq!(
        whole_seconds("2019-01-24T22:45:36.1234567Z"),
        "2019-01-24T22:45:36Z"
    );
    for same in [
        "2019-01-24T22:45:36Z",
        "2019-01-24T22:45:36.Z",
        "2019-01-24T22:45:36.12",
        "2019-01-24T22:45:36.1aZ",
        "2019-01-24T22:45:36+01:00",
        "garbage",
        "",
        "é2019-01-24T22:45:36.000Z",
    ] {
        assert_eq!(whole_seconds(same), same);
    }
}

#[test]
fn cache_fit_evicts_fractional_second_entries_oldest_first_ties_to_the_smaller_id() {
    let job = fit_job();
    let forge = full_forge();
    forge.seed_cache(entry(1, cargo_key(), 3 * GIB));
    forge.seed_cache(entry(2, npm_key(), 3 * GIB));
    forge.seed_cache(entry_at(
        7,
        versioned("cargo", 7),
        GIB,
        "2026-01-05T00:00:00.900Z",
    ));
    forge.seed_cache(entry_at(
        3,
        versioned("npm", 3),
        GIB,
        "2026-01-05T00:00:00.100Z",
    ));
    forge.seed_cache(entry_at(
        9,
        versioned("cargo", 9),
        GIB,
        "2026-01-04T00:00:00.000Z",
    ));
    let (code, lines) = fit(
        &job,
        &forge,
        &fit_request(CacheBudget::Last, None),
        &Disk::cargo(GIB),
    );
    assert_eq!(code, 0);
    assert_eq!(job.output(), "fit-0=true\n", "{lines:?}");
    assert_eq!(deletes(&forge), ["9", "3"]);
}

#[test]
fn cache_fit_a_malformed_created_at_is_never_evicted() {
    let job = fit_job();
    let forge = full_forge();
    forge.seed_cache(entry(1, cargo_key(), 3 * GIB));
    forge.seed_cache(entry(2, npm_key(), 3 * GIB));
    for (id, text) in [(3, "garbage"), (4, "2026-01-05T00:00:00.Z"), (5, "")] {
        forge.seed_cache(entry_at(id, versioned("cargo", id), GIB, text));
    }
    let (code, _) = fit(
        &job,
        &forge,
        &fit_request(CacheBudget::First, None),
        &Disk::cargo(GIB),
    );
    assert_eq!(code, 0);
    assert!(deletes(&forge).is_empty());
}

#[test]
fn cache_fit_a_zero_quota_deletes_nothing_and_the_cap_alone_answers() {
    let job = fit_job();
    let forge = full_quota_forge();
    let mut request = fit_request(CacheBudget::Last, None);
    request.quota_bytes = 0;
    let (code, lines) = fit(&job, &forge, &request, &Disk::cargo(0));
    assert_eq!(code, 0);
    assert_eq!(job.output(), "fit-0=true\n", "{lines:?}");
    assert!(deletes(&forge).is_empty());
    assert!(lines.iter().any(|line| line.contains("the quota is 0")));
}

/// The log of a budget run whose usage read fails with `text`, the credentials of the job being
/// `values` (the repository token, the Actions token, the API token).
fn budget_log_of(values: &[&str], text: &str) -> String {
    let mut job = actions_job();
    for (name, value) in ["APP_TOKEN", "GITHUB_TOKEN", "ACTIONS_API_TOKEN"]
        .iter()
        .zip(values)
    {
        job.vars.insert(name.to_string(), value.to_string());
    }
    let forge = FakeForge::new();
    forge.fail_once("cache_usage", ForgeError::Other(text.to_string()));
    let (_, lines) = budget(
        &job,
        &forge,
        &budgeted([CacheBudget::First, CacheBudget::Last]),
    );
    lines.join("\n")
}

#[test]
fn the_cache_log_hides_a_credential_that_holds_another_in_either_order() {
    for values in [["abc", "abcdef"], ["abcdef", "abc"]] {
        let log = budget_log_of(&values, "boom with xabcdefx");
        assert!(log.contains("boom with x<redacted>x"), "{log}");
        assert!(!log.contains("def"), "{log}");
    }
}

#[test]
fn the_cache_log_hides_the_token_rows_of_the_shared_table() {
    let mut ran = 0;
    for case in bongos_redact::cases::CASES
        .iter()
        .filter(|case| case.kind == bongos_redact::cases::Kind::Values)
        .filter(|case| case.name.starts_with("token-") && case.values.len() <= 3)
    {
        let log = budget_log_of(case.values, case.text);
        for hidden in case.hidden {
            assert!(!log.contains(hidden), "case {}: a hidden string", case.name);
        }
        ran += 1;
    }
    assert!(ran > 0);
}
