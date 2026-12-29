//! The built `bongos-headless` executable, run as a person or a script runs it: in a fresh home and
//! data directory each, never the real ones.

use std::io::Read as _;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

/// How long a run may take before the test kills it and fails; only a hang reaches it.
const HANG_GUARD: Duration = Duration::from_secs(180);

use bongos_engine_cli::lanes_cli::WORDS;

const REENTRY_FLAGS: [&str; 8] = [
    "--policy-hook",
    "--work-ahead-hook",
    "--zed-linux-sandbox-bridge",
    "--askpass",
    "--chat-report",
    "--slack",
    "--mcp-bridge",
    "--watcher-host",
];

struct Ran {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

/// Runs the executable with `args`, its home in `home` and nothing of this process's data
/// directory, and waits for it to exit.
fn run(args: &[&str], home: &Path) -> Ran {
    run_with(args, home, &[])
}

/// [`run`] with the extra environment variables `env`, set after the home's.
fn run_with(args: &[&str], home: &Path, env: &[(&str, &Path)]) -> Ran {
    run_in(args, home, env, None)
}

#[allow(
    clippy::disallowed_methods,
    reason = "a plain test thread runs the executable; there is no async executor to block"
)]
fn run_in(args: &[&str], home: &Path, env: &[(&str, &Path)], cwd: Option<&Path>) -> Ran {
    let mut command = Command::new(env!("CARGO_BIN_EXE_bongos-headless"));
    command
        .args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env_remove("BONGOS_DATA_DIR");
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    for (name, value) in env {
        command.env(name, value);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the headless executable starts");
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let mut stderr = child.stderr.take().expect("stderr is piped");
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut out = String::new();
        let mut err = String::new();
        let errors = thread::spawn(move || {
            stderr.read_to_string(&mut err).ok();
            err
        });
        stdout.read_to_string(&mut out).ok();
        let err = errors.join().unwrap_or_default();
        sender.send((out, err)).ok();
    });
    // The pipes close when the process exits (or hands them to a child that outlives it).
    let (stdout, stderr) = match receiver.recv_timeout(HANG_GUARD) {
        Ok(output) => output,
        Err(_) => {
            child.kill().ok();
            panic!("bongos-headless {args:?} did not exit within {HANG_GUARD:?}");
        }
    };
    let status = child.wait().expect("the headless executable exits");
    Ran {
        status,
        stdout,
        stderr,
    }
}

#[test]
fn headless_unknown_argument_prints_the_words_and_exits_2() {
    let home = tempfile::tempdir().expect("a temporary home");
    let ran = run(&["--frobnicate"], home.path());
    assert_eq!(ran.status.code(), Some(2), "{}", ran.stderr);
    assert_eq!(ran.stdout, "");
    assert!(
        ran.stderr
            .starts_with("bongos-headless: unknown command `--frobnicate`\n"),
        "{}",
        ran.stderr
    );
    for word in WORDS {
        assert!(ran.stderr.contains(word), "{word}: {}", ran.stderr);
    }
    for flag in REENTRY_FLAGS {
        assert!(!ran.stderr.contains(flag), "{flag}: {}", ran.stderr);
    }
}

#[test]
fn headless_engine_host_probe_is_ready() {
    let home = tempfile::tempdir().expect("a temporary home");
    let data = home.path().join("data");
    let config = data.join("config");
    std::fs::create_dir_all(&config).expect("the config directory");
    std::fs::write(
        config.join("settings.json"),
        r#"{ "work": { "enabled": true }, "project_repository": { "enabled": true },
             "workflows": { "enabled": true }, "lanes": { "enabled": true } }"#,
    )
    .expect("the settings file");
    let data = data.to_str().expect("a UTF-8 temporary path");
    let ran = run(
        &["--user-data-dir", data, "--engine-host", "p1", "--probe"],
        home.path(),
    );
    assert_eq!(ran.status.code(), Some(0), "{}", ran.stderr);
    assert_eq!(ran.stdout, "engine host ready\n", "{}", ran.stderr);
}

/// Asserts a run was taken by a re-entry mode, not refused as a command line this program does not
/// take.
fn assert_not_usage(ran: &Ran, args: &[&str]) {
    assert!(
        !ran.stderr.contains("unknown command") && !ran.stderr.contains("usage:"),
        "{args:?}: {}",
        ran.stderr
    );
}

#[test]
fn headless_policy_hook_decides_the_call() {
    let home = tempfile::tempdir().expect("a temporary home");
    let policy = home.path().join("policy.json");
    let policy = policy.to_str().expect("a UTF-8 temporary path");
    let args = ["--policy-hook", policy];
    let ran = run(&args, home.path());
    assert_not_usage(&ran, &args);
    assert!(
        ran.stderr.starts_with("Refused by workflow policy"),
        "{}",
        ran.stderr
    );
}

#[test]
fn headless_work_ahead_hook_answers_nothing() {
    let home = tempfile::tempdir().expect("a temporary home");
    let try_dir = home.path().to_str().expect("a UTF-8 temporary path");
    let args = ["--work-ahead-hook", try_dir];
    let ran = run(&args, home.path());
    assert_not_usage(&ran, &args);
    assert_eq!(ran.status.code(), Some(0), "{}", ran.stderr);
    assert_eq!(ran.stdout, "");
    assert_eq!(ran.stderr, "");
}

#[cfg(unix)]
#[test]
fn headless_askpass_passes_the_prompt_to_its_socket() {
    use std::io::Write as _;
    use std::os::unix::net::UnixListener;

    let home = tempfile::tempdir().expect("a temporary home");
    let socket = home.path().join("askpass.sock");
    let listener = UnixListener::bind(&socket).expect("the askpass socket");
    // Answers each prompt (it ends at a NUL byte) with a password and closes the connection.
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut prompt = Vec::new();
            let mut byte = [0u8; 1];
            while stream.read(&mut byte).is_ok_and(|read| read == 1) && byte[0] != 0 {
                prompt.push(byte[0]);
            }
            stream.write_all(b"secret").ok();
        }
    });
    let socket = socket.to_str().expect("a UTF-8 temporary path");
    let inline = format!("--askpass={socket}");
    for args in [vec!["--askpass", socket], vec![inline.as_str()]] {
        let ran = run(&args, home.path());
        assert_not_usage(&ran, &args);
        assert_eq!(ran.status.code(), Some(0), "{args:?}: {}", ran.stderr);
        assert_eq!(ran.stdout, "secret", "{args:?}: {}", ran.stderr);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn headless_sandbox_bridge_is_the_sandbox_launcher() {
    let home = tempfile::tempdir().expect("a temporary home");
    let args = ["--zed-linux-sandbox-bridge"];
    let ran = run(&args, home.path());
    assert_not_usage(&ran, &args);
    assert_eq!(ran.status.code(), Some(127), "{}", ran.stderr);
    assert!(
        ran.stderr.contains("malformed sandbox bridge invocation"),
        "{}",
        ran.stderr
    );
}

const PROJECT: &str = "schema = 1\nid = \"project-1\"\ntitle = \"Invoicing\"\n";

const LANE_TABLE: &str = "schema = 1\n\n[[kind]]\nname = \"build\"\ncount = 2\n\
                          rules = [\"implement\"]\n\n[rules.implement]\nworkflow = \"implement\"\n";

const IMPLEMENT: &str = "schema = 1\nname = \"implement\"\nstart = \"work\"\n\n[nodes.work]\n\
                         kind = \"agent\"\nprompt = \"work.md\"\nroutes = [{ to = \"done\" }]\n\n\
                         [ends.done]\nkind = \"success\"\n";

fn task(id: &str) -> String {
    format!(
        "schema = 1\nid = \"{id}\"\ngoal = \"{id}\"\nkind = \"other\"\n\
         created = 2026-01-01T10:00:00Z\n"
    )
}

/// The problem the problem fixture adds: a file `definitions/` does not know.
const STRAY_LINE: &str =
    "definitions/stray/file.md: schema: not a known file or folder of definitions/";

/// A checkout in `root`: a `.git` folder and a `definitions/` folder every rule accepts, with a
/// stray file when `problem`.
fn write_checkout(root: &Path, problem: bool) {
    let mut files = vec![
        (".git/HEAD", "ref: refs/heads/main\n".to_string()),
        (".git/config", "[core]\n\tbare = false\n".to_string()),
        (
            ".git/refs/heads/main",
            "0123456789abcdef0123456789abcdef01234567\n".to_string(),
        ),
        ("README.md", "A project.\n".to_string()),
        ("definitions/project.toml", PROJECT.to_string()),
        ("definitions/task.toml", task("g1")),
        ("definitions/tasks/build/task.toml", task("l1")),
        ("definitions/lanes/lanes.toml", LANE_TABLE.to_string()),
        (
            "definitions/workflows/implement/workflow.toml",
            IMPLEMENT.to_string(),
        ),
        (
            "definitions/workflows/implement/work.md",
            "Read the plan.\n".to_string(),
        ),
    ];
    if problem {
        files.push(("definitions/stray/file.md", "x\n".to_string()));
    }
    for (path, text) in files {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("the folder");
        std::fs::write(path, text).expect("the file");
    }
}

/// Every entry under `root` by relative path: a file's bytes, a folder as `None`, a link's target.
fn snapshot(root: &Path) -> std::collections::BTreeMap<String, Option<Vec<u8>>> {
    let mut out = std::collections::BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).expect("a readable folder") {
            let path = entry.expect("an entry").path();
            let key = path
                .strip_prefix(root)
                .expect("under the root")
                .to_string_lossy()
                .into_owned();
            let kind = std::fs::symlink_metadata(&path)
                .expect("metadata")
                .file_type();
            if kind.is_symlink() {
                let target = std::fs::read_link(&path).expect("a link");
                out.insert(
                    key,
                    Some(target.to_string_lossy().into_owned().into_bytes()),
                );
            } else if kind.is_dir() {
                out.insert(key, None);
                pending.push(path);
            } else {
                out.insert(key, Some(std::fs::read(&path).expect("a readable file")));
            }
        }
    }
    out
}

/// A home, a `TMPDIR` and a checkout, each a unique folder of its own.
struct CheckDirs {
    home: tempfile::TempDir,
    tmp: tempfile::TempDir,
    checkout: tempfile::TempDir,
}

impl CheckDirs {
    fn new(problem: bool) -> Self {
        let dirs = Self {
            home: tempfile::tempdir().expect("a temporary home"),
            tmp: tempfile::tempdir().expect("a temporary TMPDIR"),
            checkout: tempfile::tempdir().expect("a temporary checkout"),
        };
        write_checkout(dirs.checkout.path(), problem);
        dirs
    }

    fn checkout(&self) -> &str {
        self.checkout
            .path()
            .to_str()
            .expect("a UTF-8 temporary path")
    }

    /// `project check <checkout> <flags>` with this `TMPDIR`.
    fn check(&self, flags: &[&str]) -> Ran {
        let mut args = vec!["project", "check", self.checkout()];
        args.extend_from_slice(flags);
        run_with(&args, self.home.path(), &[("TMPDIR", self.tmp.path())])
    }

    fn tmp_is_empty(&self) -> bool {
        std::fs::read_dir(self.tmp.path())
            .expect("the TMPDIR")
            .next()
            .is_none()
    }
}

#[test]
fn project_check_exit_codes_say_clean_problems_or_cannot_check() {
    let clean = CheckDirs::new(false);
    let ran = clean.check(&[]);
    assert_eq!(ran.status.code(), Some(0), "{}{}", ran.stdout, ran.stderr);
    assert!(
        ran.stdout.ends_with("definitions are clean\n"),
        "{}",
        ran.stdout
    );
    assert_eq!(ran.stderr, "");

    let problem = CheckDirs::new(true);
    let ran = problem.check(&[]);
    assert_eq!(ran.status.code(), Some(1), "{}{}", ran.stdout, ran.stderr);
    assert!(
        ran.stdout.contains(&format!("{STRAY_LINE}\n")),
        "{}",
        ran.stdout
    );
    assert!(
        ran.stdout
            .ends_with("1 problems (definitions 1, machine 0, hosted offline 0)\n"),
        "{}",
        ran.stdout
    );

    let missing = clean.checkout.path().join("no-such-checkout");
    let missing = missing.to_str().expect("a UTF-8 temporary path");
    let ran = run_with(
        &["project", "check", missing],
        clean.home.path(),
        &[("TMPDIR", clean.tmp.path())],
    );
    assert_eq!(ran.status.code(), Some(2), "{}", ran.stderr);
    assert_eq!(ran.stdout, "");
    assert!(
        ran.stderr.contains("not an existing folder"),
        "{}",
        ran.stderr
    );

    let ran = run_with(
        &["project", "check", "--frobnicate"],
        clean.home.path(),
        &[("TMPDIR", clean.tmp.path())],
    );
    assert_eq!(ran.status.code(), Some(2), "{}", ran.stderr);
    assert!(clean.tmp_is_empty());
}

#[test]
fn project_check_json_lists_the_problems_of_the_text() {
    let dirs = CheckDirs::new(true);
    let text = dirs.check(&[]);
    let json = dirs.check(&["--json"]);
    assert_eq!(json.status.code(), Some(1), "{}", json.stderr);
    let document: serde_json::Value =
        serde_json::from_str(&json.stdout).expect("one JSON document");
    assert_eq!(document["schema"], "definitions-check 1");
    assert_eq!(document["clean"], false);
    let problems = document["problems"].as_array().expect("a problem list");
    let lines: Vec<String> = problems
        .iter()
        .map(|problem| {
            let file = problem["file"].as_str().expect("a file");
            let rule = problem["rule"].as_str().expect("a rule");
            let message = problem["message"].as_str().expect("a message");
            match problem["line"].as_u64() {
                Some(line) => format!("{file}:{line}: {rule}: {message}"),
                None => format!("{file}: {rule}: {message}"),
            }
        })
        .collect();
    assert_eq!(lines, [STRAY_LINE]);
    let text_lines: Vec<&str> = text
        .stdout
        .lines()
        .filter(|line| line.starts_with("definitions/"))
        .collect();
    assert_eq!(text_lines, lines);
    assert_eq!(document["counts"]["definitions"], 1);
}

#[test]
fn project_check_leaves_the_checkout_unchanged() {
    let dirs = CheckDirs::new(true);
    let before = snapshot(dirs.checkout.path());
    assert!(before.contains_key(".git/HEAD"));
    for flags in [
        &[][..],
        &["--json"],
        &["--machine"],
        &["--json", "--machine"],
    ] {
        let ran = dirs.check(flags);
        assert_eq!(ran.status.code(), Some(1), "{flags:?}: {}", ran.stderr);
        assert_eq!(snapshot(dirs.checkout.path()), before, "{flags:?}");
    }
}

#[test]
fn project_check_removes_its_home_from_tmpdir() {
    let dirs = CheckDirs::new(false);
    for flags in [&[][..], &["--machine"]] {
        let ran = dirs.check(flags);
        assert_eq!(ran.status.code(), Some(0), "{flags:?}: {}", ran.stderr);
        assert!(dirs.tmp_is_empty(), "{flags:?}");
    }
    // The home is made in TMPDIR: where it cannot be made, nothing is checked.
    let missing = dirs.tmp.path().join("missing");
    let ran = run_with(
        &["project", "check", dirs.checkout()],
        dirs.home.path(),
        &[("TMPDIR", &missing)],
    );
    assert_eq!(ran.status.code(), Some(2), "{}", ran.stderr);
    assert_eq!(ran.stdout, "");
    assert!(ran.stderr.contains("temporary home"), "{}", ran.stderr);
    assert!(dirs.tmp_is_empty());
}

#[test]
fn project_check_ignores_a_broken_home() {
    let dirs = CheckDirs::new(true);
    let plain = dirs.check(&[]);
    let broken = tempfile::tempdir().expect("a sentinel home");
    let data = broken.path().join("data");
    for settings in [
        broken.path().join(".config/bongos/settings.json"),
        broken
            .path()
            .join(".local/share/bongos/config/settings.json"),
        data.join("config/settings.json"),
    ] {
        std::fs::create_dir_all(settings.parent().expect("a parent")).expect("the folder");
        std::fs::write(
            &settings,
            "{ \"project_repository\": { \"text_file_limit_bytes\": 1 ",
        )
        .expect("a broken settings file");
    }
    let before = snapshot(broken.path());
    let ran = run_with(
        &["project", "check", dirs.checkout()],
        broken.path(),
        &[("TMPDIR", dirs.tmp.path()), ("BONGOS_DATA_DIR", &data)],
    );
    assert_eq!(ran.status.code(), plain.status.code(), "{}", ran.stderr);
    assert_eq!(ran.stdout, plain.stdout);
    assert_eq!(ran.stderr, plain.stderr);
    assert_eq!(snapshot(broken.path()), before);
    assert!(dirs.tmp_is_empty());
}

#[test]
fn project_hand_over_still_reaches_the_lanes_words() {
    let home = tempfile::tempdir().expect("a temporary home");
    let ran = run(&["project", "hand-over"], home.path());
    assert_ne!(ran.status.code(), Some(0), "{}", ran.stderr);
    assert!(!ran.stderr.contains("project check"), "{}", ran.stderr);
    assert!(!ran.stderr.contains("unknown command"), "{}", ran.stderr);
    assert!(ran.stderr.contains(HAND_OVER_REFUSAL), "{}", ran.stderr);
}

#[test]
fn project_remove_with_no_record_says_none_and_exits_one() {
    let home = tempfile::tempdir().expect("a temporary home");
    let ran = run(&["project", "remove", "project-1", "--yes"], home.path());
    assert_eq!(ran.status.code(), Some(1), "{}", ran.stderr);
    assert!(
        ran.stderr
            .contains("no project project-1; projects on this machine: none"),
        "{}",
        ran.stderr
    );
    let usage = run(&["project", "remove"], home.path());
    assert_eq!(usage.status.code(), Some(2), "{}", usage.stderr);
}

/// What the lanes' words say in a home with no project set up.
const HAND_OVER_REFUSAL: &str = "no project is set up on this machine";

#[test]
fn project_check_runs_each_get_a_fresh_home_and_equal_reports() {
    let dirs = CheckDirs::new(false);
    std::fs::write(
        dirs.home.path().join(".claude.json"),
        r#"{ "mcpServers": { "docs": {} } }"#,
    )
    .expect("the agent configuration");
    let before = snapshot(dirs.home.path());
    let first = dirs.check(&["--json", "--machine"]);
    assert!(dirs.tmp_is_empty());
    let second = dirs.check(&["--json", "--machine"]);
    assert!(dirs.tmp_is_empty());
    assert_eq!(first.status.code(), Some(0), "{}", first.stderr);
    assert_eq!(second.status.code(), first.status.code());
    assert_eq!(second.stdout, first.stdout);
    assert_eq!(snapshot(dirs.home.path()), before);
    let document: serde_json::Value =
        serde_json::from_str(&first.stdout).expect("one JSON document");
    let ran = document["machine_checks"]["ran"]
        .as_array()
        .expect("the machine checks run");
    for name in ["mcp-servers", "profile-layer", "protected-locations"] {
        assert!(ran.iter().any(|ran| ran == name), "{name}: {ran:?}");
    }
}

#[test]
fn project_check_machine_reads_project_mcp_servers_for_a_relative_checkout() {
    let dirs = CheckDirs::new(false);
    let workflow = dirs
        .checkout
        .path()
        .join("definitions/workflows/implement/workflow.toml");
    let text = std::fs::read_to_string(&workflow).expect("the workflow");
    let text = text.replace(
        "kind = \"agent\"\n",
        "kind = \"agent\"\nagent = \"claude\"\nallowed_tools = [\"mcp__projdocs__lookup\"]\n",
    );
    assert!(text.contains("projdocs"), "{text}");
    std::fs::write(&workflow, text).expect("the workflow");
    let canonical = std::fs::canonicalize(dirs.checkout.path()).expect("the checkout");
    let key = canonical.to_str().expect("a UTF-8 path");
    let config = serde_json::json!({ "projects": { key: { "mcpServers": { "projdocs": {} } } } });
    std::fs::write(dirs.home.path().join(".claude.json"), config.to_string())
        .expect("the agent configuration");
    let ran = run_in(
        &["project", "check", ".", "--machine"],
        dirs.home.path(),
        &[("TMPDIR", dirs.tmp.path())],
        Some(dirs.checkout.path()),
    );
    assert_eq!(ran.status.code(), Some(0), "{}{}", ran.stdout, ran.stderr);
    assert!(!ran.stdout.contains("projdocs"), "{}", ran.stdout);
}
