//! [`GitCommand`], a git child built over an [`EnvPolicy`], and the [`GitError`] its `run` forms
//! return.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Output;

use bongos_redact::SecretValue;
use futures::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use util::command::Stdio;

use crate::env::EnvPolicy;

/// The message of [`GitError::GitMissing`].
const GIT_MISSING: &str =
    "git is not installed (needed for project repositories); install git and try again";

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("git is not installed (needed for project repositories); install git and try again")]
    GitMissing,
    #[error("running git {args}: {message}")]
    Spawn { args: String, message: String },
    #[error("git {args} failed: {stderr}")]
    Failed { args: String, stderr: String },
    /// Git refused to remove a worktree that is locked; prints as `Failed` does.
    #[error("git {args} failed: {stderr}")]
    WorktreeLocked { args: String, stderr: String },
    /// The repository git would use in the directory was written by a sandboxed job.
    #[error("{message}")]
    Refused { message: String },
}

impl GitError {
    /// The text a person sees when git is missing.
    pub fn missing_message() -> &'static str {
        GIT_MISSING
    }
}

/// Runs `future` to completion on this thread. Never call it on the main thread: the foreground
/// executor would stall until the child ends.
pub fn run_blocking<F: Future>(future: F) -> F::Output {
    futures::executor::block_on(future)
}

/// One change a caller makes to the environment, after the policy's.
#[derive(Clone)]
enum EnvChange {
    Set(OsString, OsString),
    Secret(OsString, SecretValue),
    Remove(OsString),
}

/// A git command: the binary, its arguments and directory, the [`EnvPolicy`] its environment is
/// built over, the caller's own variables (applied after the policy's, so they win) and the
/// input it reads. Its child is killed when the future running it is dropped, unless
/// [`GitCommand::kill_on_drop`] turns that off.
#[derive(Clone)]
pub struct GitCommand {
    binary: PathBuf,
    policy: &'static EnvPolicy,
    current_dir: Option<PathBuf>,
    args: Vec<OsString>,
    env: Vec<EnvChange>,
    stdin: Option<Vec<u8>>,
    kill_on_drop: bool,
}

impl GitCommand {
    pub fn new(binary: impl Into<PathBuf>, policy: &'static EnvPolicy) -> Self {
        Self {
            binary: binary.into(),
            policy,
            current_dir: None,
            args: Vec::new(),
            env: Vec::new(),
            stdin: None,
            kill_on_drop: true,
        }
    }

    pub fn current_dir(&mut self, directory: impl AsRef<Path>) -> &mut Self {
        self.current_dir = Some(directory.as_ref().to_path_buf());
        self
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

    /// Sets `name` on the child, after the policy, so it wins over the policy's removals and sets.
    pub fn env(&mut self, name: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self {
        self.env.push(EnvChange::Set(
            name.as_ref().to_os_string(),
            value.as_ref().to_os_string(),
        ));
        self
    }

    pub fn env_remove(&mut self, name: impl AsRef<OsStr>) -> &mut Self {
        self.env
            .push(EnvChange::Remove(name.as_ref().to_os_string()));
        self
    }

    /// [`GitCommand::env`] for a secret: `Debug` names the variable but never shows the value.
    pub fn secret_env(&mut self, name: impl AsRef<OsStr>, value: SecretValue) -> &mut Self {
        self.env
            .push(EnvChange::Secret(name.as_ref().to_os_string(), value));
        self
    }

    /// The input the child reads; it is written while the output is read, then closed. Without
    /// it the child's stdin is empty.
    pub fn stdin(&mut self, input: Vec<u8>) -> &mut Self {
        self.stdin = Some(input);
        self
    }

    /// Whether the child is killed when the future running it is dropped (on by default).
    pub fn kill_on_drop(&mut self, kill_on_drop: bool) -> &mut Self {
        self.kill_on_drop = kill_on_drop;
        self
    }

    /// The arguments joined by spaces, lossy, as error texts show them.
    pub fn shown(&self) -> String {
        self.args
            .iter()
            .map(|arg| arg.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The policy the environment is built over.
    pub fn policy(&self) -> &'static EnvPolicy {
        self.policy
    }

    /// The command with the binary, arguments, directory and environment, for an owner that
    /// spawns the child itself. The input set with [`GitCommand::stdin`] is not part of it.
    pub fn into_command(self) -> util::command::Command {
        self.build()
    }

    fn build(&self) -> util::command::Command {
        let mut command = util::command::new_command(&self.binary);
        self.policy.apply(&mut command);
        for change in &self.env {
            match change {
                EnvChange::Set(name, value) => command.env(name, value),
                EnvChange::Secret(name, value) => command.env(name, value.expose()),
                EnvChange::Remove(name) => command.env_remove(name),
            };
        }
        if let Some(directory) = &self.current_dir {
            command.current_dir(directory);
        }
        command.args(&self.args).kill_on_drop(self.kill_on_drop);
        command
    }

    /// Runs the child to its end and returns its output; a non-zero exit is not an error. The
    /// input is written while the output is read, so a large answer never fills its pipe and
    /// stalls the writer; a write error counts only when the child succeeded.
    pub async fn output(&self) -> io::Result<Output> {
        self.output_until(futures::future::pending()).await
    }

    /// [`GitCommand::output`] until `timeout` resolves, whichever is first. When `timeout` is
    /// first the child is killed and reaped, and the error is [`io::ErrorKind::TimedOut`].
    pub async fn output_until(&self, timeout: impl Future<Output = ()>) -> io::Result<Output> {
        let mut command = self.build();
        command
            .stdin(if self.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn()?;
        let pipe = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let input = self.stdin.clone();
        let feed = async move {
            if let (Some(mut pipe), Some(input)) = (pipe, input) {
                pipe.write_all(&input).await?;
                pipe.close().await?;
            }
            Ok::<(), io::Error>(())
        };
        let io = async { futures::join!(feed, read_all(stdout), read_all(stderr)) };
        futures::pin_mut!(io, timeout);
        let (fed, stdout, stderr) = match futures::future::select(io, timeout).await {
            futures::future::Either::Left((done, _)) => done,
            futures::future::Either::Right(((), _)) => {
                // An error here means it already ended; the wait below reaps it either way.
                child.kill().ok();
                child.status().await?;
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "timed out; the git process was stopped",
                ));
            }
        };
        let status = child.status().await?;
        if status.success() {
            fed?;
        }
        Ok(Output {
            status,
            stdout: stdout?,
            stderr: stderr?,
        })
    }

    /// Runs the child and returns its standard output, raw; a spawn failure is
    /// [`GitError::Spawn`] and a non-zero exit [`GitError::Failed`] with the trimmed stderr.
    pub async fn run(&self) -> Result<Vec<u8>, GitError> {
        let output = self.output().await.map_err(|error| GitError::Spawn {
            args: self.shown(),
            message: error.to_string(),
        })?;
        if output.status.success() {
            Ok(output.stdout)
        } else {
            Err(GitError::Failed {
                args: self.shown(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            })
        }
    }

    /// [`GitCommand::run`]'s output as text, lossy and trimmed.
    pub async fn text(&self) -> Result<String, GitError> {
        let stdout = self.run().await?;
        Ok(String::from_utf8_lossy(&stdout).trim().to_string())
    }

    /// [`GitCommand::text`] split into lines.
    pub async fn lines(&self) -> Result<Vec<String>, GitError> {
        Ok(self.text().await?.lines().map(str::to_string).collect())
    }

    /// [`GitCommand::output`] on this thread, through [`run_blocking`]: never on the main thread.
    pub fn output_blocking(&self) -> io::Result<Output> {
        run_blocking(self.output())
    }

    /// [`GitCommand::run`] on this thread, through [`run_blocking`]: never on the main thread.
    pub fn run_blocking(&self) -> Result<Vec<u8>, GitError> {
        run_blocking(self.run())
    }
}

impl fmt::Debug for GitCommand {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let env = self
            .env
            .iter()
            .map(|change| match change {
                EnvChange::Set(name, _) => format!("set {}", name.to_string_lossy()),
                EnvChange::Secret(name, _) => format!("set secret {}", name.to_string_lossy()),
                EnvChange::Remove(name) => format!("remove {}", name.to_string_lossy()),
            })
            .collect::<Vec<_>>();
        formatter
            .debug_struct("GitCommand")
            .field("binary", &self.binary)
            .field("args", &self.args)
            .field("policy", &self.policy.name())
            .field("current_dir", &self.current_dir)
            .field("env", &env)
            .field("stdin", &self.stdin.as_ref().map(Vec::len))
            .field("kill_on_drop", &self.kill_on_drop)
            .finish()
    }
}

async fn read_all(pipe: Option<impl AsyncRead + Unpin>) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if let Some(mut pipe) = pipe {
        pipe.read_to_end(&mut bytes).await?;
    }
    Ok(bytes)
}
