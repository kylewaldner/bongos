use std::cell::RefCell;
use std::collections::BTreeMap;

use bongos_forge::{FakeForge, ForgeCall, ForgeError, RepoInfo, TreeBlob};
use bongos_hosted_model::cache_key;
use bongos_hosted_model::plan::HostedPlan;
use bongos_hosted_model::plan::fixtures::host_is_project;
use bongos_project_profile_model::format::Cache;
use bongos_project_profile_model::validate::{Rules, validate};
use serde_json::json;

use crate::cache_words::{
    CacheKeys, KeyFailure, KeyRequest, OUTPUT_ENV, RepositoryFailure, answer_of, key_request,
    keys_from_forge, parse_profile, render_outputs, run_answer, run_cache_key,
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
    let answer = answer_of(Ok(&plan), "ci");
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
    let answer = answer_of(Err(&"profile.toml: bad".to_string()), "ci");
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
