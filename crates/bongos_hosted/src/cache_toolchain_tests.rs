//! The toolchain part of the cache keys: `key_toolchain` commands under the cache limits setting.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use bongos_forge::{FakeForge, RepoInfo, TreeBlob};
use bongos_hosted_model::cache_key;
use bongos_hosted_model::plan::HostedPlan;
use bongos_hosted_model::plan::fixtures::host_is_project;
use bongos_project_profile_model::validate::{Rules, validate};

use crate::cache_words::{
    KeyRequest, OUTPUT_ENV, TOOL_TIMEOUT, ToolClock, ToolCommand, ToolProcess, ToolRunner,
    Toolchain, key_request, keys_from_forge_with, prepare_clone_with, redact_token, render_outputs,
    run_cache_key_with,
};
use crate::checkouts::GitSetup;
use crate::warm_job;

const TOKEN: &str = "s3cr3t-repository-token-value";
const ACTIONS_TOKEN: &str = "actions-token-value";
const DELIMITER: &str = "EOF_TEST";
const HOME: &str = "/home/runner-test";
const PATH: &str = "/usr/local/bin:/usr/bin";

/// A keyed cache with two toolchain commands, one with doubled spaces.
const PROFILE: &str = r#"
schema = 1
name = "ci"
[runner]
labels = ["ubuntu-24.04"]
[[cache]]
name = "cargo"
paths = ["{home}/.cargo/registry"]
key_files_in = ["crates"]
restore_prefixes = ["{cache}", "bongos.ci.old."]
writer = "warm"
key_toolchain = ["rustc --version", "cargo  --version"]
[warm]
run = "cargo build"
repository = "app"
every_hours = 6
"#;

const TREE: [(&str, &str); 2] = [("README.md", "sha-readme"), ("crates/a.rs", "sha-a")];

fn plan(cache_limits: bool) -> HostedPlan {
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
    fixture.build().unwrap().with_cache_limits(cache_limits)
}

fn request(cache_limits: bool) -> KeyRequest {
    key_request(&plan(cache_limits), "ci")
}

fn forge() -> std::sync::Arc<FakeForge> {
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
        TREE.iter()
            .map(|(path, sha)| TreeBlob {
                path: path.to_string(),
                sha: sha.to_string(),
            })
            .collect(),
    );
    forge
}

fn blobs() -> BTreeMap<String, String> {
    TREE.iter()
        .map(|(path, sha)| (path.to_string(), sha.to_string()))
        .collect()
}

/// What a fake command does: print, fail, or never end.
#[derive(Clone)]
enum Act {
    Print(&'static str),
    Fail,
    Hang,
}

/// A runner that answers each command line from a table and records what it started.
struct FakeRunner {
    acts: BTreeMap<String, Act>,
    started: RefCell<Vec<ToolCommand>>,
    killed: Rc<Cell<usize>>,
    /// The directories that exist; `None` when every one does.
    dirs: Option<Vec<PathBuf>>,
}

impl FakeRunner {
    fn new(acts: &[(&str, Act)]) -> Self {
        Self {
            acts: acts
                .iter()
                .map(|(line, act)| (line.to_string(), act.clone()))
                .collect(),
            started: RefCell::new(Vec::new()),
            killed: Rc::new(Cell::new(0)),
            dirs: None,
        }
    }

    /// The runner with no directory at all.
    fn without_dirs(mut self) -> Self {
        self.dirs = Some(Vec::new());
        self
    }

    fn rust(version: &'static str) -> Self {
        Self::new(&[
            ("rustc --version", Act::Print(version)),
            ("cargo --version", Act::Print("cargo 1.80.0\n")),
        ])
    }
}

struct FakeProcess {
    act: Act,
    killed: Rc<Cell<usize>>,
}

impl ToolProcess for FakeProcess {
    fn finished(&mut self) -> Option<Result<Vec<u8>, String>> {
        match &self.act {
            Act::Print(text) => Some(Ok(text.as_bytes().to_vec())),
            Act::Fail => Some(Err("exited with 1".into())),
            Act::Hang => None,
        }
    }

    fn kill(&mut self) {
        self.killed.set(self.killed.get() + 1);
    }
}

impl ToolRunner for FakeRunner {
    fn start(&self, command: &ToolCommand) -> Result<Box<dyn ToolProcess>, String> {
        self.started.borrow_mut().push(command.clone());
        let line = std::iter::once(command.program.as_str())
            .chain(command.args.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ");
        let act = self.acts.get(&line).cloned().ok_or("not found")?;
        Ok(Box::new(FakeProcess {
            act,
            killed: self.killed.clone(),
        }))
    }

    fn is_dir(&self, path: &Path) -> bool {
        self.dirs
            .as_ref()
            .is_none_or(|dirs| dirs.iter().any(|dir| dir == path))
    }
}

/// A clock that moves only when paused.
struct FakeClock {
    start: Instant,
    elapsed: Cell<Duration>,
}

impl FakeClock {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            elapsed: Cell::new(Duration::ZERO),
        }
    }
}

impl ToolClock for FakeClock {
    fn now(&self) -> Instant {
        self.start + self.elapsed.get()
    }

    fn pause(&self, pause: Duration) {
        self.elapsed.set(self.elapsed.get() + pause);
    }
}

/// A job's environment: tokens, `PATH`, `HOME` and the output file.
struct Job {
    vars: BTreeMap<String, String>,
    _dir: tempfile::TempDir,
    output: PathBuf,
}

impl Job {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("github_output");
        let vars = BTreeMap::from([
            ("APP_TOKEN".to_string(), TOKEN.to_string()),
            ("GITHUB_TOKEN".to_string(), ACTIONS_TOKEN.to_string()),
            ("HOME".to_string(), HOME.to_string()),
            ("PATH".to_string(), PATH.to_string()),
            (OUTPUT_ENV.to_string(), output.display().to_string()),
        ]);
        Self {
            vars,
            _dir: dir,
            output,
        }
    }

    /// `cache-key` with `runner` on `clock`: the written outputs and the log.
    fn run(
        &self,
        request: &KeyRequest,
        runner: &FakeRunner,
        clock: &FakeClock,
    ) -> (String, Vec<String>) {
        let mut lines = Vec::new();
        let code = run_cache_key_with(
            forge().as_ref(),
            request,
            &|name| self.vars.get(name).cloned(),
            runner,
            clock,
            DELIMITER,
            &mut |line| lines.push(line.to_string()),
        );
        assert_eq!(code, 0);
        let written = std::fs::read_to_string(&self.output).unwrap_or_default();
        (written, lines)
    }
}

/// The key and restore list `cache-key` writes for the one cache.
fn key_and_restore(written: &str) -> (String, Vec<String>) {
    let mut lines = written.lines();
    let key = lines
        .next()
        .unwrap()
        .strip_prefix("key-0=")
        .unwrap()
        .to_string();
    let restore = lines
        .skip(1)
        .take_while(|line| *line != DELIMITER)
        .map(str::to_string)
        .collect();
    (key, restore)
}

#[test]
fn cache_key_toolchain_empty_keeps_the_pinned_key() {
    // The first 32 hex digits of the SHA-256 of `file crates/a.rs sha-a`, as before toolchains.
    const PINNED: &str = "bongos.ci.cargo.a7944472acd6e5e8a347508a99bd0782";
    let files = [("crates/a.rs", "sha-a")];
    assert_eq!(cache_key::key("ci", "cargo", files), PINNED);
    assert_eq!(cache_key::key_with_tools("ci", "cargo", files, &[]), PINNED);

    // The setting off: no command reaches the request, none runs, and the key is today's.
    let off = request(false);
    assert!(off.caches[0].key_toolchain.is_empty());
    let job = Job::new();
    let runner = FakeRunner::new(&[]);
    let (written, _) = job.run(&off, &runner, &FakeClock::new());
    assert!(runner.started.borrow().is_empty());
    assert_eq!(
        written,
        format!(
            "key-0={PINNED}\nrestore-0<<{DELIMITER}\nbongos.ci.cargo.\nbongos.ci.old.\n{DELIMITER}\n"
        )
    );
}

#[test]
fn cache_key_toolchain_a_changed_output_changes_the_key_and_restore_prefixes() {
    let on = request(true);
    assert_eq!(
        on.caches[0].key_toolchain,
        ["rustc --version", "cargo  --version"]
    );
    let (old_key, old_restore) = key_and_restore(
        &Job::new()
            .run(&on, &FakeRunner::rust("rustc 1.80.0\n"), &FakeClock::new())
            .0,
    );
    let (new_key, new_restore) = key_and_restore(
        &Job::new()
            .run(&on, &FakeRunner::rust("rustc 1.81.0\n"), &FakeClock::new())
            .0,
    );
    assert_ne!(old_key, new_key);
    assert_ne!(old_restore, new_restore);
    for (key, restore) in [(&old_key, &old_restore), (&new_key, &new_restore)] {
        // `bongos.ci.cargo.t<12 hex>.<32 hex>`, read back as a key.
        let own = &key[..key.len() - cache_key::KEY_HEX];
        assert!(own.starts_with("bongos.ci.cargo.t"), "{key}");
        assert_eq!(own.len(), "bongos.ci.cargo.t.".len() + 12, "{key}");
        assert!(cache_key::parse(key).is_some(), "{key}");
        // Every prefix, the foreign one too, is narrowed to the toolchain.
        assert_eq!(restore, &[own.to_string()]);
    }
}

#[test]
fn cache_key_toolchain_a_failing_command_gives_no_key_and_says_so() {
    for act in [Act::Fail, Act::Print(""), Act::Print(" \n")] {
        let runner = FakeRunner::new(&[
            ("rustc --version", act),
            ("cargo --version", Act::Print("cargo 1.80.0\n")),
        ]);
        let (written, lines) = Job::new().run(&request(true), &runner, &FakeClock::new());
        assert_eq!(
            written,
            format!("key-0=\nrestore-0<<{DELIMITER}\n{DELIMITER}\n")
        );
        assert!(
            lines
                .iter()
                .any(|line| line
                    .contains("cache `cargo`: toolchain `rustc --version` failed; no key")),
            "{lines:?}"
        );
    }
}

#[test]
fn cache_key_toolchain_commands_get_only_path_and_home() {
    let runner = FakeRunner::rust("rustc 1.80.0\n");
    let (written, lines) = Job::new().run(&request(true), &runner, &FakeClock::new());
    let started = runner.started.borrow();
    assert_eq!(started.len(), 2);
    for command in started.iter() {
        assert_eq!(
            command.env,
            [
                ("PATH".to_string(), PATH.to_string()),
                ("HOME".to_string(), HOME.to_string())
            ]
        );
        let all = format!("{command:?}");
        assert!(
            !all.contains(TOKEN) && !all.contains(ACTIONS_TOKEN),
            "{all}"
        );
    }
    assert!(!written.contains(TOKEN));
    assert!(!lines.iter().any(|line| line.contains(TOKEN)));
}

#[test]
fn cache_key_toolchain_a_command_that_never_ends_gives_no_key_on_the_clock() {
    let runner = FakeRunner::new(&[
        ("rustc --version", Act::Hang),
        ("cargo --version", Act::Print("cargo 1.80.0\n")),
    ]);
    let clock = FakeClock::new();
    let (written, lines) = Job::new().run(&request(true), &runner, &clock);
    assert_eq!(
        written,
        format!("key-0=\nrestore-0<<{DELIMITER}\n{DELIMITER}\n")
    );
    assert!(
        lines
            .iter()
            .any(|line| line.contains("toolchain `rustc --version` failed; no key")),
        "{lines:?}"
    );
    assert_eq!(runner.killed.get(), 1);
    let waited = clock.elapsed.get();
    assert!(waited >= TOOL_TIMEOUT && waited < TOOL_TIMEOUT + Duration::from_secs(1));
}

#[test]
fn cache_key_toolchain_commands_run_in_the_clone() {
    let runner = FakeRunner::rust("rustc 1.80.0\n");
    Job::new().run(&request(true), &runner, &FakeClock::new());
    let started = runner.started.borrow();
    let clone = PathBuf::from(format!("{HOME}/.local/state/bongos/repositories/app"));
    let words: Vec<(&str, &[String], &PathBuf)> = started
        .iter()
        .map(|command| {
            (
                command.program.as_str(),
                command.args.as_slice(),
                &command.cwd,
            )
        })
        .collect();
    let version = ["--version".to_string()];
    assert_eq!(
        words,
        [
            ("rustc", &version[..], &clone),
            ("cargo", &version[..], &clone)
        ]
    );
}

#[test]
fn cache_key_toolchain_a_missing_clone_starts_nothing_and_gives_no_key() {
    let runner = FakeRunner::rust("rustc 1.80.0\n").without_dirs();
    let (written, lines) = Job::new().run(&request(true), &runner, &FakeClock::new());
    assert!(runner.started.borrow().is_empty());
    assert_eq!(
        written,
        format!("key-0=\nrestore-0<<{DELIMITER}\n{DELIMITER}\n")
    );
    let clone = format!("{HOME}/.local/state/bongos/repositories/app");
    assert!(
        lines.iter().any(|line| line.contains(&format!(
            "cache `cargo`: key-0 is empty: cache `cargo`: the clone `{clone}` does not exist"
        ))),
        "{lines:?}"
    );
    assert!(
        !lines.iter().any(|line| line.contains("failed; no key")),
        "{lines:?}"
    );

    // The setting off: no command, so a missing clone changes nothing.
    let runner = FakeRunner::new(&[]).without_dirs();
    let (written, _) = Job::new().run(&request(false), &runner, &FakeClock::new());
    assert!(
        written.starts_with("key-0=bongos.ci.cargo.a7944472"),
        "{written}"
    );
}

#[test]
fn cache_key_toolchain_warm_and_lane_give_equal_keys() {
    let request = request(true);
    let runner = FakeRunner::rust("rustc 1.80.0\n");
    let clock = FakeClock::new();
    let tools = Toolchain {
        runner: &runner,
        clock: &clock,
        env: vec![("PATH".into(), PATH.into()), ("HOME".into(), HOME.into())],
        cwd: PathBuf::from("/clone"),
    };
    let env = |name: &str| (name == "APP_TOKEN").then(|| TOKEN.to_string());
    let lane = keys_from_forge_with(forge().as_ref(), &request, &env, Some(&tools));
    let warm = warm_job::keys_from_blobs_with(&request, &blobs(), Some(&tools));
    assert!(
        lane[0]
            .keys
            .as_ref()
            .unwrap()
            .key
            .starts_with("bongos.ci.cargo.t")
    );
    assert_eq!(lane, warm);

    // The lane's `cache-key` writes what the warm job's keys render to.
    let (written, _) = Job::new().run(&request, &runner, &clock);
    assert_eq!(written, render_outputs(&warm, DELIMITER));
}

/// A request whose warm repository `url` is where `prepare_clone_with` clones from.
fn request_with_url(url: &str) -> KeyRequest {
    let mut request = request(true);
    request.warm.as_mut().unwrap().url = url.to_string();
    request
}

#[test]
fn prepare_clone_failure_names_the_clone_and_redacts_the_token() {
    let temp = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(temp.path()).unwrap();
    let home = base.join("home");
    std::fs::create_dir_all(&home).unwrap();
    // The token is part of the missing path, so git's own message repeats it.
    let url = format!("file://{}/missing-{TOKEN}.git", base.display());
    let request = request_with_url(&url);
    let env = |name: &str| match name {
        "HOME" => Some(home.display().to_string()),
        "APP_TOKEN" => Some(TOKEN.to_string()),
        _ => None,
    };
    let lookup = |name: &str| env(name).map(std::ffi::OsString::from);
    let mut setup = GitSetup::new(&lookup);
    setup.envs = vec![
        ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
        ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
        ("HOME".into(), home.clone().into_os_string()),
    ];
    let error =
        prepare_clone_with(&request, &env, &base.join("bongos-headless"), &setup).unwrap_err();
    assert!(
        error.starts_with("the warm clone was not prepared"),
        "{error}"
    );
    assert!(error.contains("app"), "{error}");
    let logged = redact_token(&request, &env, error);
    assert!(!logged.contains(TOKEN), "{logged}");
}

/// The single-value token rows of the shared table: the repository token is the one value.
fn token_rows() -> impl Iterator<Item = &'static bongos_redact::cases::Case> {
    bongos_redact::cases::CASES
        .iter()
        .filter(|case| case.kind == bongos_redact::cases::Kind::Values)
        .filter(|case| case.name.starts_with("token-") && case.values.len() == 1)
}

#[test]
fn redact_token_hides_the_token_rows_of_the_shared_table() {
    let request = request(true);
    let mut ran = 0;
    for case in token_rows() {
        let env = |name: &str| (name == "APP_TOKEN").then(|| case.values[0].to_string());
        let logged = redact_token(&request, &env, case.text.to_string());
        bongos_redact::check::assert_hidden(case, &logged);
        ran += 1;
    }
    assert!(ran > 0);
}

#[test]
fn cache_key_log_hides_the_token_rows_of_the_shared_table() {
    let mut ran = 0;
    for case in token_rows() {
        let forge = forge();
        forge.fail_once(
            "tree",
            bongos_forge::ForgeError::Other(case.text.to_string()),
        );
        let mut lines = Vec::new();
        let code = run_cache_key_with(
            forge.as_ref(),
            &request(false),
            &|name| (name == "APP_TOKEN").then(|| case.values[0].to_string()),
            &FakeRunner::new(&[]),
            &FakeClock::new(),
            DELIMITER,
            &mut |line| lines.push(line.to_string()),
        );
        assert_eq!(code, 0);
        let log = lines.join("\n");
        assert!(log.contains("is empty: the tree of"), "{}", case.name);
        bongos_redact::check::assert_hidden(case, &log);
        ran += 1;
    }
    assert!(ran > 0);
}

#[test]
fn prepare_clone_runs_nothing_without_toolchain_commands() {
    let mut request = request(false);
    for cache in &mut request.caches {
        cache.key_toolchain.clear();
    }
    let lookup = |_: &str| None;
    let setup = GitSetup::new(&lookup);
    // No git runs and no directory is made: the state dir would hold a clone otherwise.
    assert!(
        prepare_clone_with(
            &request,
            &|_| Some("/nonexistent-home".into()),
            Path::new("/x"),
            &setup
        )
        .is_ok()
    );
}
