use std::cell::RefCell;
use std::collections::BTreeMap;

use bongos_forge::{FakeForge, FileContent, ForgeCall, ForgeError, RepoInfo};
use bongos_hosted_model::cache_key;
use bongos_hosted_model::plan::HostedPlan;
use bongos_hosted_model::plan::fixtures::host_is_project;
use bongos_project_profile_model::format::Cache;

use crate::cache_words::{
    CacheKeys, KeyFailure, OUTPUT_ENV, keys_from_forge, parse_profile, render_outputs,
    run_cache_key,
};

const TOKEN: &str = "s3cr3t-repository-token-value";
const ACTIONS_TOKEN: &str = "actions-token-value";
const DELIMITER: &str = "EOF_TEST";

const PROFILE: &str = r#"
schema = 1
name = "ci"
[runner]
labels = ["ubuntu-24.04"]
[[cache]]
name = "cargo"
paths = ["{home}/.cargo/registry"]
key_files = ["Cargo.lock", "rust-toolchain.toml"]
restore_prefixes = ["{cache}", "bongos.ci.old."]
writer = "implement"
save = ["implement"]
[[cache]]
name = "plain"
paths = ["{home}/.plain"]
[[cache]]
name = "npm"
paths = ["{home}/.npm"]
key_files = ["package-lock.json"]
keep = 2
save = ["implement"]
[warm]
run = "cargo build"
repository = "app"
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

fn plan_of(profile: &str, keyed: bool) -> HostedPlan {
    let mut fixture = host_is_project();
    fixture.profiles =
        vec![bongos_project_profile_model::parse_profile("profile.toml", profile).unwrap()];
    fixture.hosted.cache.keyed = keyed;
    fixture.project = toml::from_str(
        "title = \"x\"\nrepositories = [\"app\"]\n[code_repository.app]\nurl = \"https://github.com/owner/app.git\"\ntoken = \"APP_TOKEN\"\n",
    )
    .unwrap();
    fixture.build().unwrap()
}

fn plan() -> HostedPlan {
    plan_of(PROFILE, true)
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

    fn run(&self, forge: &FakeForge, plan: &HostedPlan) -> (i32, Vec<String>) {
        let mut lines = Vec::new();
        let lookup = self.lookup();
        let code = run_cache_key(forge, plan, "ci", &lookup, DELIMITER, &mut |line| {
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

fn file(sha: &str) -> Result<FileContent, ForgeError> {
    Ok(FileContent {
        text: String::new(),
        sha: sha.into(),
    })
}

/// A forge whose tree holds every key file.
fn full_forge() -> std::sync::Arc<FakeForge> {
    let forge = FakeForge::new();
    forge.push_repo_view(Ok(repo_info()));
    forge.push_file_view(file("sha-lock"));
    forge.push_file_view(file("sha-toolchain"));
    forge.push_file_view(file("sha-npm"));
    forge
}

fn expected_key(cache: &str, files: &[&str], blobs: &[(&str, &str)]) -> String {
    let model = Cache {
        name: cache.into(),
        key_files: files.iter().map(|file| file.to_string()).collect(),
        ..Cache::default()
    };
    let blobs = blobs
        .iter()
        .map(|(path, sha)| (path.to_string(), sha.to_string()))
        .collect();
    cache_key::cache_key("ci", &model, &blobs).unwrap()
}

fn assert_no_secret(job: &Job, lines: &[String]) {
    for secret in [TOKEN, ACTIONS_TOKEN] {
        assert!(!job.output().contains(secret), "{}", job.output());
        assert!(!lines.iter().any(|line| line.contains(secret)), "{lines:?}");
    }
}

#[test]
fn cache_key_a_hit_writes_the_key_cache_key_gives() {
    let job = Job::new();
    let forge = full_forge();
    let (code, lines) = job.run(&forge, &plan());
    assert_eq!(code, 0);
    let cargo = expected_key(
        "cargo",
        &["Cargo.lock", "rust-toolchain.toml"],
        &[
            ("Cargo.lock", "sha-lock"),
            ("rust-toolchain.toml", "sha-toolchain"),
        ],
    );
    let npm = expected_key(
        "npm",
        &["package-lock.json"],
        &[("package-lock.json", "sha-npm")],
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
fn cache_key_both_calls_carry_the_repository_token_and_slug() {
    let job = Job::new();
    let forge = full_forge();
    job.run(&forge, &plan());
    let calls: Vec<ForgeCall> = forge.calls();
    let methods: Vec<&str> = calls.iter().map(|call| call.method).collect();
    assert_eq!(
        methods,
        ["repo_view", "file_view", "file_view", "file_view"]
    );
    assert!(calls.iter().all(|call| call.had_token), "{calls:?}");
    assert!(
        calls.iter().all(|call| call.args[0] == "owner/app"),
        "{calls:?}"
    );
    assert_eq!(calls[1].args, ["owner/app", "Cargo.lock", "trunk"]);
    // The token is the warm repository's own; the Actions token is never read.
    let asked = job.asked.borrow();
    assert!(asked.contains(&"APP_TOKEN".to_string()), "{asked:?}");
    assert!(!asked.contains(&"GITHUB_TOKEN".to_string()), "{asked:?}");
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
        let (code, lines) = job.run(&forge, &plan());
        assert_eq!(code, 0);
        assert!(forge.calls().is_empty(), "{:?}", forge.calls());
        assert_eq!(
            job.output(),
            format!(
                "key-0=\nrestore-0<<{DELIMITER}\n{DELIMITER}\nkey-1=\nrestore-1<<{DELIMITER}\n{DELIMITER}\n"
            )
        );
        assert!(
            lines.iter().any(|line| line
                .contains("cache `cargo`")
                && line.contains("repository token `APP_TOKEN` of `app` is not set")),
            "{lines:?}"
        );
        assert_no_secret(&job, &lines);
    }
}

#[test]
fn cache_key_a_missing_file_writes_an_empty_key_and_names_file_and_cache() {
    let job = Job::new();
    let forge = FakeForge::new();
    forge.push_repo_view(Ok(repo_info()));
    forge.push_file_view(file("sha-lock"));
    forge.push_file_view(Err(ForgeError::NotFound));
    forge.push_file_view(file("sha-npm"));
    let (code, lines) = job.run(&forge, &plan());
    assert_eq!(code, 0);
    let output = job.output();
    assert!(
        output.starts_with(&format!("key-0=\nrestore-0<<{DELIMITER}\n{DELIMITER}\n")),
        "{output}"
    );
    let npm = expected_key(
        "npm",
        &["package-lock.json"],
        &[("package-lock.json", "sha-npm")],
    );
    assert!(output.contains(&format!("key-1={npm}\n")), "{output}");
    let message = cache_key::KeyError::MissingFile {
        cache: "cargo".into(),
        file: "rust-toolchain.toml".into(),
    }
    .to_string();
    assert!(
        lines.iter().any(|line| line.contains(&message)),
        "{lines:?}"
    );
    assert_no_secret(&job, &lines);
}

#[test]
fn cache_key_a_failed_repo_view_writes_empty_keys_and_a_log_line() {
    let job = Job::new();
    let forge = FakeForge::new();
    forge.push_repo_view(Err(ForgeError::Other(format!("boom with {TOKEN}"))));
    let (code, lines) = job.run(&forge, &plan());
    assert_eq!(code, 0);
    assert!(job.output().starts_with("key-0=\n"), "{}", job.output());
    assert!(job.output().contains("key-1=\n"), "{}", job.output());
    assert!(
        lines.iter().any(|line| line.contains("cache `cargo`")
            && line.contains("the default branch of `app` could not be read")),
        "{lines:?}"
    );
    assert_no_secret(&job, &lines);
}

#[test]
fn cache_key_a_failed_file_view_writes_an_empty_key_and_a_log_line() {
    let job = Job::new();
    let forge = FakeForge::new();
    forge.push_repo_view(Ok(repo_info()));
    forge.push_file_view(Err(ForgeError::Offline));
    forge.push_file_view(file("sha-npm"));
    let (code, lines) = job.run(&forge, &plan());
    assert_eq!(code, 0);
    assert!(job.output().starts_with("key-0=\n"), "{}", job.output());
    assert!(
        lines.iter().any(|line| line.contains("cache `cargo`")
            && line.contains("key file `Cargo.lock` could not be read: offline")),
        "{lines:?}"
    );
    // The other cache's key is still computed.
    let npm = expected_key(
        "npm",
        &["package-lock.json"],
        &[("package-lock.json", "sha-npm")],
    );
    assert!(job.output().contains(&format!("key-1={npm}\n")));
    assert_no_secret(&job, &lines);
}

#[test]
fn cache_key_a_profile_with_no_keyed_cache_writes_nothing() {
    let job = Job::new();
    let forge = FakeForge::new();
    let (code, lines) = job.run(&forge, &plan_of(PLAIN_PROFILE, false));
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
    job.run(&full_forge(), &plan());
    let output = job.output();
    assert!(output.starts_with("earlier=1\nkey-0=bongos.ci.cargo."), "{output}");
}

#[test]
fn cache_key_keys_from_forge_names_each_keyed_cache_by_index() {
    let job = Job::new();
    let lookup = job.lookup();
    let outcomes = keys_from_forge(full_forge().as_ref(), &plan(), "ci", &lookup);
    let names: Vec<(usize, &str)> = outcomes
        .iter()
        .map(|outcome| (outcome.index, outcome.cache.as_str()))
        .collect();
    assert_eq!(names, [(0, "cargo"), (1, "npm")]);
    assert!(outcomes.iter().all(|outcome| outcome.keys.is_ok()));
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
        keys: Err(KeyFailure::KeyFolder {
            cache: "c".into(),
            folder: "crates".into(),
        }),
    };
    assert_eq!(
        render_outputs(&[failed], "D"),
        "key-3=\nrestore-3<<D\nD\n"
    );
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
