use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};

use bongos_forge::{FakeForge, RepoInfo, TreeBlob};
use bongos_hosted_model::cache_key;
use bongos_hosted_model::plan::HostedPlan;
use bongos_hosted_model::plan::fixtures::host_is_project;
use bongos_project_profile_model::validate::{Rules, validate};
use bongos_test_support::git::Isolation;
use serde_json::{Value, json};

use crate::cache_words::{
    self, KeyRequest, KeyedCacheRequest, OUTPUT_ENV, WarmRepository, keys_from_forge,
};
use crate::checkouts::REPOSITORIES_DIR;
use crate::warm_job::{
    BASE_VARIABLES, PROJECT_DIR_ENV, Phase, WARM_PROCESS, WarmRequest, WarmRun, answer_of,
    build_env, build_env_in, parse_args, run_answer_with, warm_request,
};

const TOKEN: &str = "tok-5d1f0a-warm-secret-value";
const SECRET: &str = "APP_TOKEN";
const DELIMITER: &str = "EOF_WARM_TEST";

/// A temporary directory with an empty home, so git never reads the user's or system's
/// configuration, a bare repository to clone from and the source checkout that pushes to it.
struct Fixture {
    _temp: tempfile::TempDir,
    base: PathBuf,
    home: PathBuf,
    isolation: Isolation,
    bare: PathBuf,
    source: PathBuf,
}

impl Fixture {
    /// A bare repository with one commit on `main` holding `files` (path, contents).
    fn new(files: &[(&str, &str)]) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(temp.path()).unwrap();
        let home = base.join("home");
        fs::create_dir_all(&home).unwrap();
        let fixture = Self {
            _temp: temp,
            bare: base.join("app.git"),
            source: base.join("app-source"),
            home,
            isolation: Isolation::new(),
            base,
        };
        fs::create_dir_all(&fixture.source).unwrap();
        fixture.git(
            &fixture.base,
            &["init", "-q", "--bare", fixture.bare.to_str().unwrap()],
        );
        fixture.git(&fixture.bare, &["config", "uploadpack.allowFilter", "true"]);
        fixture.git(&fixture.source, &["init", "-q"]);
        fixture.commit(files, "one");
        fixture
    }

    /// Writes `files` in the source, commits and pushes them to `main`.
    fn commit(&self, files: &[(&str, &str)], message: &str) {
        for (path, contents) in files {
            let path = self.source.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
        self.git(&self.source, &["add", "-A"]);
        self.git(&self.source, &["commit", "-q", "-m", message]);
        self.git(
            &self.source,
            &["push", "-q", self.bare.to_str().unwrap(), "main"],
        );
    }

    fn url(&self) -> String {
        format!("file://{}", self.bare.display())
    }

    fn state_dir(&self) -> PathBuf {
        self.base.join("state")
    }

    fn clone_dir(&self) -> PathBuf {
        self.state_dir().join(REPOSITORIES_DIR).join("app")
    }

    fn output(&self) -> PathBuf {
        self.base.join("github-output")
    }

    fn git_envs(&self) -> Vec<(OsString, OsString)> {
        [
            ("GIT_CONFIG_NOSYSTEM", OsString::from("1")),
            ("GIT_CONFIG_GLOBAL", OsString::from("/dev/null")),
            ("HOME", self.home.clone().into_os_string()),
        ]
        .into_iter()
        .map(|(key, value)| (OsString::from(key), value))
        .collect()
    }

    /// Runs real git, isolated like the code under test, and returns its trimmed output.
    fn git<S: AsRef<OsStr>>(&self, directory: &Path, args: &[S]) -> String {
        // Blocking is fine in a fixture: it runs between the steps of a test.
        #[allow(clippy::disallowed_methods)]
        let output = self
            .isolation
            .command_in(directory)
            .args([
                "-c",
                "init.defaultBranch=main",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args.iter().map(|arg| arg.as_ref()).collect::<Vec<_>>(),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// The blob sha of `path` at the source's `HEAD`.
    fn blob(&self, path: &str) -> String {
        self.git(&self.source, &["rev-parse", &format!("HEAD:{path}")])
    }

    fn head(&self) -> String {
        self.git(&self.source, &["rev-parse", "HEAD"])
    }

    /// The environment of the job: the token, the output file and the runner's `PATH`, plus
    /// `extra`.
    fn env(&self, extra: &[(&str, &str)]) -> BTreeMap<String, String> {
        let mut vars = BTreeMap::from([
            (SECRET.to_string(), TOKEN.to_string()),
            (OUTPUT_ENV.to_string(), self.output().display().to_string()),
            ("HOME".to_string(), self.home.display().to_string()),
            (
                "PATH".to_string(),
                std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string()),
            ),
        ]);
        for (name, value) in extra {
            vars.insert(name.to_string(), value.to_string());
        }
        vars
    }

    /// Runs `phase` of the job for `request` with `vars` as its environment; the exit code and
    /// the log.
    fn run(
        &self,
        phase: Phase,
        request: &WarmRequest,
        vars: &BTreeMap<String, String>,
    ) -> (i32, String) {
        let answer = json!({ "request": serde_json::to_value(request).unwrap() });
        self.run_answer(phase, &answer, vars)
    }

    fn run_answer(
        &self,
        phase: Phase,
        answer: &Value,
        vars: &BTreeMap<String, String>,
    ) -> (i32, String) {
        let mut lines: Vec<String> = Vec::new();
        let code = run_answer_with(
            phase,
            answer,
            &|name| vars.get(name).cloned(),
            &self.state_dir(),
            &self.base.join("bin dir").join("bongos-headless"),
            DELIMITER,
            self.git_envs(),
            &mut |line| lines.push(line.to_string()),
        );
        (code, lines.join("\n"))
    }
}

fn cache(name: &str, key_files: &[&str], key_files_in: &[&str]) -> KeyedCacheRequest {
    KeyedCacheRequest {
        name: name.to_string(),
        key_files: key_files.iter().map(|file| file.to_string()).collect(),
        key_files_in: key_files_in.iter().map(|file| file.to_string()).collect(),
        restore: vec![format!("bongos.ci.{name}."), "bongos.ci.old.".to_string()],
        ..KeyedCacheRequest::default()
    }
}

fn request(url: &str, caches: Vec<KeyedCacheRequest>, run: &str) -> WarmRequest {
    WarmRequest {
        keys: KeyRequest {
            profile: "ci".to_string(),
            warm: Ok(WarmRepository {
                name: "app".to_string(),
                url: url.to_string(),
                token: SECRET.to_string(),
            }),
            caches,
            quota_bytes: 0,
            write_roots: None,
        },
        run: Some(WarmRun {
            run: run.to_string(),
            env: BTreeMap::from([("CARGO_INCREMENTAL".to_string(), "0".to_string())]),
            minutes: None,
        }),
        secrets: vec![SECRET.to_string(), "OTHER_SECRET".to_string()],
    }
}

const FILES: &[(&str, &str)] = &[
    ("Cargo.lock", "lock one\n"),
    ("crates/a.rs", "fn a() {}\n"),
    ("crates/deep/b.rs", "fn b() {}\n"),
    ("web/package.json", "{}\n"),
    ("README", "readme\n"),
];

fn two_caches() -> Vec<KeyedCacheRequest> {
    vec![
        cache("cargo", &["Cargo.lock"], &["crates"]),
        cache("npm", &[], &["web"]),
    ]
}

#[test]
fn checkout_keys_equal_the_keys_of_the_same_blobs_read_from_the_provider() {
    let fixture = Fixture::new(FILES);
    let request = request(&fixture.url(), two_caches(), "true");
    let (code, log) = fixture.run(Phase::Checkout, &request, &fixture.env(&[]));
    assert_eq!(code, 0, "{log}");

    let cargo = cache_key::key(
        "ci",
        "cargo",
        [
            ("Cargo.lock", fixture.blob("Cargo.lock").as_str()),
            ("crates/a.rs", fixture.blob("crates/a.rs").as_str()),
            (
                "crates/deep/b.rs",
                fixture.blob("crates/deep/b.rs").as_str(),
            ),
        ],
    );
    let npm = cache_key::key(
        "ci",
        "npm",
        [(
            "web/package.json",
            fixture.blob("web/package.json").as_str(),
        )],
    );

    // The provider's tree of the same commit gives the same outputs through `cache-key`.
    let forge = FakeForge::new();
    forge.default_repo_view(Ok(RepoInfo {
        default_branch: "main".into(),
        visibility: "private".into(),
        private: true,
        allow_merge_commit: false,
        allow_squash_merge: true,
        allow_rebase_merge: false,
    }));
    forge.set_tree(
        FILES
            .iter()
            .map(|(path, _)| TreeBlob {
                path: path.to_string(),
                sha: fixture.blob(path),
            })
            .collect(),
    );
    let mut forge_request = request.keys;
    forge_request.warm.as_mut().unwrap().url = "https://github.com/owner/app.git".into();
    let vars = fixture.env(&[]);
    let from_forge = keys_from_forge(forge.as_ref(), &forge_request, &|name| {
        vars.get(name).cloned()
    });
    let keys: Vec<String> = from_forge
        .iter()
        .map(|outcome| outcome.keys.as_ref().unwrap().key.clone())
        .collect();
    assert_eq!(keys, [cargo.clone(), npm.clone()]);

    let written = fs::read_to_string(fixture.output()).unwrap();
    let expected = format!(
        "{}key-set={}\ncommit={}\n",
        cache_words::render_outputs(&from_forge, DELIMITER),
        cache_key::key_set(&[&cargo, &npm]),
        fixture.head()
    );
    assert_eq!(written, expected);
    assert!(written.contains(&format!("key-0={cargo}\n")), "{written}");
    assert!(
        written.contains(&format!(
            "restore-0<<{DELIMITER}\nbongos.ci.cargo.\nbongos.ci.old.\n{DELIMITER}\n"
        )),
        "{written}"
    );
    assert_eq!(
        fixture.git(&fixture.clone_dir(), &["rev-parse", "HEAD"]),
        fixture.head()
    );
    assert!(fixture.clone_dir().join("crates/deep/b.rs").is_file());
    for text in [&written, &log] {
        assert!(!text.contains(TOKEN), "{text}");
    }
}

#[test]
fn a_missing_key_file_fails_naming_the_file_and_the_cache_and_writes_nothing() {
    let fixture = Fixture::new(FILES);
    let caches = vec![
        cache("cargo", &["Cargo.lock"], &["crates"]),
        cache("gradle", &["gradle.lockfile"], &[]),
    ];
    let request = request(&fixture.url(), caches, "true");
    let (code, log) = fixture.run(Phase::Checkout, &request, &fixture.env(&[]));
    assert_eq!(code, 1, "{log}");
    let message = cache_key::KeyError::MissingFile {
        cache: "gradle".into(),
        file: "gradle.lockfile".into(),
    }
    .to_string();
    assert_eq!(
        message,
        "cache `gradle`: key file `gradle.lockfile` is missing from the warm repository"
    );
    assert!(log.contains(&message), "{log}");
    assert!(!fixture.output().exists());

    // A key folder with no file fails the same way.
    let request = self::request(&fixture.url(), vec![cache("npm", &[], &["mobile"])], "true");
    let (code, log) = fixture.run(Phase::Checkout, &request, &fixture.env(&[]));
    assert_eq!(code, 1, "{log}");
    assert!(
        log.contains("cache `npm`: key file `mobile` is missing from the warm repository"),
        "{log}"
    );
    assert!(!fixture.output().exists());
}

#[test]
fn a_leftover_clone_that_is_not_valid_is_removed_and_cloned_again() {
    let fixture = Fixture::new(FILES);
    let clone = fixture.clone_dir();
    // What a git killed midway leaves: a `.git` whose HEAD resolves to nothing.
    fs::create_dir_all(clone.join(".git")).unwrap();
    fs::write(clone.join(".git").join("HEAD"), "garbage\n").unwrap();
    fs::write(clone.join("stale-file"), "stale").unwrap();

    let request = request(&fixture.url(), two_caches(), "true");
    let (code, log) = fixture.run(Phase::Checkout, &request, &fixture.env(&[]));
    assert_eq!(code, 0, "{log}");
    assert!(!clone.join("stale-file").exists());
    assert_eq!(fixture.git(&clone, &["rev-parse", "HEAD"]), fixture.head());
}

#[test]
fn a_valid_clone_is_fetched_again_and_moved_to_the_new_tip() {
    let fixture = Fixture::new(FILES);
    let request = request(&fixture.url(), two_caches(), "true");
    let (code, log) = fixture.run(Phase::Checkout, &request, &fixture.env(&[]));
    assert_eq!(code, 0, "{log}");
    let first = fs::read_to_string(fixture.output()).unwrap();
    let marker = fixture.clone_dir().join("untracked-marker");
    fs::write(&marker, "kept").unwrap();

    fixture.commit(&[("Cargo.lock", "lock two\n")], "two");
    fs::remove_file(fixture.output()).unwrap();
    let (code, log) = fixture.run(Phase::Checkout, &request, &fixture.env(&[]));
    assert_eq!(code, 0, "{log}");
    let second = fs::read_to_string(fixture.output()).unwrap();
    // Reused in place, at the new commit, with the new key.
    assert!(marker.exists());
    assert_eq!(
        fixture.git(&fixture.clone_dir(), &["rev-parse", "HEAD"]),
        fixture.head()
    );
    assert!(
        second.contains(&format!("commit={}\n", fixture.head())),
        "{second}"
    );
    let key_line = |text: &str| {
        text.lines()
            .find(|line| line.starts_with("key-0="))
            .unwrap()
            .to_string()
    };
    assert_ne!(key_line(&first), key_line(&second));
}

#[test]
fn a_clone_that_fails_fails_the_phase_and_writes_no_output() {
    let fixture = Fixture::new(FILES);
    let missing = format!("file://{}", fixture.base.join("missing.git").display());
    let request = request(&missing, two_caches(), "true");
    let (code, log) = fixture.run(Phase::Checkout, &request, &fixture.env(&[]));
    assert_eq!(code, 1, "{log}");
    assert!(log.contains("checkout failed; nothing written"), "{log}");
    assert!(log.contains("app") && log.contains(SECRET), "{log}");
    assert!(!log.contains(TOKEN), "{log}");
    assert!(!fixture.output().exists());
}

#[test]
fn the_build_environment_holds_the_base_and_warm_env_but_no_secret() {
    let base: Vec<(String, String)> = [
        ("PATH", "/usr/bin"),
        ("HOME", "/home/runner"),
        ("RUNNER_TEMP", "/tmp/runner"),
        (SECRET, TOKEN),
        ("GITHUB_TOKEN", "actions-token"),
        ("GIT_ASKPASS", "/bin/echo"),
        ("GIT_CONFIG_GLOBAL", "/etc/creds"),
        ("UNLISTED", "x"),
    ]
    .iter()
    .map(|(name, value)| (name.to_string(), value.to_string()))
    .collect();
    let warm_env = BTreeMap::from([
        ("CARGO_INCREMENTAL".to_string(), "0".to_string()),
        ("OTHER_SECRET".to_string(), "planted".to_string()),
        ("GIT_CONFIG_COUNT".to_string(), "1".to_string()),
    ]);
    let secrets = vec![SECRET.to_string(), "OTHER_SECRET".to_string()];
    let env: BTreeMap<String, String> = build_env(&base, &warm_env, &secrets).into_iter().collect();
    assert_eq!(
        env,
        BTreeMap::from([
            ("CARGO_INCREMENTAL".to_string(), "0".to_string()),
            ("HOME".to_string(), "/home/runner".to_string()),
            ("PATH".to_string(), "/usr/bin".to_string()),
            ("RUNNER_TEMP".to_string(), "/tmp/runner".to_string()),
        ])
    );
    // A secret that shares a base variable's name is dropped too.
    let env = build_env(&base, &BTreeMap::new(), &["HOME".to_string()]);
    assert!(env.iter().all(|(name, _)| name != "HOME"), "{env:?}");
    assert!(!BASE_VARIABLES.iter().any(|name| name.starts_with("GIT_")));
}

fn clone_env(warm: &[(&str, &str)]) -> BTreeMap<String, String> {
    let warm_env: BTreeMap<String, String> = warm
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    build_env_in(&[], &warm_env, &[], Path::new("/state/repositories/app"))
        .into_iter()
        .collect()
}

#[test]
fn sccache_use_makes_the_build_env_hash_paths_relative_to_the_clone() {
    let env = clone_env(&[("RUSTC_WRAPPER", "sccache")]);
    assert_eq!(env["SCCACHE_BASEDIRS"], "/state/repositories/app");
    let env = clone_env(&[("SCCACHE_DIR", "/cache")]);
    assert_eq!(env["SCCACHE_BASEDIRS"], "/state/repositories/app");
}

#[test]
fn a_set_sccache_basedirs_wins_in_the_build_env() {
    let env = clone_env(&[
        ("RUSTC_WRAPPER", "/usr/bin/sccache"),
        ("SCCACHE_BASEDIRS", "/mine"),
    ]);
    assert_eq!(env["SCCACHE_BASEDIRS"], "/mine");
}

#[test]
fn no_sccache_means_no_sccache_basedirs_in_the_build_env() {
    assert!(!clone_env(&[("RUSTC_WRAPPER", "other")]).contains_key("SCCACHE_BASEDIRS"));
    assert!(!clone_env(&[]).contains_key("SCCACHE_BASEDIRS"));
}

#[test]
fn the_build_runs_in_the_clone_with_no_secret_in_its_environment() {
    let fixture = Fixture::new(FILES);
    let request = request(
        &fixture.url(),
        two_caches(),
        "pwd > ran-here; env > seen-env",
    );
    let vars = fixture.env(&[
        ("OTHER_SECRET", "other-planted-secret"),
        ("GITHUB_TOKEN", "actions-planted-token"),
        ("GIT_ASKPASS", "/bin/echo"),
    ]);
    let (code, log) = fixture.run(Phase::Checkout, &request, &vars);
    assert_eq!(code, 0, "{log}");
    let (code, log) = fixture.run(Phase::Build, &request, &vars);
    assert_eq!(code, 0, "{log}");
    let clone = fixture.clone_dir();
    assert_eq!(
        fs::read_to_string(clone.join("ran-here")).unwrap().trim(),
        clone.display().to_string()
    );
    let seen = fs::read_to_string(clone.join("seen-env")).unwrap();
    assert!(
        seen.lines().any(|line| line == "CARGO_INCREMENTAL=0"),
        "{seen}"
    );
    for planted in [
        TOKEN,
        SECRET,
        "other-planted-secret",
        "OTHER_SECRET",
        "actions-planted-token",
        "GITHUB_TOKEN",
        "GIT_ASKPASS",
        OUTPUT_ENV,
    ] {
        assert!(!seen.contains(planted), "{planted} in {seen}");
    }
}

#[test]
fn a_failing_build_fails_the_phase_with_its_status_and_output_tail() {
    let fixture = Fixture::new(FILES);
    let request = request(&fixture.url(), two_caches(), "echo boom-line; exit 3");
    let vars = fixture.env(&[]);
    let (code, log) = fixture.run(Phase::Checkout, &request, &vars);
    assert_eq!(code, 0, "{log}");
    let (code, log) = fixture.run(Phase::Build, &request, &vars);
    assert_eq!(code, 1, "{log}");
    assert!(log.contains("exit status 3"), "{log}");
    assert!(log.contains("boom-line"), "{log}");
}

#[test]
fn the_build_runs_with_no_credential_helper_in_the_clone() {
    let fixture = Fixture::new(FILES);
    let request = request(
        &fixture.url(),
        two_caches(),
        "git config --local --get-all credential.helper > helper-seen; true",
    );
    let vars = fixture.env(&[]);
    let (code, log) = fixture.run(Phase::Checkout, &request, &vars);
    assert_eq!(code, 0, "{log}");
    let config = fixture.clone_dir().join(".git").join("config");
    assert!(
        fs::read_to_string(&config).unwrap().contains("helper"),
        "checkout wrote no helper"
    );
    let (code, log) = fixture.run(Phase::Build, &request, &vars);
    assert_eq!(code, 0, "{log}");
    let seen = fs::read_to_string(fixture.clone_dir().join("helper-seen")).unwrap();
    assert_eq!(seen, "\n");
    assert!(
        !fs::read_to_string(&config)
            .unwrap()
            .contains("--git-credential")
    );
}

#[test]
fn a_repository_name_that_is_not_a_plain_folder_name_fails_the_build() {
    let fixture = Fixture::new(FILES);
    let mut request = request(&fixture.url(), two_caches(), "touch ran");
    request.keys.warm.as_mut().unwrap().name = "../x".to_string();
    let (code, log) = fixture.run(Phase::Build, &request, &fixture.env(&[]));
    assert_eq!(code, 1, "{log}");
    assert!(log.contains("not a plain folder name"), "{log}");
}

#[test]
fn a_build_with_no_clone_fails_and_runs_nothing() {
    let fixture = Fixture::new(FILES);
    let request = request(&fixture.url(), two_caches(), "true");
    let (code, log) = fixture.run(Phase::Build, &request, &fixture.env(&[]));
    assert_eq!(code, 1, "{log}");
    assert!(log.contains("--phase checkout first"), "{log}");
}

#[test]
fn a_plan_that_does_not_load_or_a_profile_with_no_warm_run_fails() {
    let fixture = Fixture::new(FILES);
    let (code, log) = fixture.run_answer(
        Phase::Checkout,
        &json!({ "plan_error": "profile.toml: bad" }),
        &fixture.env(&[]),
    );
    assert_eq!(code, 1);
    assert!(log.contains("plan could not be loaded"), "{log}");

    let mut request = request(&fixture.url(), two_caches(), "true");
    request.run = None;
    let (code, log) = fixture.run(Phase::Checkout, &request, &fixture.env(&[]));
    assert_eq!(code, 1);
    assert!(log.contains("declares no [warm] run"), "{log}");
    assert!(!fixture.clone_dir().exists());
    assert!(!fixture.output().exists());
}

const PROFILE: &str = r#"
schema = 1
name = "ci"
[runner]
labels = ["ubuntu-24.04"]
[[cache]]
name = "cargo"
paths = ["{home}/.cargo/registry"]
key_files_in = ["crates"]
writer = "warm"
[warm]
run = "cargo build"
repository = "app"
every_hours = 6
[warm.env]
CARGO_INCREMENTAL = "0"
"#;

fn plan() -> HostedPlan {
    let profile = bongos_project_profile_model::parse_profile("profile.toml", PROFILE).unwrap();
    let problems = validate("profile.toml", &profile, &Rules::with_defaults(Vec::new()));
    assert!(problems.is_empty(), "{problems:?}");
    let mut fixture = host_is_project();
    fixture.profiles = vec![profile];
    fixture.hosted.cache.keyed = true;
    fixture.project = toml::from_str(
        "title = \"x\"\nrepositories = [\"app\"]\n[code_repository.app]\nurl = \"https://github.com/owner/app.git\"\ntoken = \"APP_TOKEN\"\n",
    )
    .unwrap();
    fixture.build().unwrap()
}

#[test]
fn the_host_answers_the_warm_run_the_keys_and_the_secret_names_of_the_plan() {
    let plan = plan();
    let request = warm_request(&plan, "ci");
    assert_eq!(request.keys, cache_words::key_request(&plan, "ci"));
    let run = request.run.as_ref().unwrap();
    assert_eq!(run.run, "cargo build");
    assert_eq!(
        run.env.get("CARGO_INCREMENTAL").map(String::as_str),
        Some("0")
    );
    assert!(request.secrets.contains(&SECRET.to_string()), "{request:?}");
    for secret in &plan.secrets {
        assert!(request.secrets.contains(&secret.name), "{request:?}");
    }
    let answer = answer_of(Ok(&plan), "ci");
    let back: WarmRequest = serde_json::from_value(answer["request"].clone()).unwrap();
    assert_eq!(back, request);
    assert!(warm_request(&plan, "other").run.is_none());
    assert_eq!(
        answer_of(Err(&"bad".to_string()), "ci"),
        json!({ "plan_error": "bad" })
    );
}

#[test]
fn the_arguments_name_a_profile_and_a_phase() {
    let args =
        |text: &str| -> Vec<String> { text.split_whitespace().map(str::to_string).collect() };
    assert_eq!(
        parse_args(&args("--profile ci --phase checkout")),
        Ok(("ci".to_string(), Phase::Checkout))
    );
    assert_eq!(
        parse_args(&args("--phase build --profile ci")),
        Ok(("ci".to_string(), Phase::Build))
    );
    assert!(
        parse_args(&args("--phase build"))
            .unwrap_err()
            .contains("--profile")
    );
    assert!(
        parse_args(&args("--profile ci"))
            .unwrap_err()
            .contains("--phase")
    );
    assert!(
        parse_args(&args("--profile ci --phase warm"))
            .unwrap_err()
            .contains("not a phase")
    );
    assert!(
        parse_args(&args("--profile ci --phase build --x"))
            .unwrap_err()
            .contains("unknown argument --x")
    );
    assert_eq!(
        parse_args(&args("--profile ci --phase install")),
        Ok(("ci".to_string(), Phase::Install))
    );
    assert!(WARM_PROCESS.contains("github warm"));
}

/// A temporary runner for the install phase: an empty `HOME`, a project checkout holding the
/// profile folder `ci`, and a state directory with the clone folder of the warm repository.
struct Runner {
    _temp: tempfile::TempDir,
    base: PathBuf,
    home: PathBuf,
    project: PathBuf,
}

impl Runner {
    fn new(profile: &str, files: &[(&str, &str)]) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(temp.path()).unwrap();
        // `{base}` in the profile text is the temporary folder that holds `HOME` and the state.
        let profile = profile.replace("{base}", &base.display().to_string());
        let home = base.join("home");
        let project = base.join("project");
        let folder = project.join("definitions/profiles/ci");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&folder).unwrap();
        fs::create_dir_all(base.join("state").join(REPOSITORIES_DIR).join("app")).unwrap();
        fs::write(folder.join("profile.toml"), profile).unwrap();
        for (path, contents) in files {
            let path = folder.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
        Self {
            _temp: temp,
            base,
            home,
            project,
        }
    }

    fn clone_dir(&self) -> PathBuf {
        self.base.join("state").join(REPOSITORIES_DIR).join("app")
    }

    fn run(&self, extra: &[(&str, &str)]) -> (i32, String) {
        let mut vars = BTreeMap::from([
            ("HOME".to_string(), self.home.display().to_string()),
            (
                PROJECT_DIR_ENV.to_string(),
                self.project.display().to_string(),
            ),
            (
                "PATH".to_string(),
                std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string()),
            ),
            (SECRET.to_string(), TOKEN.to_string()),
        ]);
        for (name, value) in extra {
            vars.insert(name.to_string(), value.to_string());
        }
        let answer = json!({ "request": serde_json::to_value(request("file:///none", Vec::new(), "true")).unwrap() });
        let mut lines: Vec<String> = Vec::new();
        let code = run_answer_with(
            Phase::Install,
            &answer,
            &|name| vars.get(name).cloned(),
            &self.base.join("state"),
            &self.base.join("bongos-headless"),
            DELIMITER,
            Vec::new(),
            &mut |line| lines.push(line.to_string()),
        );
        (code, lines.join("\n"))
    }
}

const SCHEMA_LINE: &str = "schema = 1\nname = \"ci\"\n";

#[test]
fn install_steps_run_in_declared_order_under_a_temp_home() {
    let profile = format!(
        "{SCHEMA_LINE}[warm]\nrun = \"true\"\ninstall = [\"second\", \"first\", \"dirs\", \"conf\"]\n\
[[install]]\nid = \"first\"\nrun_command = {{ script = \"first.sh\" }}\n\
[[install]]\nid = \"second\"\nrun_command = {{ script = \"second.sh\", args = [\"x y\"] }}\n\
[[install]]\nid = \"dirs\"\nmake_directory = [\"{{home}}/made/deep\"]\n\
[[install]]\nid = \"conf\"\nwrite_file = {{ template = \"conf.tpl\", path = \"{{home}}/made/conf\" }}\n"
    );
    let runner = Runner::new(
        &profile,
        &[
            (
                "first.sh",
                "echo first >> \"$HOME/order\"; pwd > \"$HOME/cwd\"; echo \"$BONGOS_PROFILE\" > \"$HOME/slug\"; echo \"$CARGO_INCREMENTAL\" > \"$HOME/warm-env\"\n",
            ),
            ("second.sh", "echo \"second $1\" >> \"$HOME/order\"\n"),
            ("conf.tpl", "home={home}\n"),
        ],
    );
    let (code, log) = runner.run(&[]);
    assert_eq!(code, 0, "{log}");
    let home = |name: &str| fs::read_to_string(runner.home.join(name)).unwrap();
    assert_eq!(home("order"), "second x y\nfirst\n");
    assert_eq!(home("cwd").trim(), runner.clone_dir().display().to_string());
    assert_eq!(home("slug").trim(), "ci");
    assert_eq!(home("warm-env").trim(), "0");
    assert!(runner.home.join("made/deep").is_dir());
    assert_eq!(
        home("made/conf"),
        format!("home={}\n", runner.home.display())
    );
}

#[test]
fn an_install_script_with_a_bash_shebang_runs_under_bash_and_its_skip_if_too() {
    let profile = format!(
        "{SCHEMA_LINE}[warm]\nrun = \"true\"\ninstall = [\"bashy\"]\n\
[[install]]\nid = \"bashy\"\nrun_command = {{ script = \"bashy.sh\", skip_if = \"check.sh\" }}\n"
    );
    let bash = "#!/usr/bin/env bash\nset -o pipefail\n";
    let runner = Runner::new(
        &profile,
        &[
            (
                "check.sh",
                &format!("{bash}[[ -n x ]] && echo checked >> \"$HOME/checks\"\nexit 1\n"),
            ),
            (
                "bashy.sh",
                &format!("{bash}[[ -n x ]] && echo ran > \"$HOME/ran\"\n"),
            ),
        ],
    );
    let (code, log) = runner.run(&[]);
    assert_eq!(code, 0, "{log}");
    assert_eq!(
        fs::read_to_string(runner.home.join("checks")).unwrap(),
        "checked\n"
    );
    assert_eq!(
        fs::read_to_string(runner.home.join("ran")).unwrap(),
        "ran\n"
    );
}

#[test]
fn an_unknown_install_entry_fails_naming_it_and_runs_nothing() {
    let profile = format!(
        "{SCHEMA_LINE}[warm]\nrun = \"true\"\ninstall = [\"one\", \"ghost-step\"]\n\
[[install]]\nid = \"one\"\nrun_command = {{ script = \"one.sh\" }}\n"
    );
    let runner = Runner::new(&profile, &[("one.sh", "echo ran > \"$HOME/ran\"\n")]);
    let (code, log) = runner.run(&[]);
    assert_eq!(code, 1, "{log}");
    assert!(log.contains("ghost-step"), "{log}");
    assert!(!runner.home.join("ran").exists());
}

#[test]
fn a_planted_secret_and_a_git_variable_are_absent_from_a_steps_environment() {
    let profile = format!(
        "{SCHEMA_LINE}[[install]]\nid = \"seen\"\nrun_command = {{ script = \"seen.sh\" }}\n"
    );
    let runner = Runner::new(&profile, &[("seen.sh", "env > \"$HOME/seen-env\"\n")]);
    let (code, log) = runner.run(&[
        ("OTHER_SECRET", "other-planted-secret"),
        ("GIT_ASKPASS", "/bin/echo"),
        ("GIT_CONFIG_GLOBAL", "/nowhere"),
    ]);
    assert_eq!(code, 0, "{log}");
    let seen = fs::read_to_string(runner.home.join("seen-env")).unwrap();
    assert!(
        seen.lines().any(|line| line == "BONGOS_PROFILE=ci"),
        "{seen}"
    );
    for planted in [
        TOKEN,
        SECRET,
        "other-planted-secret",
        "OTHER_SECRET",
        "GIT_ASKPASS",
        "GIT_CONFIG_GLOBAL",
    ] {
        assert!(!seen.contains(planted), "{planted} in {seen}");
    }
}

#[test]
fn a_secret_bound_step_is_refused_and_nothing_runs() {
    let profile = format!(
        "{SCHEMA_LINE}[warm]\nrun = \"true\"\ninstall = [\"before\", \"vars\"]\n\
[[variable]]\nname = \"API_KEY\"\nscope = \"env\"\nsecret = \"API_SECRET\"\n\
[[install]]\nid = \"before\"\nrun_command = {{ script = \"before.sh\" }}\n\
[[install]]\nid = \"vars\"\nset_variable = \"env\"\n"
    );
    let runner = Runner::new(&profile, &[("before.sh", "echo ran > \"$HOME/ran\"\n")]);
    let (code, log) = runner.run(&[]);
    assert_eq!(code, 1, "{log}");
    assert!(log.contains("bound to secret API_SECRET"), "{log}");
    assert!(!log.contains("install step `before`: run"), "{log}");
    assert!(!runner.home.join("ran").exists());
}

#[test]
fn a_make_directory_outside_home_is_refused_and_not_made() {
    let profile = format!(
        "{SCHEMA_LINE}[[install]]\nid = \"dir\"\nmake_directory = [\"{{base}}/outside-dir\"]\n"
    );
    let runner = Runner::new(&profile, &[]);
    let (code, log) = runner.run(&[]);
    assert_eq!(code, 1, "{log}");
    assert!(log.contains("install step `dir`"), "{log}");
    assert!(!runner.base.join("outside-dir").exists());
}

#[test]
fn a_write_outside_home_is_refused_by_path_dotdot_and_symlink() {
    let outside = |name: &str| format!("{{home}}/../{name}");
    for (case, path, link) in [
        ("absolute", "{base}/absolute-never".to_string(), false),
        ("dotdot", outside("escaped"), false),
        ("symlink", "{home}/link/file".to_string(), true),
    ] {
        let profile = format!(
            "{SCHEMA_LINE}[[install]]\nid = \"write\"\nwrite_file = {{ template = \"t.tpl\", path = \"{path}\" }}\n\
[[install]]\nid = \"dir\"\nmake_directory = [\"{path}-dir\"]\n"
        );
        let runner = Runner::new(&profile, &[("t.tpl", "x\n")]);
        let elsewhere = runner.base.join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        if link {
            std::os::unix::fs::symlink(&elsewhere, runner.home.join("link")).unwrap();
        }
        let (code, log) = runner.run(&[]);
        assert_eq!(code, 1, "{case}: {log}");
        assert!(log.contains("install step"), "{case}: {log}");
        assert!(fs::read_dir(&elsewhere).unwrap().next().is_none(), "{case}");
        assert!(!runner.base.join("escaped").exists(), "{case}");
        assert!(!runner.base.join("absolute-never").exists(), "{case}");
    }
}

#[test]
fn a_failed_step_fails_the_job_unless_it_continues_on_failure() {
    let profile = format!(
        "{SCHEMA_LINE}[[install]]\nid = \"soft\"\nrun_command = {{ script = \"fail.sh\", continue_on_failure = true }}\n\
[[install]]\nid = \"after\"\nrun_command = {{ script = \"after.sh\" }}\n\
[[install]]\nid = \"hard\"\nrun_command = {{ script = \"fail.sh\" }}\n\
[[install]]\nid = \"never\"\nrun_command = {{ script = \"never.sh\" }}\n"
    );
    let runner = Runner::new(
        &profile,
        &[
            ("fail.sh", "echo boom; exit 3\n"),
            ("after.sh", "echo ok > \"$HOME/after\"\n"),
            ("never.sh", "echo no > \"$HOME/never\"\n"),
        ],
    );
    let (code, log) = runner.run(&[]);
    assert_eq!(code, 1, "{log}");
    assert!(log.contains("install step `hard` failed"), "{log}");
    assert!(log.contains("exit status 3"), "{log}");
    assert!(runner.home.join("after").exists());
    assert!(!runner.home.join("never").exists());
}

#[test]
fn a_profile_with_no_install_steps_succeeds_and_says_so() {
    let runner = Runner::new(SCHEMA_LINE, &[]);
    let (code, log) = runner.run(&[]);
    assert_eq!(code, 0, "{log}");
    assert!(log.contains("no install steps"), "{log}");
}

#[test]
fn the_job_log_hides_a_secret_that_holds_another_in_either_order() {
    for values in [["abc", "abcdef"], ["abcdef", "abc"]] {
        let fixture = Fixture::new(FILES);
        // The clone fails on a missing path, which git repeats in its message.
        let mut request = request("file:///nowhere/xabcdefx.git", two_caches(), "true");
        request.secrets = vec!["FIRST_SECRET".to_string(), "SECOND_SECRET".to_string()];
        let vars = fixture.env(&[("FIRST_SECRET", values[0]), ("SECOND_SECRET", values[1])]);
        let (code, log) = fixture.run(Phase::Checkout, &request, &vars);
        assert_eq!(code, 1, "{log}");
        assert!(log.contains("checkout failed"), "{log}");
        assert!(log.contains("x<redacted>x"), "{log}");
        // The fixture's random directory name is not part of what is checked.
        let log = log.replace(&fixture.base.display().to_string(), "<base>");
        assert!(!log.contains("def"), "{log}");
    }
}

#[test]
fn the_job_log_hides_the_token_rows_of_the_shared_table() {
    let mut ran = 0;
    for case in bongos_redact::cases::CASES
        .iter()
        .filter(|case| case.kind == bongos_redact::cases::Kind::Values)
        .filter(|case| case.name.starts_with("token-") && case.values.len() <= 2)
        .filter(|case| !case.hidden.is_empty())
    {
        let fixture = Fixture::new(FILES);
        // The clone fails on a missing path, which git repeats in its message.
        let url = format!("file:///nowhere/x{}x.git", case.values[0]);
        let mut request = request(&url, two_caches(), "true");
        request.secrets = vec!["FIRST_SECRET".to_string(), "SECOND_SECRET".to_string()];
        let extra: Vec<(&str, &str)> = ["FIRST_SECRET", "SECOND_SECRET"]
            .into_iter()
            .zip(case.values.iter().copied())
            .collect();
        let vars = fixture.env(&extra);
        let (code, log) = fixture.run(Phase::Checkout, &request, &vars);
        assert_eq!(code, 1, "case {}", case.name);
        assert!(log.contains("x<redacted>x"), "case {}: {log}", case.name);
        // The fixture's random directory name is not part of what is checked; the table's kept
        // strings are text of the case, not of git's message.
        let log = log.replace(&fixture.base.display().to_string(), "<base>");
        let hidden_only = bongos_redact::cases::Case { kept: &[], ..*case };
        bongos_redact::check::assert_hidden(&hidden_only, &log);
        ran += 1;
    }
    assert!(ran > 0);
}
