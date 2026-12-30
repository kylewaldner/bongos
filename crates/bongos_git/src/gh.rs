//! The `gh` runner: the command, its credentials and the one classifier of its failures.
//!
//! A [`GhCommand`] runs the GitHub command-line tool over a named [`GhPolicy`] (the variables it
//! sets, and whether a `gh api` call is pinned to github.com) and a [`Credentials`] mode (which
//! token variables the child sees). With a token, every text the runner hands back (the standard
//! output, the error output inside a [`GhFailure`], the text of a start or read error) has the
//! token replaced by `<redacted>`. [`classify`] turns a failed run into a [`GhFailure`] holding
//! every [`GhClass`] its error output names, from one phrase table; each caller decides which
//! class wins.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Output};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use bongos_redact::{Redactor, SecretValue};
use futures::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use util::command::Stdio;

/// The host every `gh api` call of [`GhPolicy::REVIEW`] names with `--hostname`.
pub const GITHUB_HOST: &str = "github.com";

/// The text a token is replaced with in what the runner returns.
pub const REDACTED: &str = "<redacted>";

/// The token variables `gh` reads. [`Credentials::Token`] and [`Credentials::NoToken`] remove all
/// of them.
pub const TOKEN_VARIABLES: [&str; 4] = [
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
];

/// How a `gh` child is set up apart from its token: the variables set, the variables removed and
/// whether a leading `api` argument is followed by `--hostname github.com`.
#[derive(Debug, PartialEq, Eq)]
pub struct GhPolicy {
    name: &'static str,
    sets: &'static [(&'static str, &'static str)],
    removed: &'static [&'static str],
    pin_api_host: bool,
}

impl GhPolicy {
    /// The forge's calls: no prompt, no color and no update notice, so the output is plain text
    /// and a call never waits on a person.
    pub const FORGE: GhPolicy = GhPolicy {
        name: "forge",
        sets: &[
            ("GH_PROMPT_DISABLED", "1"),
            ("NO_COLOR", "1"),
            ("GH_NO_UPDATE_NOTIFIER", "1"),
        ],
        removed: &[],
        pin_api_host: false,
    };

    /// Review mode's calls: `GH_HOST` is removed and every `gh api` call names github.com, so a
    /// request can only go there.
    pub const REVIEW: GhPolicy = GhPolicy {
        name: "review",
        sets: &[],
        removed: &["GH_HOST"],
        pin_api_host: true,
    };

    /// Changes nothing: the child gets the environment and arguments it is given.
    pub const PLAIN: GhPolicy = GhPolicy {
        name: "plain",
        sets: &[],
        removed: &[],
        pin_api_host: false,
    };

    /// The policy's name, as `Debug` of a [`GhCommand`] shows it.
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// The variables the policy sets.
    pub fn sets(&self) -> &'static [(&'static str, &'static str)] {
        self.sets
    }

    /// The variables the policy removes.
    pub fn removed(&self) -> &'static [&'static str] {
        self.removed
    }
}

/// Which token a `gh` child sees.
#[derive(Clone, PartialEq, Eq)]
pub enum Credentials {
    /// The command-line tool's own login and the environment bongos was started with: no token
    /// variable is touched.
    CliLogin,
    /// This token is the only one the child sees, as `GH_TOKEN`; every text the runner returns
    /// has it replaced by `<redacted>`.
    Token(SecretValue),
    /// No token variable reaches the child, so it uses its stored login only.
    NoToken,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Credentials::CliLogin => "CliLogin",
            Credentials::Token(_) => "Token",
            Credentials::NoToken => "NoToken",
        })
    }
}

/// The error of [`GhCommand::run`] and [`GhCommand::run_sync`].
#[derive(Debug, thiserror::Error)]
pub enum GhRunError {
    /// The child could not be started; the text names the program.
    #[error("cannot run gh: {0}")]
    Spawn(io::Error),
    /// The timer or timeout ended the run first; the child was killed and reaped.
    #[error("timed out; the gh process was stopped")]
    TimedOut,
    /// The child's output or exit status could not be read.
    #[error("could not read the GitHub CLI: {0}")]
    Read(io::Error),
    /// The child exited unsuccessfully.
    #[error("{0}")]
    Failed(GhFailure),
}

/// A kind of `gh` failure, named by a phrase of its error output.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GhClass {
    /// The program is not installed (exit 127 with no text or a "not found" text).
    Missing,
    /// GitHub's rate limit stopped the call.
    RateLimited,
    /// The command-line tool has no valid login or token.
    LoggedOut,
    /// The credentials are known but may not do this.
    Forbidden,
    /// An issue could not be assigned to the user named.
    AssignRefused,
    /// The repository, pull request or other thing asked for does not exist.
    NotFound,
    /// GitHub could not be reached.
    Offline,
    /// GitHub answered with a transient server error (5xx). Only the forge retries it as
    /// offline; other callers ignore it.
    ServerError,
}

impl GhClass {
    /// Every class, in order.
    pub const ALL: [GhClass; 8] = [
        GhClass::Missing,
        GhClass::RateLimited,
        GhClass::LoggedOut,
        GhClass::Forbidden,
        GhClass::AssignRefused,
        GhClass::NotFound,
        GhClass::Offline,
        GhClass::ServerError,
    ];

    fn bit(self) -> u8 {
        1 << self as u8
    }
}

/// A set of [`GhClass`]es, iterated in the order of [`GhClass::ALL`].
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct GhClasses(u8);

impl GhClasses {
    /// Whether `class` is in the set.
    pub fn has(self, class: GhClass) -> bool {
        self.0 & class.bit() != 0
    }

    /// Adds `class` to the set.
    pub fn insert(&mut self, class: GhClass) {
        self.0 |= class.bit();
    }

    /// Whether the set holds no class.
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The classes in the set, in the order of [`GhClass::ALL`].
    pub fn iter(self) -> impl Iterator<Item = GhClass> {
        GhClass::ALL
            .into_iter()
            .filter(move |class| self.has(*class))
    }
}

impl FromIterator<GhClass> for GhClasses {
    fn from_iter<I: IntoIterator<Item = GhClass>>(classes: I) -> Self {
        let mut set = GhClasses::default();
        for class in classes {
            set.insert(class);
        }
        set
    }
}

impl fmt::Debug for GhClasses {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_set().entries(self.iter()).finish()
    }
}

/// A `gh` run that exited unsuccessfully: its exit code (`None` when a signal stopped it), its
/// error output as it was written (with a token redacted) and every class the output names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GhFailure {
    pub exit: Option<i32>,
    pub stderr: String,
    pub classes: GhClasses,
    resets_at: Option<u64>,
}

impl GhFailure {
    /// Whether the failure is of `class`.
    pub fn has(&self, class: GhClass) -> bool {
        self.classes.has(class)
    }

    /// When the rate limit resets, as a unix time in seconds: present only for a
    /// [`GhClass::RateLimited`] failure whose text carried an absolute time
    /// (`x-ratelimit-reset: <secs>`, `reset at <secs>` or `resets at <secs>`).
    pub fn resets_at(&self) -> Option<u64> {
        self.resets_at
    }
}

impl fmt::Display for GhFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = self.stderr.trim();
        match self.exit {
            _ if !text.is_empty() => formatter.write_str(text),
            Some(code) => write!(formatter, "gh exited with status {code}"),
            None => formatter.write_str("gh was stopped by a signal"),
        }
    }
}

impl std::error::Error for GhFailure {}

/// The one phrase table: a failure is of every class whose phrase occurs in its lowercased error
/// output. A [`GhClass::Missing`] phrase counts only with exit code 127.
const PHRASES: &[(GhClass, &str)] = &[
    (GhClass::Missing, "executable file not found"),
    (GhClass::Missing, "command not found"),
    (GhClass::Missing, "no such file or directory"),
    (GhClass::RateLimited, "api rate limit exceeded"),
    (GhClass::RateLimited, "secondary rate limit"),
    (GhClass::RateLimited, "rate limit exceeded"),
    (GhClass::RateLimited, "http 429"),
    (GhClass::RateLimited, "abuse detection"),
    (GhClass::LoggedOut, "gh auth login"),
    (GhClass::LoggedOut, "not logged in"),
    (GhClass::LoggedOut, "authentication required"),
    (GhClass::LoggedOut, "bad credentials"),
    (GhClass::LoggedOut, "http 401"),
    (GhClass::Forbidden, "http 403"),
    (GhClass::Forbidden, "resource not accessible by integration"),
    (GhClass::AssignRefused, "could not assign user"),
    (GhClass::NotFound, "http 404"),
    (GhClass::NotFound, "not found"),
    (GhClass::NotFound, "could not resolve to a"),
    (GhClass::Offline, "could not resolve host"),
    (GhClass::Offline, "dial tcp"),
    (GhClass::Offline, "timeout"),
    (GhClass::Offline, "timed out"),
    (GhClass::Offline, "connection refused"),
    (GhClass::Offline, "network is unreachable"),
    (GhClass::Offline, "no route to host"),
    (GhClass::Offline, "tls handshake"),
    (GhClass::Offline, "connection reset"),
    (GhClass::Offline, "temporary failure in name resolution"),
    (GhClass::Offline, "error connecting to"),
    (GhClass::Offline, "no such host"),
    (GhClass::Offline, "i/o timeout"),
    (GhClass::ServerError, "http 500"),
    (GhClass::ServerError, "http 502"),
    (GhClass::ServerError, "http 503"),
    (GhClass::ServerError, "http 504"),
    (GhClass::ServerError, "bad gateway"),
    (GhClass::ServerError, "service unavailable"),
    (GhClass::ServerError, "gateway time-out"),
];

/// Classifies a failed `gh` run from its exit code (`None` when a signal stopped it) and its
/// error output: the failure holds every class whose phrase occurs, case-insensitively, and
/// [`GhClass::Missing`] for exit 127 with an empty text or a "not found" text. The exit code
/// alone adds no other class. Never panics.
pub fn classify(exit: Option<i32>, stderr: &str) -> GhFailure {
    let lower = stderr.to_lowercase();
    let mut classes = GhClasses::default();
    for (class, phrase) in PHRASES {
        if *class == GhClass::Missing && exit != Some(127) {
            continue;
        }
        if lower.contains(phrase) {
            classes.insert(*class);
        }
    }
    if exit == Some(127) && stderr.trim().is_empty() {
        classes.insert(GhClass::Missing);
    }
    let resets_at = if classes.has(GhClass::RateLimited) {
        reset_time(&lower)
    } else {
        None
    };
    GhFailure {
        exit,
        stderr: stderr.to_string(),
        classes,
        resets_at,
    }
}

/// The absolute reset time a rate-limit text carries, read after `x-ratelimit-reset:`,
/// `reset at` or `resets at`; a relative hint ("try again in 60 seconds") gives `None`.
fn reset_time(lower: &str) -> Option<u64> {
    for marker in ["x-ratelimit-reset:", "reset at", "resets at"] {
        if let Some(index) = lower.find(marker) {
            let rest = lower[index + marker.len()..].trim_start();
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            if let Ok(value) = digits.parse() {
                return Some(value);
            }
        }
    }
    None
}

/// One change to the child's environment, in the order they are applied.
enum EnvChange {
    Set(OsString, OsString),
    Remove(OsString),
}

/// A `gh` command: the program, its arguments and directory, the [`GhPolicy`] and
/// [`Credentials`] it runs over, the variables it starts with and the input it reads.
///
/// The variables given with [`GhCommand::env`] stand in for the environment the child inherits:
/// the policy and then the credentials apply over them, so a token variable given there is
/// removed by [`Credentials::Token`] and [`Credentials::NoToken`] like an inherited one.
#[derive(Clone)]
pub struct GhCommand {
    program: OsString,
    policy: &'static GhPolicy,
    credentials: Credentials,
    current_dir: Option<PathBuf>,
    args: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
    stdin: Option<String>,
}

impl GhCommand {
    /// A command running `program` (a name looked up on `PATH`, or a path).
    pub fn new(
        program: impl AsRef<OsStr>,
        policy: &'static GhPolicy,
        credentials: Credentials,
    ) -> Self {
        Self {
            program: program.as_ref().to_os_string(),
            policy,
            credentials,
            current_dir: None,
            args: Vec::new(),
            env: Vec::new(),
            stdin: None,
        }
    }

    pub fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Self {
        self.args.push(arg.as_ref().to_os_string());
        self
    }

    pub fn args<I, S>(&mut self, args: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.args
            .extend(args.into_iter().map(|arg| arg.as_ref().to_os_string()));
        self
    }

    /// The directory the child runs in.
    pub fn current_dir(&mut self, directory: impl AsRef<Path>) -> &mut Self {
        self.current_dir = Some(directory.as_ref().to_path_buf());
        self
    }

    /// A variable the child starts with, as if inherited (a test's `PATH`, say); the policy and
    /// the credentials apply after it.
    pub fn env(&mut self, name: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self {
        self.env
            .push((name.as_ref().to_os_string(), value.as_ref().to_os_string()));
        self
    }

    /// The input the child reads, written while its output is read and then closed. Without it
    /// the child's input is empty.
    pub fn stdin(&mut self, input: String) -> &mut Self {
        self.stdin = Some(input);
        self
    }

    /// The policy the command runs over.
    pub fn policy(&self) -> &'static GhPolicy {
        self.policy
    }

    /// The arguments the child gets: the given ones, with `--hostname github.com` after a
    /// leading `api` when the policy pins the host.
    pub fn child_args(&self) -> Vec<OsString> {
        let mut args = self.args.clone();
        if self.policy.pin_api_host && args.first().is_some_and(|first| first == "api") {
            args.splice(
                1..1,
                [OsString::from("--hostname"), OsString::from(GITHUB_HOST)],
            );
        }
        args
    }

    /// The changes to the inherited environment: the given variables, then the policy's, then
    /// the credentials'.
    fn environment(&self) -> Vec<EnvChange> {
        let mut changes = self
            .env
            .iter()
            .map(|(name, value)| EnvChange::Set(name.clone(), value.clone()))
            .collect::<Vec<_>>();
        changes.extend(
            self.policy
                .removed
                .iter()
                .map(|name| EnvChange::Remove(OsString::from(*name))),
        );
        changes.extend(
            self.policy
                .sets
                .iter()
                .map(|(name, value)| EnvChange::Set(OsString::from(*name), OsString::from(*value))),
        );
        if !matches!(self.credentials, Credentials::CliLogin) {
            changes.extend(
                TOKEN_VARIABLES
                    .iter()
                    .map(|name| EnvChange::Remove(OsString::from(*name))),
            );
        }
        if let Credentials::Token(token) = &self.credentials {
            changes.push(EnvChange::Set("GH_TOKEN".into(), token.expose().into()));
        }
        changes
    }

    /// What hides the token in returned texts; it changes nothing without a token.
    fn token_redactor(&self) -> Redactor {
        match &self.credentials {
            Credentials::Token(token) => Redactor::new([token.clone()]).with_marker(REDACTED),
            Credentials::CliLogin | Credentials::NoToken => Redactor::default(),
        }
    }

    /// A start error, naming the program, with the token hidden.
    fn spawn_error(&self, error: io::Error, redactor: &Redactor) -> io::Error {
        let named = io::Error::new(
            error.kind(),
            format!("{}: {error}", self.program.to_string_lossy()),
        );
        masked(named, redactor)
    }

    fn async_command(&self) -> util::command::Command {
        let mut command = util::command::new_command(&self.program);
        command.args(self.child_args());
        for change in self.environment() {
            match change {
                EnvChange::Set(name, value) => command.env(name, value),
                EnvChange::Remove(name) => command.env_remove(name),
            };
        }
        if let Some(directory) = &self.current_dir {
            command.current_dir(directory);
        }
        command.kill_on_drop(true);
        command
    }

    /// Runs the child until it ends or `timer` resolves, writing its input while both pipes
    /// are read. Returns the output with the token hidden.
    async fn finish(
        &self,
        timer: impl Future<Output = ()>,
        redactor: &Redactor,
    ) -> Result<Output, GhRunError> {
        let mut command = self.async_command();
        command
            .stdin(if self.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|error| GhRunError::Spawn(self.spawn_error(error, redactor)))?;
        let pipe = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let input = self.stdin.clone();
        let finished = {
            let work = async {
                let feed = async move {
                    if let (Some(mut pipe), Some(input)) = (pipe, input) {
                        // A child that exits without reading its input closes the pipe; its exit
                        // status says what went wrong, so a failed write is no error of its own.
                        pipe.write_all(input.as_bytes()).await.ok();
                        pipe.close().await.ok();
                    }
                };
                let ((), stdout, stderr) = futures::join!(feed, read_all(stdout), read_all(stderr));
                (stdout, stderr, child.status().await)
            };
            futures::pin_mut!(work, timer);
            match futures::future::select(work, timer).await {
                futures::future::Either::Left((finished, _)) => Some(finished),
                futures::future::Either::Right(((), _)) => None,
            }
        };
        let Some((stdout, stderr, status)) = finished else {
            // An error here means it already ended; the wait reaps it either way.
            child.kill().ok();
            child.status().await.ok();
            return Err(GhRunError::TimedOut);
        };
        let read = |error: io::Error| GhRunError::Read(masked(error, redactor));
        Ok(Output {
            status: status.map_err(read)?,
            stdout: hidden_bytes(stdout.map_err(read)?, redactor),
            stderr: hidden_bytes(stderr.map_err(read)?, redactor),
        })
    }

    /// Runs the child until it ends or `timer` resolves and returns its standard output. When
    /// `timer` is first the child is killed and reaped and the error is
    /// [`GhRunError::TimedOut`]; an unsuccessful exit is [`GhRunError::Failed`], classified.
    pub async fn run(&self, timer: impl Future<Output = ()>) -> Result<String, GhRunError> {
        let redactor = self.token_redactor();
        let output = self.finish(timer, &redactor).await?;
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        if output.status.success() {
            Ok(stdout)
        } else {
            Err(GhRunError::Failed(classify(
                output.status.code(),
                &String::from_utf8_lossy(&output.stderr),
            )))
        }
    }

    /// [`GhCommand::run`] on this thread, for a caller on a background thread without an
    /// executor: helper threads write the input and read both pipes, and when `timeout` passes
    /// first the child is killed and reaped and the error is [`GhRunError::TimedOut`]. It is
    /// the hang guard of a child that never ends.
    #[allow(
        clippy::disallowed_methods,
        reason = "the blocking form runs on background threads and needs a killable child with a hard timeout"
    )]
    pub fn run_sync(&self, timeout: Duration) -> Result<String, GhRunError> {
        let redactor = self.token_redactor();
        let mut command = std::process::Command::new(&self.program);
        command.args(self.child_args());
        for change in self.environment() {
            match change {
                EnvChange::Set(name, value) => command.env(name, value),
                EnvChange::Remove(name) => command.env_remove(name),
            };
        }
        if let Some(directory) = &self.current_dir {
            command.current_dir(directory);
        }
        command
            .stdin(if self.stdin.is_some() {
                std::process::Stdio::piped()
            } else {
                std::process::Stdio::null()
            })
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|error| GhRunError::Spawn(self.spawn_error(error, &redactor)))?;
        if let (Some(input), Some(mut pipe)) = (self.stdin.clone(), child.stdin.take()) {
            thread::spawn(move || {
                use std::io::Write as _;
                // As in `run`, a child that does not read its input says so by its exit status.
                pipe.write_all(input.as_bytes()).ok();
            });
        }
        let (out_tx, out_rx) = mpsc::channel();
        let (err_tx, err_rx) = mpsc::channel();
        if let Some(pipe) = child.stdout.take() {
            thread::spawn(move || out_tx.send(read_to_end(pipe)).ok());
        }
        if let Some(pipe) = child.stderr.take() {
            thread::spawn(move || err_tx.send(read_to_end(pipe)).ok());
        }

        let deadline = Instant::now().checked_add(timeout);
        let remaining = || match deadline {
            Some(deadline) => deadline.saturating_duration_since(Instant::now()),
            None => Duration::MAX,
        };
        let stdout = out_rx.recv_timeout(remaining());
        let stderr = err_rx.recv_timeout(remaining());
        let (Ok(stdout), Ok(stderr)) = (stdout, stderr) else {
            // An error here means it already ended; the wait reaps it either way.
            child.kill().ok();
            child.wait().ok();
            return Err(GhRunError::TimedOut);
        };
        let read = |error: io::Error| GhRunError::Read(masked(error, &redactor));
        let status = child.wait().map_err(read)?;
        let stdout = hidden_bytes(stdout.map_err(read)?, &redactor);
        let stderr = hidden_bytes(stderr.map_err(read)?, &redactor);
        if status.success() {
            Ok(String::from_utf8_lossy(&stdout).into_owned())
        } else {
            Err(GhRunError::Failed(classify(
                status.code(),
                &String::from_utf8_lossy(&stderr),
            )))
        }
    }

    /// Runs the child to its end and returns its output, with the token hidden; an unsuccessful
    /// exit is not an error.
    pub async fn output(&self) -> io::Result<Output> {
        let redactor = self.token_redactor();
        match self.finish(futures::future::pending(), &redactor).await {
            Ok(output) => Ok(output),
            Err(GhRunError::Spawn(error) | GhRunError::Read(error)) => Err(error),
            Err(other) => Err(io::Error::other(other.to_string())),
        }
    }

    /// Runs the child to its end with no input and its output discarded, and returns its exit
    /// status.
    pub async fn status(&self) -> io::Result<ExitStatus> {
        let redactor = self.token_redactor();
        let mut command = self.async_command();
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = command
            .spawn()
            .map_err(|error| self.spawn_error(error, &redactor))?;
        child
            .status()
            .await
            .map_err(|error| masked(error, &redactor))
    }
}

impl fmt::Debug for GhCommand {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let env = self
            .env
            .iter()
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        formatter
            .debug_struct("GhCommand")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("policy", &self.policy.name())
            .field("credentials", &self.credentials)
            .field("current_dir", &self.current_dir)
            .field("env", &env)
            .field("stdin", &self.stdin.as_ref().map(String::len))
            .finish()
    }
}

/// `error` with the token hidden in its text; its kind is kept.
fn masked(error: io::Error, redactor: &Redactor) -> io::Error {
    if redactor.is_empty() {
        return error;
    }
    io::Error::new(
        error.kind(),
        redactor.redact_str(&error.to_string()).into_owned(),
    )
}

/// `bytes` with the token hidden; without a token they are returned as they are.
fn hidden_bytes(bytes: Vec<u8>, redactor: &Redactor) -> Vec<u8> {
    if redactor.is_empty() {
        return bytes;
    }
    redactor
        .redact_str(&String::from_utf8_lossy(&bytes))
        .into_owned()
        .into_bytes()
}

fn read_to_end(mut pipe: impl io::Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    pipe.read_to_end(&mut bytes)?;
    Ok(bytes)
}

async fn read_all(pipe: Option<impl AsyncRead + Unpin>) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if let Some(mut pipe) = pipe {
        pipe.read_to_end(&mut bytes).await?;
    }
    Ok(bytes)
}

#[cfg(test)]
#[path = "gh_tests.rs"]
mod tests;
