//! Shell integration against real shells. Each shell test starts the injected shell the way
//! `TerminalBuilder` would (the produced program, arguments and environment) on a real PTY, with a
//! temp HOME of its own and the scripts written under a temp base directory, types command lines,
//! and reads the marks back. A shell that is not installed is skipped with a visible line. Every
//! wait is on a mark, with a 60 second deadline that only fails (with the output so far).

use std::fs::{self, File};
use std::io::{self, Read as _, Write as _};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Barrier, mpsc};
use std::time::{Duration, Instant};

use alacritty_terminal::event::WindowSize;
use bongos_terminal_capture::{
    CaptureHandle, CaptureStore, CommandRecord, Scanner, Stream, SystemClock, new_handle,
};
use collections::HashMap;
use task::Shell;

use crate::alacritty::CaptureTap;
use crate::shell_integration::{
    BASH_LOGIN_ENV, ERR_TTY_ENV, Injection, IntegratedShell, NONCE_ENV, SCRIPTS, ShellPlan,
    TEMP_PREFIX, USER_ZDOTDIR_ENV, apply, content_hash, injection, plan, prepare, write_scripts,
};
use crate::stderr_pty::{StderrReader, StderrStream, open_pty_pair};

const DEADLINE: Duration = Duration::from_secs(60);

/// Debian's global zshrc runs compinit, which stops at a question when the completion
/// directories are writable by others, as they are on some CI images.
const SKIP_GLOBAL_COMPINIT: &str = "skip_global_compinit=1\n";

/// The `.zshenv` of a zsh session whose setup writes none. Besides skipping compinit, it turns
/// off `PROMPT_SP`: zsh prints its partial line marker (a reverse video `%`, spaces to the right
/// margin, `\r \r`) before the precmd hooks run, so it would land in every record ahead of the
/// command end mark, and a test could not compare a record's output exactly.
const DEFAULT_ZSHENV: &str = "skip_global_compinit=1\nunsetopt prompt_sp\n";

fn find_program(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// The payloads (after the nonce) of the marks with `nonce` in `output`.
fn marks(output: &[u8], nonce: &str) -> Vec<String> {
    let prefix = format!("\x1b]7417;bongos;{nonce};");
    let prefix = prefix.as_bytes();
    let mut found = Vec::new();
    let mut rest = output;
    while let Some(at) = rest
        .windows(prefix.len())
        .position(|window| window == prefix)
    {
        let after = &rest[at + prefix.len()..];
        let Some(end) = after.iter().position(|&byte| byte == 0x07) else {
            break;
        };
        found.push(String::from_utf8_lossy(&after[..end]).into_owned());
        rest = &after[end + 1..];
    }
    found
}

/// The marks' kinds, B without its fields and repeated prompt starts (a redraw) folded.
fn kinds(marks: &[String]) -> Vec<String> {
    let mut kinds: Vec<String> = Vec::new();
    for mark in marks {
        let kind = if mark.starts_with("B;") {
            "B".to_string()
        } else {
            mark.clone()
        };
        if kind == "A" && kinds.last().is_some_and(|last| last == "A") {
            continue;
        }
        kinds.push(kind);
    }
    kinds
}

fn output_text(record: &CommandRecord) -> String {
    let bytes: Vec<u8> = record
        .chunks()
        .flat_map(|chunk| chunk.bytes().iter().copied())
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// An injected shell running on a PTY.
struct Session {
    shell: String,
    child: Child,
    writer: File,
    output_rx: mpsc::Receiver<Vec<u8>>,
    output: Vec<u8>,
    nonce: String,
    home: PathBuf,
    stderr: Option<SessionStderr>,
    _temp: tempfile::TempDir,
}

/// The standard error side of a [`Session::start_with_stderr`] session.
struct SessionStderr {
    /// The store both readers feed.
    store: CaptureHandle,
    reader: StderrReader,
    /// What the reader thread showed, chunk by chunk.
    shown_rx: mpsc::Receiver<Vec<u8>>,
    shown: Vec<u8>,
}

impl SessionStderr {
    fn open(nonce: &str, size: WindowSize) -> Self {
        let store = new_handle(Arc::new(SystemClock));
        // As a terminal does it: a record is separable only when the shell announces it.
        store.lock().set_streams_separable(false);
        let mut tap = CaptureTap::new(nonce.to_string(), store.clone(), Arc::default());
        let stream =
            StderrStream::open(size, nonce, Box::new(move |pieces| tap.feed_stderr(pieces)))
                .expect("open stderr pty");
        let (shown_tx, shown_rx) = mpsc::channel();
        let reader = StderrReader::spawn(stream, Arc::new(shown_tx), |shown_tx, bytes| {
            shown_tx.send(bytes.to_vec()).ok();
        })
        .expect("spawn stderr reader");
        Self {
            store,
            reader,
            shown_rx,
            shown: Vec::new(),
        }
    }

    /// Waits until the reader thread has shown `text`.
    fn wait_shown(&mut self, text: &str) {
        let start = Instant::now();
        while !String::from_utf8_lossy(&self.shown).contains(text) {
            let remaining = DEADLINE.checked_sub(start.elapsed()).unwrap_or_default();
            match self.shown_rx.recv_timeout(remaining) {
                Ok(chunk) => self.shown.extend(chunk),
                Err(_) => panic!(
                    "{text:?} not shown within {DEADLINE:?}; shown so far: {:?}",
                    String::from_utf8_lossy(&self.shown)
                ),
            }
        }
    }
}

/// The text of one stream of a record.
fn stream_text(record: &CommandRecord, stream: Stream) -> String {
    let bytes: Vec<u8> = record
        .chunks()
        .filter(|chunk| chunk.stream() == stream)
        .flat_map(|chunk| chunk.bytes().iter().copied())
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

impl Session {
    /// Starts `shell` injected. `setup` prepares the temp HOME and returns environment variables
    /// to add; `user_zdotdir` is passed to the injection. None after a skip line when the shell is
    /// not installed.
    fn start(
        shell: &str,
        user_zdotdir: Option<&dyn Fn(&Path) -> PathBuf>,
        setup: impl FnOnce(&Path) -> Vec<(String, String)>,
    ) -> Option<Self> {
        Self::start_inner(shell, user_zdotdir, setup, false)
    }

    /// Starts `shell` injected with a standard error PTY, read the way a terminal reads it: the
    /// main reader feeds a capture tap that waits on the standard error stream, and a
    /// [`StderrReader`] reads it the whole time, into one store.
    fn start_with_stderr(shell: &str) -> Option<Self> {
        Self::start_inner(shell, None, |_| Vec::new(), true)
    }

    #[allow(clippy::disallowed_methods)] // A blocking spawn is what a test of real shells needs.
    fn start_inner(
        shell: &str,
        user_zdotdir: Option<&dyn Fn(&Path) -> PathBuf>,
        setup: impl FnOnce(&Path) -> Vec<(String, String)>,
        with_stderr: bool,
    ) -> Option<Self> {
        let Some(program) = find_program(shell) else {
            eprintln!("skipped: {shell} not installed");
            return None;
        };
        let temp = tempfile::tempdir().expect("temp dir");
        let home = temp.path().join("home");
        fs::create_dir(&home).expect("create home");
        let home = home.canonicalize().expect("canonical home");
        let extra_env = setup(&home);
        if shell == "zsh" && !home.join(".zshenv").exists() {
            fs::write(home.join(".zshenv"), DEFAULT_ZSHENV).expect("write .zshenv");
        }
        let user_zdotdir =
            user_zdotdir.map(|zdotdir| zdotdir(&home).to_string_lossy().into_owned());

        let program = program.to_string_lossy().into_owned();
        let shell_plan = plan(&Shell::Program(program), false, false, true).expect("plan");
        let injection =
            prepare(&shell_plan, &temp.path().join("data"), user_zdotdir).expect("injection");

        let size = WindowSize {
            num_lines: 24,
            num_cols: 80,
            cell_width: 9,
            cell_height: 18,
        };
        let stderr = with_stderr.then(|| SessionStderr::open(&injection.nonce, size));
        let (master, slave) = open_pty_pair(size).expect("open pty");
        let stdio = || Stdio::from(File::from(slave.try_clone().expect("dup slave")));
        let mut command = Command::new(&injection.program);
        command
            .args(&injection.args)
            .current_dir(&home)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &home)
            .env("TERM", "xterm-256color")
            .env("LC_ALL", "C")
            .envs(extra_env)
            .envs(injection.env.iter().cloned())
            .stdin(stdio())
            .stdout(stdio())
            .stderr(stdio());
        if let Some(stderr) = &stderr {
            command.env(ERR_TTY_ENV, stderr.reader.stream().pty().slave_path());
        }
        // SAFETY: only async-signal-safe calls between fork and exec.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().expect("spawn shell");
        drop(command);
        drop(slave);

        let writer = File::from(master.try_clone().expect("dup master"));
        let mut reader = File::from(master);
        let (output_tx, output_rx) = mpsc::channel();
        let mut tap = stderr.as_ref().map(|stderr| {
            CaptureTap::new(
                injection.nonce.clone(),
                stderr.store.clone(),
                Arc::default(),
            )
            .with_stderr(stderr.reader.stream().clone())
        });
        std::thread::spawn(move || {
            let mut buffer = [0u8; 8192];
            // Ends with EIO once the shell has closed the slave.
            while let Ok(count @ 1..) = reader.read(&mut buffer) {
                if let Some(tap) = &mut tap {
                    tap.feed(&buffer[..count]);
                }
                if output_tx.send(buffer[..count].to_vec()).is_err() {
                    break;
                }
            }
        });
        Some(Self {
            shell: shell.to_string(),
            child,
            writer,
            output_rx,
            output: Vec::new(),
            nonce: injection.nonce,
            home,
            stderr,
            _temp: temp,
        })
    }

    fn marks(&self) -> Vec<String> {
        marks(&self.output, &self.nonce)
    }

    /// Reads output until `done` holds for the marks so far.
    fn wait_until(&mut self, what: &str, done: impl Fn(&[String]) -> bool) {
        let start = Instant::now();
        while !done(&self.marks()) {
            let remaining = DEADLINE.checked_sub(start.elapsed()).unwrap_or_default();
            match self.output_rx.recv_timeout(remaining) {
                Ok(chunk) => self.output.extend(chunk),
                Err(_) => panic!(
                    "{}: no {what} within {DEADLINE:?}\noutput so far: {:?}",
                    self.shell,
                    String::from_utf8_lossy(&self.output)
                ),
            }
        }
    }

    fn wait_for_prompt(&mut self) {
        self.wait_until("prompt start mark after the last mark", |marks| {
            marks.last().is_some_and(|mark| mark == "A")
        });
    }

    /// Types `line`, then waits for its command end mark and the next prompt.
    fn run(&mut self, line: &str) {
        let ends = |marks: &[String]| marks.iter().filter(|mark| mark.starts_with('D')).count();
        let before = ends(&self.marks());
        self.writer
            .write_all(format!("{line}\r").as_bytes())
            .expect("type line");
        self.wait_until(&format!("command end mark for {line:?}"), |marks| {
            ends(marks) > before
        });
        self.wait_for_prompt();
    }

    /// Every record the real mark scanner makes of the output so far.
    fn store(&self) -> CaptureStore {
        let mut store = CaptureStore::new(Arc::new(SystemClock));
        Scanner::new(self.nonce.clone()).feed(Stream::Stdout, &self.output, &mut store);
        store
    }

    fn last_output(&self) -> String {
        let store = self.store();
        let record = store.last().expect("a command record");
        output_text(record)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

macro_rules! per_shell {
    ($case:ident) => {
        mod $case {
            #[test]
            fn bash() {
                super::$case("bash");
            }

            #[test]
            fn zsh() {
                super::$case("zsh");
            }

            #[test]
            fn fish() {
                super::$case("fish");
            }
        }
    };
}

per_shell!(marks_wrap_each_command);
per_shell!(child_env_lacks_the_nonce);

fn marks_wrap_each_command(shell: &str) {
    let Some(mut session) = Session::start(shell, None, |_| Vec::new()) else {
        return;
    };
    session.wait_for_prompt();
    session.run("true");
    session.run("false");
    assert_eq!(
        kinds(&session.marks()),
        ["A", "B", "C", "D;0", "A", "B", "C", "D;1", "A"],
        "{shell}: {:?}",
        String::from_utf8_lossy(&session.output)
    );
    let store = session.store();
    let records: Vec<_> = store.records().collect();
    assert_eq!(records.len(), 2, "{shell}");
    for (record, (command, exit)) in records.iter().zip([("true", 0), ("false", 1)]) {
        assert_eq!(record.command(), command, "{shell}");
        assert_eq!(record.exit(), Some(exit), "{shell}");
        assert_eq!(record.directory(), session.home, "{shell}");
    }
}

fn child_env_lacks_the_nonce(shell: &str) {
    let Some(mut session) = Session::start(shell, None, |_| Vec::new()) else {
        return;
    };
    session.wait_for_prompt();
    session.run("env");
    let output = session.last_output();
    assert!(output.contains("HOME="), "{shell}: env printed {output:?}");
    assert!(
        !output.contains(NONCE_ENV),
        "{shell}: env printed {output:?}"
    );
    assert!(
        !output.contains(&session.nonce),
        "{shell}: the nonce leaked"
    );
    assert!(
        !output.contains("__bongos"),
        "{shell}: env printed {output:?}"
    );
    assert!(!output.contains(USER_ZDOTDIR_ENV), "{shell}: {output:?}");
}

#[test]
fn bash_keeps_bashrc_alias_and_debug_trap() {
    let Some(mut session) = Session::start("bash", None, |home| {
        fs::write(
            home.join(".bashrc"),
            "alias bongos_hello='echo ALIAS_WORKS'\n\
             trap 'printf \"%s\\n\" \"$BASH_COMMAND\" >> \"$HOME/trap.log\"' DEBUG\n",
        )
        .expect("write .bashrc");
        Vec::new()
    }) else {
        return;
    };
    session.wait_for_prompt();
    session.run("bongos_hello");
    let store = session.store();
    let record = store.last().expect("a command record");
    assert_eq!(record.command(), "bongos_hello");
    assert_eq!(record.exit(), Some(0));
    assert!(
        output_text(record).contains("ALIAS_WORKS"),
        "{:?}",
        output_text(record)
    );
    let trap_log = fs::read_to_string(session.home.join("trap.log")).expect("the user's trap ran");
    assert!(
        trap_log.lines().any(|line| line == "echo ALIAS_WORKS"),
        "trap log: {trap_log:?}"
    );
}

/// A prompt no command output contains, so a C mark printed before the prompt shows.
const TRACED_PROMPT: &str = "TRACED_PROMPT_9f3";

/// Functions inherit the DEBUG trap under `bashrc`'s setting: the hooks' own commands must not
/// move the marks, so every record holds the typed line, its own output and no prompt.
fn bash_traced_functions_keep_marks_in_place(bashrc: &str) {
    let Some(mut session) = Session::start("bash", None, |home| {
        fs::write(
            home.join(".bashrc"),
            format!("{bashrc}\nPS1='{TRACED_PROMPT}$ '\n"),
        )
        .expect("write .bashrc");
        Vec::new()
    }) else {
        return;
    };
    session.wait_for_prompt();
    let lines = [
        ("false", 1, None),
        ("false; echo AFTER_FALSE", 0, Some("AFTER_FALSE")),
        ("false || echo OR_RAN", 0, Some("OR_RAN")),
        ("cd /", 0, None),
        ("echo IN_ROOT", 0, Some("IN_ROOT")),
    ];
    for (line, _, _) in lines {
        session.run(line);
    }
    let everything = String::from_utf8_lossy(&session.output).into_owned();
    assert_eq!(
        kinds(&session.marks()),
        [
            "A", "B", "C", "D;1", "A", "B", "C", "D;0", "A", "B", "C", "D;0", "A", "B", "C", "D;0",
            "A", "B", "C", "D;0", "A"
        ],
        "{bashrc}: {everything:?}"
    );
    let store = session.store();
    let records: Vec<_> = store.records().collect();
    assert_eq!(records.len(), lines.len(), "{bashrc}: {everything:?}");
    for (index, (record, (line, exit, printed))) in records.iter().zip(lines).enumerate() {
        let output = output_text(record);
        assert_eq!(record.command(), line, "{bashrc}: {everything:?}");
        assert_eq!(record.exit(), Some(exit), "{bashrc}: {line}: {output:?}");
        // The cd line starts in HOME; only the line after it runs in the root.
        let directory = if index < 4 {
            session.home.clone()
        } else {
            PathBuf::from("/")
        };
        assert_eq!(record.directory(), directory, "{bashrc}: {line}");
        assert!(
            !output.contains(TRACED_PROMPT),
            "{bashrc}: the prompt is inside {line:?}'s output {output:?}"
        );
        if let Some(printed) = printed {
            assert!(output.contains(printed), "{bashrc}: {line}: {output:?}");
        }
    }
}

#[test]
fn bash_extdebug_runs_commands_after_a_failure() {
    bash_traced_functions_keep_marks_in_place("shopt -s extdebug");
}

#[test]
fn bash_functrace_keeps_marks_in_place() {
    bash_traced_functions_keep_marks_in_place("set -T");
}

#[test]
fn bash_extdebug_with_user_trap_keeps_marks_in_place() {
    bash_traced_functions_keep_marks_in_place(
        "shopt -s extdebug\ntrap 'printf \"%s\\n\" \"$BASH_COMMAND\" >> \"$HOME/trap.log\"' DEBUG",
    );
}

#[test]
fn bash_functrace_with_user_trap_keeps_marks_in_place() {
    bash_traced_functions_keep_marks_in_place(
        "set -T\ntrap 'printf \"%s\\n\" \"$BASH_COMMAND\" >> \"$HOME/trap.log\"' DEBUG",
    );
}

const ZDOTDIR_REPORT: &str = "print -r -- \"zdotdir=[${ZDOTDIR-unset}] env=$BONGOS_TEST_ENV rc=$BONGOS_TEST_RC\"; \
     zsh -fc 'print -r -- \"child=[${ZDOTDIR-unset}]\"'";

fn write_zsh_files(directory: &Path) {
    fs::create_dir_all(directory).expect("create zsh dir");
    fs::write(
        directory.join(".zshenv"),
        format!("{SKIP_GLOBAL_COMPINIT}typeset -g BONGOS_TEST_ENV=ran\n"),
    )
    .expect(".zshenv");
    fs::write(directory.join(".zshrc"), "typeset -g BONGOS_TEST_RC=ran\n").expect(".zshrc");
}

#[test]
fn zsh_runs_zshrc_and_restores_unset_zdotdir() {
    let Some(mut session) = Session::start("zsh", None, |home| {
        write_zsh_files(home);
        Vec::new()
    }) else {
        return;
    };
    session.wait_for_prompt();
    session.run(ZDOTDIR_REPORT);
    let output = session.last_output();
    assert!(
        output.contains("zdotdir=[unset] env=ran rc=ran"),
        "{output:?}"
    );
    assert!(output.contains("child=[unset]"), "{output:?}");
}

#[test]
fn zsh_runs_zshrc_and_restores_user_zdotdir() {
    let user_zdotdir = |home: &Path| home.join("zdot");
    let Some(mut session) = Session::start("zsh", Some(&user_zdotdir), |home| {
        write_zsh_files(&user_zdotdir(home));
        vec![(
            "ZDOTDIR".to_string(),
            user_zdotdir(home).to_string_lossy().into_owned(),
        )]
    }) else {
        return;
    };
    session.wait_for_prompt();
    session.run(ZDOTDIR_REPORT);
    let output = session.last_output();
    let expected = user_zdotdir(&session.home);
    let expected = expected.display();
    assert!(
        output.contains(&format!("zdotdir=[{expected}] env=ran rc=ran")),
        "{output:?}"
    );
    assert!(
        output.contains(&format!("child=[{expected}]")),
        "{output:?}"
    );
}

fn program(shell: &Shell) -> Option<(String, Vec<String>)> {
    let (program, args) = shell.program_and_args();
    Some((program, args.to_vec()))
}

#[test]
fn not_injected_terminals_keep_their_args_and_env() {
    let temp = tempfile::tempdir().expect("temp dir");
    let base = temp.path().join("data");
    let with_arguments = |program: &str, args: &[&str]| Shell::WithArguments {
        program: program.to_string(),
        args: args.iter().map(|arg| arg.to_string()).collect(),
        title_override: None,
    };
    let bash = Shell::Program("/bin/bash".to_string());
    let cases = [
        ("task", bash.clone(), true, false, true),
        ("setting off", bash.clone(), false, false, false),
        ("remote", bash, false, true, true),
        (
            "sh",
            Shell::Program("/bin/sh".to_string()),
            false,
            false,
            true,
        ),
        ("nu", Shell::Program("nu".to_string()), false, false, true),
        (
            "extra args",
            with_arguments("bash", &["--norc"]),
            false,
            false,
            true,
        ),
        (
            "login and extra args",
            with_arguments("zsh", &["-l", "-f"]),
            false,
            false,
            true,
        ),
    ];
    let mut env = HashMap::default();
    env.insert("BONGOS_TERM".to_string(), "true".to_string());
    env.insert("ZDOTDIR".to_string(), "/home/user/zsh".to_string());
    for (name, shell, is_task, is_remote, enabled) in cases {
        let decided = plan(&shell, is_task, is_remote, enabled);
        assert_eq!(decided, None, "{name}");
        let injected = decided.and_then(|decided| prepare(&decided, &base, None));
        let (spawned, spawn_env) = apply(injected.as_ref(), program(&shell), &env);
        assert_eq!(spawned, program(&shell), "{name}");
        assert_eq!(spawn_env, env, "{name}");
    }
    assert!(
        !base.exists(),
        "nothing is written when nothing is injected"
    );
}

#[test]
fn injected_shells_get_their_args_and_env() {
    let temp = tempfile::tempdir().expect("temp dir");
    let base = temp.path().join("data");
    let login = Shell::WithArguments {
        program: "/usr/bin/bash".to_string(),
        args: vec!["--login".to_string()],
        title_override: None,
    };
    let bash = plan(&login, false, false, true).expect("bash plan");
    assert_eq!(
        bash,
        ShellPlan {
            shell: IntegratedShell::Bash,
            program: "/usr/bin/bash".to_string(),
            login: true,
        }
    );
    // First use: the base directory does not exist yet and is written before the shell starts.
    let first = prepare(&bash, &base, None).expect("bash injection");
    let dir = base.join(content_hash());
    for (path, content) in SCRIPTS {
        assert_eq!(fs::read_to_string(dir.join(path)).expect(path), *content);
    }
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |path: &Path| fs::metadata(path).expect("metadata").permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700, "only the user may change the scripts");
        assert_eq!(mode(&dir.join("zsh")), 0o700);
        assert_eq!(mode(&dir.join("bongos.bash")), 0o600);
    }
    let rcfile = dir.join("bongos.bash").to_string_lossy().into_owned();
    assert_eq!(first.args, ["--rcfile", rcfile.as_str(), "-i"]);
    assert_eq!(first.nonce.len(), 32);
    assert!(first.nonce.chars().all(|c| c.is_ascii_hexdigit()));
    assert!(
        first
            .env
            .contains(&(NONCE_ENV.to_string(), first.nonce.clone()))
    );
    assert!(
        first
            .env
            .contains(&(BASH_LOGIN_ENV.to_string(), "1".to_string()))
    );
    let second = prepare(&bash, &base, None).expect("second bash injection");
    assert_ne!(
        first.nonce, second.nonce,
        "each terminal gets its own nonce"
    );

    let zsh = plan(&Shell::Program("zsh".to_string()), false, false, true).expect("zsh");
    let zsh_dir = dir.join("zsh").to_string_lossy().into_owned();
    let with_user =
        injection(&zsh, &dir, "n".to_string(), Some("/u/z".to_string())).expect("zsh injection");
    assert!(with_user.args.is_empty());
    assert!(
        with_user
            .env
            .contains(&("ZDOTDIR".to_string(), zsh_dir.clone()))
    );
    assert!(
        with_user
            .env
            .contains(&(USER_ZDOTDIR_ENV.to_string(), "/u/z".to_string()))
    );
    let without_user = injection(&zsh, &dir, "n".to_string(), None).expect("zsh injection");
    assert!(
        !without_user
            .env
            .iter()
            .any(|(key, _)| key == USER_ZDOTDIR_ENV)
    );

    let fish = plan(
        &Shell::Program("/opt/it's/fish".to_string()),
        false,
        false,
        true,
    )
    .expect("fish");
    let fish_injection =
        injection(&fish, Path::new("/d/it's"), "n".to_string(), None).expect("fish injection");
    assert_eq!(
        fish_injection.args,
        ["--init-command", "source '/d/it\\'s/bongos.fish'"]
    );

    let mut env = HashMap::default();
    env.insert("ZDOTDIR".to_string(), "/u/z".to_string());
    let (spawned, spawn_env) = apply(
        Some(&with_user),
        Some(("zsh".to_string(), Vec::new())),
        &env,
    );
    assert_eq!(spawned, Some(("zsh".to_string(), Vec::new())));
    assert_eq!(spawn_env.get("ZDOTDIR"), Some(&zsh_dir));
    assert_eq!(spawn_env.get(NONCE_ENV).map(String::as_str), Some("n"));
}

#[test]
fn unwritable_base_means_no_injection() {
    let temp = tempfile::tempdir().expect("temp dir");
    let file = temp.path().join("not a directory");
    fs::write(&file, "x").expect("write file");
    let bash = plan(&Shell::Program("bash".to_string()), false, false, true).expect("plan");
    for base in [file.clone(), file.join("below")] {
        assert!(write_scripts(&base).is_err(), "{}", base.display());
        let injected: Option<Injection> = prepare(&bash, &base, None);
        assert_eq!(injected, None, "{}", base.display());
    }
}

fn tree(directory: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files = Vec::new();
    let mut pending = vec![directory.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in fs::read_dir(&next).expect("read dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                pending.push(path);
            } else {
                let relative = path
                    .strip_prefix(directory)
                    .expect("inside")
                    .to_string_lossy()
                    .into_owned();
                files.push((relative, fs::read(&path).expect("read file")));
            }
        }
    }
    files.sort();
    files
}

#[test]
fn concurrent_script_writes_end_valid() {
    let temp = tempfile::tempdir().expect("temp dir");
    let base = temp.path().join("data");
    // What a writer that crashed would leave behind.
    let stray_dir = base.join(format!("{TEMP_PREFIX}1-stray"));
    fs::create_dir_all(&stray_dir).expect("stray dir");
    fs::write(stray_dir.join("bongos.bash"), "half a scr").expect("stray script");
    fs::write(base.join(format!("{TEMP_PREFIX}2-file")), "x").expect("stray file");

    let writers = 8;
    let barrier = Arc::new(Barrier::new(writers));
    let threads: Vec<_> = (0..writers)
        .map(|_| {
            let barrier = barrier.clone();
            let base = base.clone();
            std::thread::spawn(move || {
                barrier.wait();
                write_scripts(&base)
            })
        })
        .collect();
    let target = base.join(content_hash());
    for thread in threads {
        let written = thread
            .join()
            .expect("writer thread")
            .expect("write scripts");
        assert_eq!(written, target);
    }

    let mut expected: Vec<(String, Vec<u8>)> = SCRIPTS
        .iter()
        .map(|(path, content)| (path.to_string(), content.as_bytes().to_vec()))
        .collect();
    expected.sort();
    assert_eq!(tree(&target), expected);
    let mut entries: Vec<String> = fs::read_dir(&base)
        .expect("read base")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    entries.sort();
    let mut expected_entries = vec![
        content_hash(),
        format!("{TEMP_PREFIX}1-stray"),
        format!("{TEMP_PREFIX}2-file"),
    ];
    expected_entries.sort();
    assert_eq!(
        entries, expected_entries,
        "no temp directory is left behind"
    );

    // A damaged hash directory is replaced on the next write.
    fs::write(target.join("zsh/.zshrc"), "cut sh").expect("damage");
    assert_eq!(write_scripts(&base).expect("rewrite"), target);
    assert_eq!(tree(&target), expected);
}

#[test]
fn symlinked_or_open_hash_dir_is_replaced() {
    use std::os::unix::fs::PermissionsExt as _;
    let temp = tempfile::tempdir().expect("temp dir");
    let elsewhere = temp.path().join("elsewhere");
    let real = write_scripts(&elsewhere).expect("write elsewhere");
    let base = temp.path().join("data");
    fs::create_dir(&base).expect("create base");
    let target = base.join(content_hash());
    std::os::unix::fs::symlink(&real, &target).expect("symlink hash dir");

    assert_eq!(write_scripts(&base).expect("write"), target);
    let metadata = fs::symlink_metadata(&target).expect("target metadata");
    assert!(
        metadata.is_dir(),
        "the symlink is replaced by a real directory"
    );
    assert_eq!(tree(&target), tree(&real));
    assert!(
        real.join("bongos.bash").is_file(),
        "the link's target is left alone"
    );

    // A script others can change is not used either.
    let script = target.join("bongos.bash");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o622)).expect("chmod");
    assert_eq!(write_scripts(&base).expect("rewrite"), target);
    let mode = fs::metadata(&script)
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);

    let entries: Vec<_> = fs::read_dir(&base)
        .expect("read base")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(
        entries,
        [content_hash()],
        "the damaged entries are cleaned up"
    );
}

// Standard error on a PTY of its own: the scripts move each command's fd 2 to the slave named in
// the environment and give it back before the command end mark.

impl Session {
    fn stderr(&mut self) -> &mut SessionStderr {
        self.stderr.as_mut().expect("a session with a stderr pty")
    }

    /// A copy of the last record both readers built.
    fn last_captured(&mut self) -> (String, String, bool, Option<i32>) {
        let store = self.stderr().store.lock();
        let record = store.last().expect("a command record");
        (
            stream_text(record, Stream::Stdout),
            stream_text(record, Stream::Stderr),
            record.separable(),
            record.exit(),
        )
    }
}

/// The shells whose scripts hold the standard error hooks. Bash is skipped visibly when it is
/// older than 4.1 (it cannot pick the descriptor for the saved fd 2); zsh's hooks are tested
/// whenever zsh is installed, though bongos only turns them on with `ZSH_SEPARATE_STDERR`.
#[allow(clippy::disallowed_methods)] // A blocking spawn is what a test of real shells needs.
fn start_with_stderr(shell: &str) -> Option<Session> {
    if shell == "bash"
        && let Some(program) = find_program("bash")
    {
        let output = Command::new(program)
            .arg("--version")
            .output()
            .expect("bash --version");
        let version =
            crate::shell_integration::parse_bash_version(&String::from_utf8_lossy(&output.stdout));
        if version.is_none_or(|version| version < (4, 1)) {
            eprintln!("skipped: bash {version:?} is older than 4.1");
            return None;
        }
    }
    let mut session = Session::start_with_stderr(shell)?;
    session.wait_for_prompt();
    Some(session)
}

macro_rules! per_stderr_shell {
    ($case:ident) => {
        mod $case {
            #[test]
            fn bash() {
                super::$case("bash");
            }

            #[test]
            fn zsh() {
                super::$case("zsh");
            }
        }
    };
}

per_stderr_shell!(stderr_streams_land_apart);
per_stderr_shell!(stderr_both_fds_are_terminals);
per_stderr_shell!(stderr_large_burst_does_not_block);

fn stderr_streams_land_apart(shell: &str) {
    let Some(mut session) = start_with_stderr(shell) else {
        return;
    };
    // The markers are put together when the command runs, so the echoed command line never
    // holds them.
    session.run("sh -c 'printf \"out-%s\\n\" marker; printf \"err-%s\\n\" marker >&2; exit 3'");
    let (stdout, stderr, separable, exit) = session.last_captured();
    assert_eq!(exit, Some(3), "{shell}");
    assert!(separable, "{shell}");
    assert_eq!(stdout, "out-marker\r\n", "{shell}");
    assert_eq!(stderr, "err-marker\r\n", "{shell}");
    assert!(
        !String::from_utf8_lossy(&session.output).contains("err-marker"),
        "{shell}: standard error reached the main pty"
    );
    session.stderr().wait_shown("err-marker\r\n");

    // fd 2 is the main terminal again between commands: a second command still splits, and
    // the prompt's own output stays on the main PTY.
    session.run("printf 'second\\n' >&2");
    assert!(
        !String::from_utf8_lossy(&session.output).contains("second\r\n"),
        "{shell}: standard error reached the main pty"
    );
    let (stdout, stderr, _, _) = session.last_captured();
    assert_eq!(
        (stdout.as_str(), stderr.as_str()),
        ("", "second\r\n"),
        "{shell}"
    );
}

fn stderr_both_fds_are_terminals(shell: &str) {
    let Some(mut session) = start_with_stderr(shell) else {
        return;
    };
    session
        .run("if test -t 1 && test -t 2; then echo TTY-BOTH; else echo TTY-MISSING; fi; tty <&2");
    let (stdout, stderr, _, exit) = session.last_captured();
    assert_eq!(exit, Some(0), "{shell}: {stderr:?}");
    assert!(stdout.contains("TTY-BOTH"), "{shell}: {stdout:?}");
    let slave_path = session
        .stderr()
        .reader
        .stream()
        .pty()
        .slave_path()
        .display()
        .to_string();
    assert!(
        stdout.contains(&slave_path),
        "{shell}: fd 2 is not {slave_path}: {stdout:?}"
    );
}

/// 64 KiB is more than the kernel holds unread, so the command only finishes because the reader
/// thread reads while it runs.
fn stderr_large_burst_does_not_block(shell: &str) {
    let Some(mut session) = start_with_stderr(shell) else {
        return;
    };
    session.run("head -c 65536 /dev/zero | tr '\\0' e >&2; printf tail-marker >&2");
    let (stdout, stderr, _, exit) = session.last_captured();
    assert_eq!(exit, Some(0), "{shell}");
    assert_eq!(stdout, "", "{shell}");
    let mut expected = "e".repeat(65536);
    expected.push_str("tail-marker");
    assert_eq!(stderr.len(), expected.len(), "{shell}");
    assert!(
        stderr == expected,
        "{shell}: the standard error stream differs"
    );
}

/// Without the environment variable the bash script leaves fd 2 alone, and a path it cannot
/// open does not break the command.
#[test]
fn bash_without_or_with_a_bad_err_tty_keeps_fd_2() {
    for extra in [
        Vec::new(),
        vec![(ERR_TTY_ENV.to_string(), "/nonexistent/tty".to_string())],
    ] {
        let Some(mut session) = Session::start("bash", None, move |_| extra) else {
            return;
        };
        session.wait_for_prompt();
        session.run("printf 'on-main\\n' >&2; true");
        assert!(
            session.last_output().contains("on-main"),
            "{:?}",
            session.last_output()
        );
        let store = session.store();
        assert_eq!(store.last().expect("a record").exit(), Some(0));
    }
}
