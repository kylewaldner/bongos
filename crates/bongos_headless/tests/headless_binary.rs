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

const REENTRY_FLAGS: [&str; 6] = [
    "--policy-hook",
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
#[allow(
    clippy::disallowed_methods,
    reason = "a plain test thread runs the executable; there is no async executor to block"
)]
fn run(args: &[&str], home: &Path) -> Ran {
    let mut child = Command::new(env!("CARGO_BIN_EXE_bongos-headless"))
        .args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env_remove("BONGOS_DATA_DIR")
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
