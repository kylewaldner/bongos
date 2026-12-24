use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result};
use collections::HashMap;

use crate::shell::ShellKind;

/// Written before the environment JSON by `--printenv`.
const ENV_BEGIN_MARKER: &[u8] = b"\0BONGOS-ENV-BEGIN\0";
/// Written after the environment JSON by `--printenv`.
const ENV_END_MARKER: &[u8] = b"\0BONGOS-ENV-END\0";
/// How much of the shell's stderr is kept for a failure report.
const STDERR_TAIL_BYTES: usize = 2048;
/// How much of the environment fd's output is kept; more is read and dropped.
#[cfg(unix)]
const ENV_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
/// The most one pass over what is left in a pipe after the shell exits reads (a pipe buffer
/// holds at most 1 MiB unless raised), so a process still writing cannot keep the pass going.
#[cfg(unix)]
const DRAIN_PASS_BYTES: usize = 1024 * 1024;
/// How much `read_all` reads before it lets other futures run.
#[cfg(unix)]
const READ_YIELD_BYTES: usize = 64 * 1024;
/// How long `capture` waits for the login shell.
#[cfg(unix)]
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(30);

/// Why a capture of the login shell's environment gave no environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureFailure {
    /// No login shell was found.
    NoShell,
    /// The shell could not be started.
    NotRun { error: String },
    /// The shell ran but printed no environment. `status` is its exit code, or `None` when it
    /// ended without one (killed by a signal).
    ExitedWithoutEnvironment {
        status: Option<i32>,
        stderr_tail: String,
    },
    /// The shell printed output that is not an environment.
    Unreadable { detail: String },
    /// The shell did not finish within `after`.
    TimedOut { after: Duration },
}

impl CaptureFailure {
    /// The failure as the end of a sentence, such as "it exited with status 1".
    pub fn reason(&self) -> String {
        match self {
            Self::NoShell => "no login shell was found".to_string(),
            Self::NotRun { error } => format!("it could not be started: {error}"),
            Self::ExitedWithoutEnvironment {
                status: Some(status),
                ..
            } => format!("it exited with status {status}"),
            Self::ExitedWithoutEnvironment { status: None, .. } => {
                "it exited without a status".to_string()
            }
            Self::Unreadable { .. } => "its output could not be read".to_string(),
            Self::TimedOut { after } => {
                format!("it timed out after {} seconds", after.as_secs())
            }
        }
    }

    /// Extra detail for logs, beyond `reason`, if there is any.
    fn detail(&self) -> Option<String> {
        match self {
            Self::ExitedWithoutEnvironment { stderr_tail, .. } if !stderr_tail.is_empty() => {
                Some(format!("stderr: {stderr_tail:?}"))
            }
            Self::Unreadable { detail } => Some(detail.clone()),
            _ => None,
        }
    }

    fn into_anyhow(self, shell_path: &Path) -> anyhow::Error {
        match self.detail() {
            Some(detail) => anyhow::anyhow!(
                "capturing the environment of login shell {shell_path:?} failed: {}. {detail}",
                self.reason()
            ),
            None => anyhow::anyhow!(
                "capturing the environment of login shell {shell_path:?} failed: {}",
                self.reason()
            ),
        }
    }
}

impl std::fmt::Display for CaptureFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason())
    }
}

/// Print this process's environment as a marked JSON block, for `--printenv`.
pub fn print_env() {
    use std::io::Write as _;

    let env_vars: HashMap<String, String> = std::env::vars().collect();
    let json = serde_json::to_vec(&env_vars).unwrap_or_else(|err| {
        eprintln!("Error serializing environment variables: {}", err);
        std::process::exit(1);
    });
    let mut block = Vec::with_capacity(json.len() + ENV_BEGIN_MARKER.len() + ENV_END_MARKER.len());
    block.extend_from_slice(ENV_BEGIN_MARKER);
    block.extend_from_slice(&json);
    block.extend_from_slice(ENV_END_MARKER);
    let mut stdout = std::io::stdout().lock();
    if let Err(err) = stdout.write_all(&block).and_then(|()| stdout.flush()) {
        eprintln!("Error writing environment variables: {}", err);
        std::process::exit(1);
    }
}

/// Why no environment could be taken from the output of `--printenv`.
#[derive(Debug, PartialEq, Eq)]
enum MarkedEnvError {
    /// No complete marked block was found.
    Missing,
    /// A marked block was found but it is not a string map.
    Invalid(String),
}

/// Read the environment from the last complete marked block in `output`. Text outside the
/// markers is ignored.
fn parse_marked_env(output: &[u8]) -> Result<HashMap<String, String>, MarkedEnvError> {
    let end = find_last(output, ENV_END_MARKER).ok_or(MarkedEnvError::Missing)?;
    let begin = find_last(&output[..end], ENV_BEGIN_MARKER).ok_or(MarkedEnvError::Missing)?;
    let body = &output[begin + ENV_BEGIN_MARKER.len()..end];
    let env_map = serde_json::from_slice::<HashMap<String, String>>(body).map_err(|error| {
        MarkedEnvError::Invalid(format!(
            "the environment block is not a string map ({error}): {:?}",
            String::from_utf8_lossy(&body[..body.len().min(STDERR_TAIL_BYTES)])
        ))
    })?;
    if env_map.is_empty() {
        return Err(MarkedEnvError::Invalid(
            "the environment block is empty".to_string(),
        ));
    }
    Ok(env_map)
}

fn find_last(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .rposition(|window| window == needle)
}

/// Turn what the shell wrote into the capture's result.
///
/// The environment is taken before the exit status is checked: the user's shell rc files may
/// contain commands that fail (e.g. editor integrations that call posix_spawnp outside a real
/// PTY), causing a non-zero exit status even though `--printenv` ran successfully and produced
/// valid output on its separate fd.
fn capture_outcome(
    env_output: &[u8],
    status: std::process::ExitStatus,
    stderr: &[u8],
) -> Result<HashMap<String, String>, CaptureFailure> {
    match parse_marked_env(env_output) {
        Ok(env_map) => {
            if !status.success() {
                log::warn!(
                    "login shell exited with {status} but environment was captured successfully. stderr: {:?}",
                    String::from_utf8_lossy(stderr),
                );
            }
            Ok(env_map)
        }
        Err(MarkedEnvError::Missing) if !status.success() => {
            Err(CaptureFailure::ExitedWithoutEnvironment {
                status: status.code(),
                stderr_tail: stderr_tail(stderr),
            })
        }
        Err(MarkedEnvError::Missing) => Err(CaptureFailure::Unreadable {
            detail: format!(
                "the shell exited successfully but printed no environment block. stderr: {:?}",
                stderr_tail(stderr)
            ),
        }),
        Err(MarkedEnvError::Invalid(detail)) => Err(CaptureFailure::Unreadable { detail }),
    }
}

fn stderr_tail(stderr: &[u8]) -> String {
    let start = stderr.len().saturating_sub(STDERR_TAIL_BYTES);
    String::from_utf8_lossy(&stderr[start..]).into_owned()
}

/// The path of this executable, to run as `<path> --printenv` inside the login shell.
pub fn current_printenv_path() -> Result<PathBuf> {
    let mut path =
        std::env::current_exe().context("Failed to determine current bongos executable path.")?;
    if cfg!(target_os = "linux")
        && !path.is_file()
        && let Some(truncated) = path
            .clone()
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|n| n.strip_suffix(" (deleted)"))
    {
        // Might have been deleted during update; let's use the new binary if there is one.
        path.set_file_name(truncated);
    }
    Ok(path)
}

/// Capture all environment variables from the login shell in the given directory.
pub async fn capture(
    shell_path: impl AsRef<Path>,
    args: &[String],
    directory: impl AsRef<Path>,
) -> Result<collections::HashMap<String, String>> {
    #[cfg(windows)]
    return capture_windows(shell_path.as_ref(), args, directory.as_ref()).await;
    #[cfg(unix)]
    {
        let shell_path = shell_path.as_ref();
        let spec = CaptureSpec {
            shell: shell_path.to_path_buf(),
            args: args.to_vec(),
            directory: directory.as_ref().to_path_buf(),
            printenv: current_printenv_path()?,
        };
        // A real clock: the shell is a real process, and this crate has no gpui executor.
        #[allow(clippy::disallowed_methods)]
        let deadline = async {
            smol::Timer::after(CAPTURE_TIMEOUT).await;
        };
        capture_with(spec, deadline).await.map_err(|failure| {
            let failure = match failure {
                CaptureFailure::TimedOut { .. } => CaptureFailure::TimedOut {
                    after: CAPTURE_TIMEOUT,
                },
                failure => failure,
            };
            failure.into_anyhow(shell_path)
        })
    }
}

/// What `capture_with` runs: `shell` with `args`, a login and interactive flag, then a command
/// that changes to `directory` and runs `printenv --printenv`.
#[derive(Clone, Debug)]
pub struct CaptureSpec {
    pub shell: PathBuf,
    pub args: Vec<String>,
    pub directory: PathBuf,
    pub printenv: PathBuf,
}

/// Capture the login shell's environment as `spec` describes, giving up when `deadline`
/// completes first. On a timeout the shell's process group is killed and the shell reaped
/// before this returns. Dropping the future before it completes also kills the group.
#[cfg(unix)]
pub async fn capture_with(
    spec: CaptureSpec,
    deadline: impl Future<Output = ()>,
) -> Result<HashMap<String, String>, CaptureFailure> {
    capture_with_status(spec, deadline).await.0
}

/// Build the login shell command for `spec`, and the fd the environment is written to.
#[cfg(unix)]
fn login_shell_command(
    spec: &CaptureSpec,
) -> Result<(std::process::Command, std::os::fd::RawFd), CaptureFailure> {
    use std::os::unix::process::CommandExt;

    use crate::command::new_std_command;
    use crate::paths::PathExt as _;

    let shell_kind = ShellKind::new(&spec.shell, false);
    let quoted_printenv_path =
        spec.printenv
            .try_shell_safe(shell_kind)
            .map_err(|error| CaptureFailure::NotRun {
                error: format!("{error:#}"),
            })?;

    let mut command_string = String::new();
    let mut command = new_std_command(&spec.shell);
    command.args(&spec.args);
    // In some shells, file descriptors greater than 2 cannot be used in interactive mode,
    // so file descriptor 0 (stdin) is used instead. This impacts zsh, old bash; perhaps others.
    // See: https://github.com/zed-industries/zed/pull/32136#issuecomment-2999645482
    const FD_STDIN: std::os::fd::RawFd = 0;
    const FD_STDOUT: std::os::fd::RawFd = 1;
    const FD_STDERR: std::os::fd::RawFd = 2;

    let (fd_num, redir) = match shell_kind {
        ShellKind::Rc => (FD_STDIN, format!(">[1={}]", FD_STDIN)), // `[1=0]`
        ShellKind::Nushell | ShellKind::Tcsh => (FD_STDOUT, "".to_string()),
        // xonsh doesn't support redirecting to stdin, and control sequences are printed to
        // stdout on startup
        ShellKind::Xonsh => (FD_STDERR, "o>e".to_string()),
        ShellKind::PowerShell => (FD_STDIN, format!(">{}", FD_STDIN)),
        _ => (FD_STDIN, format!(">&{}", FD_STDIN)), // `>&0`
    };

    match shell_kind {
        ShellKind::Csh | ShellKind::Tcsh => {
            // For csh/tcsh, login shell requires passing `-` as 0th argument (instead of `-l`)
            command.arg0("-");
        }
        ShellKind::Fish => {
            // in fish, asdf, direnv attach to the `fish_prompt` event
            command_string.push_str("emit fish_prompt;");
            command.arg("-l");
        }
        _ => {
            command.arg("-l");
        }
    }

    match shell_kind {
        // Nushell does not allow non-interactive login shells.
        // Instead of doing "-l -i -c '<command>'"
        // use "-l -e '<command>; exit'" instead
        ShellKind::Nushell => command.arg("-e"),
        _ => command.args(["-i", "-c"]),
    };

    // Prefix with "./" if the path starts with "-" to prevent cd from interpreting it as a flag
    let dir_str = spec.directory.to_string_lossy();
    let dir_str = if dir_str.starts_with('-') {
        format!("./{dir_str}").into()
    } else {
        dir_str
    };
    let quoted_dir = shell_kind
        .try_quote(&dir_str)
        .ok_or_else(|| CaptureFailure::NotRun {
            error: "unexpected null in directory name".to_string(),
        })?;

    // cd into the directory, triggering directory specific side-effects (asdf, direnv, etc)
    command_string.push_str(&format!("cd {};", quoted_dir));
    if let Some(prefix) = shell_kind.command_prefix() {
        command_string.push(prefix);
    }
    command_string.push_str(&format!("{} --printenv {}", quoted_printenv_path, redir));

    if let ShellKind::Nushell = shell_kind {
        command_string.push_str("; exit");
    }

    command.arg(&command_string);

    super::set_pre_exec_to_start_new_session(&mut command);

    Ok((command, fd_num))
}

/// `capture_with`, also returning the shell's exit status once it has been reaped (`None` when
/// the shell never started).
#[cfg(unix)]
async fn capture_with_status(
    spec: CaptureSpec,
    deadline: impl Future<Output = ()>,
) -> (
    Result<HashMap<String, String>, CaptureFailure>,
    Option<std::process::ExitStatus>,
) {
    use command_fds::{CommandFdExt, FdMapping};
    use futures::future::{Either, select};
    use std::process::Stdio;

    let started = std::time::Instant::now();
    let (mut command, child_fd) = match login_shell_command(&spec) {
        Ok(command) => command,
        Err(failure) => return (Err(failure), None),
    };

    let not_run = |error: std::io::Error| CaptureFailure::NotRun {
        error: error.to_string(),
    };
    // `std::io::pipe` makes both ends close-on-exec; the child gets its own copy of the
    // write end at `child_fd`.
    let (reader, writer) = match std::io::pipe() {
        Ok(pipe) => pipe,
        Err(error) => return (Err(not_run(error)), None),
    };
    if let Err(error) = command.fd_mappings(vec![FdMapping {
        parent_fd: writer.into(),
        child_fd,
    }]) {
        return (
            Err(CaptureFailure::NotRun {
                error: error.to_string(),
            }),
            None,
        );
    }
    // `Async` makes the read end non-blocking, so dropping a read stops it even while a
    // process the shell left behind keeps the write end open.
    let mut env_reader =
        match smol::Async::new(std::fs::File::from(std::os::fd::OwnedFd::from(reader))) {
            Ok(reader) => reader,
            Err(error) => return (Err(not_run(error)), None),
        };

    // The temporary command, and with it this process's copy of the write end, is dropped at
    // the end of this statement.
    let spawned = smol::process::Command::from(command)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(error) => return (Err(not_run(error)), None),
    };
    // Declared after `child`, so it is dropped first: the group is killed before the dropped
    // child goes to smol's reaper, while the shell's pid cannot yet have been reused.
    let mut kill_group = KillGroupOnDrop {
        pgid: Some(child.id() as libc::pid_t),
    };
    let mut stderr = child.stderr.take();

    let mut env_output = Vec::new();
    let mut stderr_output = Vec::new();
    let finished = {
        let collect = std::pin::pin!(collect_until_exit(
            &mut child,
            &mut env_reader,
            stderr.as_mut(),
            &mut env_output,
            &mut stderr_output,
        ));
        let deadline = std::pin::pin!(deadline);
        match select(collect, deadline).await {
            Either::Left((status, _)) => Some(status),
            Either::Right(((), _)) => None,
        }
    };

    match finished {
        Some(Ok(status)) => {
            // The shell has been reaped, so its pid may already belong to another process.
            kill_group.disarm();
            (
                capture_outcome(&env_output, status, &stderr_output),
                Some(status),
            )
        }
        Some(Err(error)) => {
            let status = child.status().await.ok();
            kill_group.disarm();
            (
                Err(CaptureFailure::Unreadable {
                    detail: format!("waiting for the shell failed: {error}"),
                }),
                status,
            )
        }
        None => {
            // The shell is a session leader, so its process group id is its pid. Killing the
            // group also stops whatever it started that still runs, even when the shell itself
            // exited just as the deadline fired. The group is killed before anything here
            // reaps the shell (no `try_status` first), which keeps the window in which the pid
            // could be reused as small as this API allows.
            unsafe {
                libc::killpg(child.id() as libc::pid_t, libc::SIGKILL);
            }
            let status = child.status().await.ok();
            kill_group.disarm();
            (
                Err(CaptureFailure::TimedOut {
                    after: started.elapsed(),
                }),
                status,
            )
        }
    }
}

/// Kills the shell's process group when a capture is dropped before the shell was reaped (a
/// newer capture replaced it, or the app quit), so a shell hung in an rc file does not outlive
/// it. smol does not kill a dropped child; it only hands it to its reaper, which reaps the
/// killed shell.
#[cfg(unix)]
struct KillGroupOnDrop {
    pgid: Option<libc::pid_t>,
}

#[cfg(unix)]
impl KillGroupOnDrop {
    /// Called once the shell has been reaped, after which its pid may name another process.
    fn disarm(&mut self) {
        self.pgid = None;
    }
}

#[cfg(unix)]
impl Drop for KillGroupOnDrop {
    fn drop(&mut self) {
        if let Some(pgid) = self.pgid {
            // The shell is a session leader, so its process group id is its pid.
            unsafe {
                libc::killpg(pgid, libc::SIGKILL);
            }
        }
    }
}

/// Read the environment pipe and stderr until the shell exits (or both reach end of file and
/// the shell then exits), then take what is still buffered without waiting for more.
#[cfg(unix)]
async fn collect_until_exit(
    child: &mut smol::process::Child,
    env_reader: &mut smol::Async<std::fs::File>,
    mut stderr: Option<&mut smol::process::ChildStderr>,
    env_output: &mut Vec<u8>,
    stderr_output: &mut Vec<u8>,
) -> std::io::Result<std::process::ExitStatus> {
    use futures::future::{Either, join, select};

    let status = {
        let reading = std::pin::pin!(join(
            read_all(&mut *env_reader, env_output, Keep::Head(ENV_OUTPUT_BYTES)),
            async {
                if let Some(stderr) = stderr.as_deref_mut() {
                    read_all(stderr, stderr_output, Keep::Tail(STDERR_TAIL_BYTES)).await;
                }
            }
        ));
        let status = std::pin::pin!(child.status());
        match select(reading, status).await {
            Either::Left((_, status)) => status.await?,
            Either::Right((status, _)) => status?,
        }
    };
    // Everything the shell wrote before it exited is in the pipes now.
    drain_ready(env_reader, env_output, Keep::Head(ENV_OUTPUT_BYTES));
    if let Some(stderr) = stderr {
        drain_ready(stderr, stderr_output, Keep::Tail(STDERR_TAIL_BYTES));
    }
    Ok(status)
}

/// Which bytes of a stream to keep.
#[cfg(unix)]
#[derive(Clone, Copy)]
enum Keep {
    /// The first `n` bytes; the rest is read and dropped.
    Head(usize),
    /// The last `n` bytes.
    Tail(usize),
}

/// Read `reader` to end of file into `output`, keeping the bytes `keep` says.
/// Cancel-safe: whatever was read before a drop is in `output`.
///
/// A read of a pipe that always has data never returns `Pending`, so this yields every
/// `READ_YIELD_BYTES`; otherwise a process that writes without end would keep whatever
/// polls this (the shell's exit status, the deadline) from ever being polled.
#[cfg(unix)]
async fn read_all(mut reader: impl futures::AsyncRead + Unpin, output: &mut Vec<u8>, keep: Keep) {
    use futures::AsyncReadExt as _;

    let mut chunk = [0u8; 8192];
    let mut since_yield = 0;
    loop {
        if since_yield >= READ_YIELD_BYTES {
            since_yield = 0;
            futures_lite::future::yield_now().await;
        }
        match reader.read(&mut chunk).await {
            Ok(0) => return,
            Ok(read) => {
                since_yield += read;
                append_bounded(output, &chunk[..read], keep);
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// Read what `reader` has ready now, without waiting, and at most `DRAIN_PASS_BYTES`, so a
/// process the shell left behind that keeps writing cannot keep this loop going.
#[cfg(unix)]
fn drain_ready(mut reader: impl futures::AsyncRead + Unpin, output: &mut Vec<u8>, keep: Keep) {
    use futures::{AsyncReadExt as _, FutureExt as _};

    let mut chunk = [0u8; 8192];
    let mut drained = 0;
    while drained < DRAIN_PASS_BYTES {
        match reader.read(&mut chunk).now_or_never() {
            Some(Ok(0)) | None => return,
            Some(Ok(read)) => {
                drained += read;
                append_bounded(output, &chunk[..read], keep);
            }
            Some(Err(error)) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Some(Err(_)) => return,
        }
    }
}

#[cfg(unix)]
fn append_bounded(output: &mut Vec<u8>, bytes: &[u8], keep: Keep) {
    match keep {
        Keep::Head(limit) => {
            let room = limit.saturating_sub(output.len());
            output.extend_from_slice(&bytes[..bytes.len().min(room)]);
        }
        Keep::Tail(limit) => {
            output.extend_from_slice(bytes);
            if output.len() > limit {
                output.drain(..output.len() - limit);
            }
        }
    }
}

#[cfg(windows)]
async fn capture_windows(
    shell_path: &Path,
    args: &[String],
    directory: &Path,
) -> Result<collections::HashMap<String, String>> {
    use std::process::Stdio;

    let zed_path = current_printenv_path()?;

    let shell_kind = ShellKind::new(shell_path, true);
    // Prefix with "./" if the path starts with "-" to prevent cd from interpreting it as a flag
    let directory_string = directory.display().to_string();
    let directory_string = if directory_string.starts_with('-') {
        format!("./{directory_string}")
    } else {
        directory_string
    };
    let zed_path_string = zed_path.display().to_string();
    let quote_for_shell = |value: &str| {
        shell_kind
            .try_quote(value)
            .map(|quoted| quoted.into_owned())
            .context("unexpected null in directory name")
    };
    let mut cmd = crate::command::new_command(shell_path);
    cmd.args(args);
    let quoted_directory = quote_for_shell(&directory_string)?;
    let quoted_zed_path = quote_for_shell(&zed_path_string)?;
    let cmd = match shell_kind {
        ShellKind::Csh
        | ShellKind::Tcsh
        | ShellKind::Rc
        | ShellKind::Fish
        | ShellKind::Xonsh
        | ShellKind::Posix => cmd.args([
            "-l",
            "-i",
            "-c",
            &format!("cd {}; {} --printenv", quoted_directory, quoted_zed_path),
        ]),
        ShellKind::PowerShell | ShellKind::Pwsh => cmd.args([
            "-NonInteractive",
            "-NoProfile",
            "-Command",
            &format!(
                "Set-Location {}; & {} --printenv",
                quoted_directory, quoted_zed_path
            ),
        ]),
        ShellKind::Elvish => cmd.args([
            "-c",
            &format!("cd {}; {} --printenv", quoted_directory, quoted_zed_path),
        ]),
        ShellKind::Nushell => {
            let zed_command = shell_kind
                .prepend_command_prefix(&quoted_zed_path)
                .into_owned();
            cmd.args([
                "-c",
                &format!("cd {}; {} --printenv", quoted_directory, zed_command),
            ])
        }
        ShellKind::Cmd => {
            let dir = directory_string.trim_end_matches('\\');
            cmd.args(["/d", "/c", "cd", dir, "&&", &zed_path_string, "--printenv"])
        }
    }
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let output = cmd
        .output()
        .await
        .with_context(|| format!("command {cmd:?}"))?;

    capture_outcome(&output.stdout, output.status, &output.stderr)
        .map_err(|failure| failure.into_anyhow(shell_path))
}

#[cfg(test)]
#[path = "shell_env_tests.rs"]
mod tests;
