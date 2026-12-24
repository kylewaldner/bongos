use std::process::ExitStatus;

use super::*;
use crate::path;

#[cfg(unix)]
fn exit_status(code: i32) -> ExitStatus {
    use std::os::unix::process::ExitStatusExt;

    ExitStatus::from_raw(code << 8)
}

#[cfg(windows)]
fn exit_status(code: u32) -> ExitStatus {
    use std::os::windows::process::ExitStatusExt;

    ExitStatus::from_raw(code)
}

#[test]
fn reason_texts() {
    let cases = [
        (CaptureFailure::NoShell, "no login shell was found"),
        (
            CaptureFailure::NotRun {
                error: "permission denied".into(),
            },
            "it could not be started: permission denied",
        ),
        (
            CaptureFailure::ExitedWithoutEnvironment {
                status: Some(1),
                stderr_tail: "boom".into(),
            },
            "it exited with status 1",
        ),
        (
            CaptureFailure::ExitedWithoutEnvironment {
                status: None,
                stderr_tail: String::new(),
            },
            "it exited without a status",
        ),
        (
            CaptureFailure::Unreadable {
                detail: "not json".into(),
            },
            "its output could not be read",
        ),
        (
            CaptureFailure::TimedOut {
                after: Duration::from_secs(30),
            },
            "it timed out after 30 seconds",
        ),
    ];
    for (failure, reason) in cases {
        assert_eq!(failure.reason(), reason);
        assert_eq!(failure.to_string(), reason);
    }
}

fn marked(json: &str) -> String {
    format!("\0BONGOS-ENV-BEGIN\0{json}\0BONGOS-ENV-END\0")
}

#[test]
fn parse_env_output_accepts_valid_env_when_shell_exits_nonzero() {
    let env_json = serde_json::json!({
        "PATH": path!("/usr/bin"),
        "SHELL": path!("/bin/zsh"),
    });
    let env_output = format!(
        "shell startup noise {{}} {}\n{}\nshell shutdown noise {{\"X\":\"y\"}}",
        marked(r#"{"OLD":"block"}"#),
        marked(&env_json.to_string()),
    );

    let env_map = capture_outcome(env_output.as_bytes(), exit_status(1), b"")
        .expect("valid environment output should be returned despite non-zero shell exit");
    assert_eq!(
        env_map.get("PATH").map(String::as_str),
        Some(path!("/usr/bin"))
    );
    assert_eq!(
        env_map.get("SHELL").map(String::as_str),
        Some(path!("/bin/zsh"))
    );
    assert_eq!(env_map.len(), 2, "only the last block counts");

    assert!(matches!(
        capture_outcome(br#"{"A":"b"}"#, exit_status(0), b""),
        Err(CaptureFailure::Unreadable { .. })
    ));
    assert!(matches!(
        capture_outcome(marked("{}").as_bytes(), exit_status(0), b""),
        Err(CaptureFailure::Unreadable { .. })
    ));
}

#[cfg(unix)]
mod capture_with_tests {
    use std::os::unix::process::ExitStatusExt as _;
    use std::path::PathBuf;
    use std::process::ExitStatus;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::super::*;

    /// A temp dir with a fake login shell named `sh` (so the block goes to fd 0), a fake
    /// `printenv` script and a fake home directory.
    ///
    /// No file the test writes is ever executed: a file written just before it is exec'd
    /// can fail with ETXTBSY while another test thread forks. The fake shell is a symlink to
    /// `/bin/sh` whose first argument (from `spec.args`) is the fake shell script, so the
    /// script sees the arguments `capture_with` adds as `$1`..`$4`; `run "$@"` in it runs
    /// the command it was passed, sourcing the fake `printenv` script instead of exec'ing it.
    struct Fixture {
        dir: tempfile::TempDir,
        home: PathBuf,
        shell: PathBuf,
        script: PathBuf,
        printenv: PathBuf,
    }

    const BLOCK_JSON: &str = r#"{"PATH":"/fake/bin","HOME":"/fake/home"}"#;

    /// Runs `cd <home>;'<printenv>' --printenv >&0` (the command `capture_with` passes as
    /// `$4`) with the printenv path sourced (`. '<printenv>' >&0`) rather than exec'd.
    const RUN_COMMAND: &str = r#"run() {
  cmd=${4% --printenv >&0}
  if [ "$cmd" = "$4" ]; then echo "unexpected command: $4" >&2; exit 99; fi
  eval "${cmd%%;*}"
  eval ". ${cmd#*;} >&0"
}"#;

    fn printf_block(json: &str) -> String {
        format!(r"printf '\000BONGOS-ENV-BEGIN\000%s\000BONGOS-ENV-END\000' '{json}'")
    }

    fn write_shell_script(fixture: &Fixture, body: &str) {
        let log = fixture.dir.path().join("args.log");
        std::fs::write(
            &fixture.script,
            format!(
                "{RUN_COMMAND}\nprintf '%s\\n' \"$@\" > '{}'\n{body}\n",
                log.display()
            ),
        )
        .unwrap();
    }

    /// `shell_body` runs after the fake shell logs its arguments.
    fn fixture(shell_body: &str, printenv_body: &str) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir(&home).unwrap();
        let shell = dir.path().join("sh");
        std::os::unix::fs::symlink("/bin/sh", &shell).unwrap();
        let printenv = dir.path().join("printenv");
        std::fs::write(
            &printenv,
            format!(
                "pwd -P > '{}'\n{printenv_body}\n",
                dir.path().join("pwd.log").display()
            ),
        )
        .unwrap();
        let fixture = Fixture {
            script: dir.path().join("shell-script"),
            dir,
            home,
            shell,
            printenv,
        };
        write_shell_script(&fixture, shell_body);
        fixture
    }

    impl Fixture {
        fn spec(&self) -> CaptureSpec {
            CaptureSpec {
                shell: self.shell.clone(),
                args: vec![self.script.to_str().unwrap().to_string()],
                directory: self.home.clone(),
                printenv: self.printenv.clone(),
            }
        }

        fn run(
            &self,
        ) -> (
            Result<HashMap<String, String>, CaptureFailure>,
            Option<ExitStatus>,
        ) {
            smol::block_on(capture_with_status(
                self.spec(),
                futures::future::pending::<()>(),
            ))
        }

        fn read(&self, name: &str) -> String {
            std::fs::read_to_string(self.dir.path().join(name)).unwrap()
        }
    }

    fn block_map() -> HashMap<String, String> {
        serde_json::from_str(BLOCK_JSON).unwrap()
    }

    #[test]
    fn capture_with_runs_login_shell_in_directory() {
        let fixture = fixture(r#"run "$@""#, &printf_block(BLOCK_JSON));
        let (result, status) = fixture.run();
        assert_eq!(result.unwrap(), block_map());
        assert_eq!(status.and_then(|status| status.code()), Some(0));

        let args = fixture.read("args.log");
        let args: Vec<&str> = args.lines().collect();
        assert_eq!(&args[..3], ["-l", "-i", "-c"]);
        assert!(
            args[3].starts_with(&format!("cd {};", fixture.home.display())),
            "command: {}",
            args[3]
        );
        assert!(args[3].ends_with("--printenv >&0"), "command: {}", args[3]);
        let home = std::fs::canonicalize(&fixture.home).unwrap();
        assert_eq!(fixture.read("pwd.log").trim(), home.to_str().unwrap());
    }

    #[test]
    fn capture_with_ignores_noise_outside_the_block() {
        let fixture = fixture(
            r#"echo 'stdout noise {} {"A":"stdout"}'
echo 'stderr noise {} {"B":"stderr"}' >&2
printf 'fd0 noise {} {"C":"fd0"}\n' >&0
run "$@"
printf 'after {"D":"after"} {}' >&0"#,
            &printf_block(BLOCK_JSON),
        );
        let (result, _) = fixture.run();
        assert_eq!(result.unwrap(), block_map());
    }

    #[test]
    fn capture_with_accepts_block_from_failing_shell() {
        let fixture = fixture("run \"$@\"\nexit 3", &printf_block(BLOCK_JSON));
        let (result, status) = fixture.run();
        assert_eq!(result.unwrap(), block_map());
        assert_eq!(status.and_then(|status| status.code()), Some(3));
    }

    #[test]
    fn capture_with_reports_exit_without_block() {
        let fixture = fixture("echo boom >&2\nexit 4", &printf_block(BLOCK_JSON));
        let (result, _) = fixture.run();
        match result {
            Err(CaptureFailure::ExitedWithoutEnvironment {
                status: Some(4),
                stderr_tail,
            }) => assert!(stderr_tail.contains("boom"), "stderr: {stderr_tail:?}"),
            other => panic!("unexpected result: {other:?}"),
        }
    }

    #[test]
    fn capture_with_reports_missing_shell() {
        let fixture = fixture(r#"run "$@""#, &printf_block(BLOCK_JSON));
        let mut spec = fixture.spec();
        spec.shell = fixture.dir.path().join("missing").join("sh");
        let (result, status) =
            smol::block_on(capture_with_status(spec, futures::future::pending::<()>()));
        assert!(
            matches!(result, Err(CaptureFailure::NotRun { .. })),
            "{result:?}"
        );
        assert_eq!(status, None);
    }

    #[test]
    fn capture_with_reports_garbage_block() {
        let fixture = fixture(r#"run "$@""#, &printf_block("not json {"));
        let (result, _) = fixture.run();
        assert!(
            matches!(result, Err(CaptureFailure::Unreadable { .. })),
            "{result:?}"
        );
    }

    /// The deadline is fired by the test once the fake shell says it started. The shell then
    /// blocks in a builtin (`read` from a fifo nobody writes). `capture_with_status` returns
    /// the shell's exit status, which only exists once the shell has been reaped, so a SIGKILL
    /// status proves the shell was killed and awaited before `TimedOut` was returned.
    #[test]
    fn capture_with_kills_and_reaps_shell_on_deadline() {
        let fixture = fixture("", &printf_block(BLOCK_JSON));
        let fifo = fixture.dir.path().join("fifo");
        let ready = fixture.dir.path().join("ready");
        for path in [&fifo, &ready] {
            let c_path = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        }
        write_shell_script(
            &fixture,
            &format!(
                "echo started > '{}'\nread x < '{}'\nrun \"$@\"",
                ready.display(),
                fifo.display()
            ),
        );

        let (fire, fired) = futures::channel::oneshot::channel::<()>();
        let fired_by_test = Arc::new(AtomicBool::new(false));
        let watcher = std::thread::spawn({
            let fired_by_test = fired_by_test.clone();
            move || {
                // Opening the fifo blocks until the fake shell opens it to write.
                let started = std::fs::read_to_string(&ready).unwrap();
                assert_eq!(started.trim(), "started");
                fired_by_test.store(true, Ordering::SeqCst);
                fire.send(()).unwrap();
            }
        });
        // Hang guard only: the test fails below if this, not the test, ended the wait.
        #[allow(clippy::disallowed_methods)]
        let deadline = async move {
            let hang_guard = smol::Timer::after(Duration::from_secs(120));
            futures::future::select(fired, std::pin::pin!(hang_guard)).await;
        };

        let (result, status) = smol::block_on(capture_with_status(fixture.spec(), deadline));
        assert!(fired_by_test.load(Ordering::SeqCst), "hang guard fired");
        assert!(
            matches!(result, Err(CaptureFailure::TimedOut { .. })),
            "{result:?}"
        );
        let status = status.expect("the shell was reaped");
        assert_eq!(status.signal(), Some(libc::SIGKILL), "{status:?}");
        watcher.join().unwrap();
    }

    /// Dropping the capture future mid-capture kills the shell's whole process group. The fake
    /// shell holds the write end of the `alive` fifo and starts a background process that
    /// inherits it, then both block on a fifo nobody writes. The test drops the future once the
    /// shell says it started; the reader of `alive` sees end of file only when every process
    /// holding it is gone.
    #[test]
    fn dropping_capture_kills_shell_process_group() {
        let fixture = fixture("", &printf_block(BLOCK_JSON));
        let fifo = fixture.dir.path().join("fifo");
        let ready = fixture.dir.path().join("ready");
        let alive = fixture.dir.path().join("alive");
        for path in [&fifo, &ready, &alive] {
            let c_path = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        }
        write_shell_script(
            &fixture,
            &format!(
                "set +m\nexec 3> '{alive}'\nread y < '{fifo}' &\necho started > '{ready}'\nread x < '{fifo}'\nrun \"$@\"",
                alive = alive.display(),
                fifo = fifo.display(),
                ready = ready.display(),
            ),
        );

        let (fire, fired) = futures::channel::oneshot::channel::<()>();
        let (gone_tx, gone_rx) = std::sync::mpsc::channel::<std::io::Result<Vec<u8>>>();
        let watcher = std::thread::spawn(move || {
            use std::io::Read as _;
            // Opening a fifo blocks until the fake shell opens its other end.
            let mut alive = std::fs::File::open(&alive).unwrap();
            let started = std::fs::read_to_string(&ready).unwrap();
            assert_eq!(started.trim(), "started");
            fire.send(()).unwrap();
            let mut rest = Vec::new();
            let read = alive.read_to_end(&mut rest).map(|_| rest);
            gone_tx.send(read).ok();
        });

        let dropped_by_test = smol::block_on(async {
            let capture = Box::pin(capture_with_status(
                fixture.spec(),
                futures::future::pending::<()>(),
            ));
            // Hang guard only: the test fails below if this, not the test, ended the wait.
            #[allow(clippy::disallowed_methods)]
            let hang_guard = std::pin::pin!(smol::Timer::after(Duration::from_secs(120)));
            let started = futures::future::select(fired, hang_guard);
            match futures::future::select(capture, started).await {
                futures::future::Either::Left((result, _)) => {
                    panic!("capture finished before the drop: {result:?}")
                }
                futures::future::Either::Right((started, capture)) => {
                    drop(capture);
                    matches!(started, futures::future::Either::Left((Ok(()), _)))
                }
            }
        });
        assert!(dropped_by_test, "hang guard fired before the shell started");

        // Hang guard only: end of file arrives as soon as the group is killed.
        let gone = gone_rx
            .recv_timeout(Duration::from_secs(120))
            .expect("the shell's process group outlived the dropped capture");
        assert_eq!(gone.unwrap(), Vec::<u8>::new());
        watcher.join().unwrap();
    }

    /// A process the shell leaves behind that writes to the environment fd without end must
    /// not keep the capture reading after the shell exits, and must not keep the deadline from
    /// being polled.
    #[test]
    fn capture_with_returns_while_leftover_process_keeps_writing() {
        let fixture = fixture("run \"$@\"\nyes >&0 &", &printf_block(BLOCK_JSON));
        let guard_fired = Arc::new(AtomicBool::new(false));
        // Hang guard only: the test fails below if this ended the capture.
        #[allow(clippy::disallowed_methods)]
        let deadline = {
            let guard_fired = guard_fired.clone();
            async move {
                smol::Timer::after(Duration::from_secs(120)).await;
                guard_fired.store(true, Ordering::SeqCst);
            }
        };
        let (result, status) = smol::block_on(capture_with_status(fixture.spec(), deadline));
        assert!(!guard_fired.load(Ordering::SeqCst), "hang guard fired");
        assert_eq!(result.unwrap(), block_map());
        assert_eq!(status.and_then(|status| status.code()), Some(0));
    }

    #[test]
    fn capture_with_does_not_hang_on_reading_stdin() {
        let fixture = fixture("cat\nread line\nrun \"$@\"", &printf_block(BLOCK_JSON));
        let (result, _) = fixture.run();
        assert_eq!(result.unwrap(), block_map());
    }
}
