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

const REENTRY_FLAGS: [&str; 7] = [
    "--policy-hook",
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
