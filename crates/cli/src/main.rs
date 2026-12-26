#![allow(
    clippy::disallowed_methods,
    reason = "We are not in an async environment, so std::process::Command is fine"
)]
#![cfg_attr(
    any(target_os = "linux", target_os = "freebsd", target_os = "windows"),
    allow(dead_code)
)]

mod completions;

use crate::completions::Shell;

use anyhow::{Context as _, Result};
use clap::{CommandFactory, Parser};
use cli::{CliRequest, CliResponse, IpcHandshake, ipc::IpcOneShotServer};
use parking_lot::Mutex;
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::{OsStr, OsString},
    fs, io,
    path::{Path, PathBuf},
    process::ExitStatus,
    sync::Arc,
    thread::{self, JoinHandle},
};
use tempfile::{NamedTempFile, TempDir};
use util::paths::PathWithPosition;
use walkdir::WalkDir;

use std::io::IsTerminal;

const URL_PREFIX: [&'static str; 5] = ["bongos://", "http://", "https://", "file://", "ssh://"];

fn is_url(arg: &str) -> bool {
    URL_PREFIX.iter().any(|&prefix| arg.starts_with(prefix))
}

struct Detect;

trait InstalledApp {
    fn version_string(&self) -> String;
    /// Hands `ipc_url` to the running instance, or starts the app; `attach` starts it attachable.
    fn launch(
        &self,
        ipc_url: String,
        user_data_dir: Option<&str>,
        attach: bool,
    ) -> anyhow::Result<()>;
    /// Hands `ipc_url` to the running instance and never starts the app. Only platforms with an
    /// instance socket (Unix) have this.
    fn connect(&self, ipc_url: String, user_data_dir: Option<&str>) -> anyhow::Result<()> {
        _ = (ipc_url, user_data_dir);
        anyhow::bail!("this command is not available on this platform yet")
    }
    fn run_foreground(
        &self,
        ipc_url: String,
        user_data_dir: Option<&str>,
        attach: bool,
    ) -> io::Result<ExitStatus>;
    fn path(&self) -> PathBuf;
}

const AGENT_ATTACH_FLAG: &str = "--agent-attach";

/// The editor's arguments for a start from this launcher, in every path: the handshake URL, the
/// data directory when one is set, and `--agent-attach` when the app is started attachable.
fn editor_args(url: &str, user_data_dir: Option<&str>, attach: bool) -> Vec<OsString> {
    let mut args = vec![OsString::from(url)];
    if let Some(dir) = user_data_dir {
        args.push(OsString::from("--user-data-dir"));
        args.push(OsString::from(dir));
    }
    if attach {
        args.push(OsString::from(AGENT_ATTACH_FLAG));
    }
    args
}

/// The whole argument list of the editor at `editor` started in the background (the program
/// first, as `execvp` takes it).
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn exec_args(editor: &Path, url: &str, user_data_dir: Option<&str>, attach: bool) -> Vec<OsString> {
    std::iter::once(editor.as_os_str().to_owned())
        .chain(editor_args(url, user_data_dir, attach))
        .collect()
}

/// The command that starts the editor at `editor` attachable, detached from this launcher: in its
/// own process group, with no stdin or stdout. LaunchServices passes no arguments to an app it
/// starts, so the attachable start runs the bundle's binary directly.
fn attach_spawn_command(
    editor: &Path,
    url: &str,
    user_data_dir: Option<&str>,
) -> std::process::Command {
    let mut command = std::process::Command::new(editor);
    command
        .env(cli::FORCE_CLI_MODE_ENV_VAR_NAME, "")
        .args(editor_args(url, user_data_dir, true))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    command
}

/// Spawns `command` (the editor at `editor`) and leaves it running; a failure names the path.
fn spawn_detached(mut command: std::process::Command, editor: &Path) -> Result<()> {
    command
        .spawn()
        .with_context(|| format!("cannot start {}", editor.display()))?;
    Ok(())
}

/// The command line `--attach-bridge` runs: the editor's own bridge, with this launch's data
/// directory when one is set.
fn attach_bridge_args(editor: &Path, user_data_dir: Option<&str>) -> Vec<OsString> {
    let mut args = vec![
        editor.as_os_str().to_owned(),
        OsString::from("--attach-bridge"),
    ];
    if let Some(dir) = user_data_dir {
        args.push(OsString::from("--user-data-dir"));
        args.push(OsString::from(dir));
    }
    args
}

/// Replaces this process with the editor's attach bridge, its stdio inherited. Returns only when
/// the exec fails.
#[cfg(unix)]
fn exec_attach_bridge(editor: &Path, user_data_dir: Option<&str>) -> anyhow::Error {
    use std::os::unix::process::CommandExt as _;
    let args = attach_bridge_args(editor, user_data_dir);
    let error = std::process::Command::new(editor)
        .args(args.iter().skip(1))
        .exec();
    anyhow::anyhow!("cannot run {}: {error}", editor.display())
}

/// Reads the attach variable and removes it from the launcher's environment, so no child (the
/// editor this starts included) inherits it. Nothing on Windows.
#[cfg(unix)]
fn take_attach_env() -> Option<OsString> {
    let value = env::var_os(bongos_attach_model::ATTACH_ENV);
    // No thread is started yet.
    unsafe { env::remove_var(bongos_attach_model::ATTACH_ENV) };
    value
}

#[cfg(not(unix))]
fn take_attach_env() -> Option<OsString> {
    None
}

/// Whether a launch with `attach` must refuse the instance running at `location` rather than
/// hand it anything: one is running and its pid has no live attach socket in the directories of
/// `inputs`. Nothing running (or no location) starts the app attachable.
#[cfg(unix)]
fn attach_refused(
    attach: bool,
    location: Option<&bongos_server_model::InstanceLocation>,
    inputs: &bongos_attach_model::SocketDirInputs,
) -> bool {
    use bongos_attach_model::{RunningInstance, running_instance};
    let Some(location) = location.filter(|_| attach) else {
        return false;
    };
    matches!(
        bongos_server_model::probe(location),
        Ok(bongos_server_model::Presence::Running)
    ) && running_instance(bongos_server_model::holder_pid(location), inputs)
        == RunningInstance::Refuse
}

#[derive(Parser, Debug)]
#[command(
    name = "bongos",
    disable_version_flag = true,
    before_help = "The bongos CLI binary.
This CLI is a separate binary that invokes the bongos editor.

Examples:
    `bongos`
          Simply opens bongos
    `bongos --foreground`
          Runs in foreground (shows all logs)
    `bongos path-to-your-project`
          Open your project in bongos
    `bongos -n path-to-file `
          Open file/folder in a new window",
    after_help = "To read from stdin, append '-', e.g. 'ps axf | bongos -'"
)]
struct Args {
    /// Wait for all of the given paths to be opened/closed before exiting.
    ///
    /// When opening a directory, waits until the created window is closed.
    #[arg(short, long)]
    wait: bool,
    /// Open in a new window of the running bongos session
    #[arg(short = 'n', long = "new-window", alias = "new")]
    new_window: bool,
    /// Add files to the currently open workspace
    #[arg(short, long, hide = true, overrides_with_all = ["reuse", "existing", "classic"])]
    add: bool,
    /// Reuse an existing window, replacing its workspace
    #[arg(short, long, overrides_with_all = ["add", "existing", "classic"], hide = true)]
    reuse: bool,
    /// Open in existing bongos window
    #[arg(short = 'e', long = "existing", hide = true, overrides_with_all = ["add", "reuse", "classic"])]
    existing: bool,
    /// Use the classic open behavior: new window for directories, reuse for files
    #[arg(long, hide = true, overrides_with_all = ["add", "reuse", "existing"])]
    classic: bool,
    /// Start bongos with no window and keep it running, or do nothing if it already runs
    #[arg(long, conflicts_with_all = ["status", "quit"])]
    daemon: bool,
    /// Print the running bongos's process id and window count, and exit 1 if none runs
    #[arg(long, conflicts_with_all = ["daemon", "quit"])]
    status: bool,
    /// Ask the running bongos to quit
    #[arg(long, conflicts_with_all = ["daemon", "status"])]
    quit: bool,
    /// With `--quit`, quit without asking about unsaved work or running tasks; unsaved changes
    /// stay in recovery files
    #[arg(long, requires = "quit")]
    force: bool,
    /// Sets a custom directory for all user data (e.g., database, extensions, logs).
    /// This overrides the default platform-specific data directory location:
    #[cfg_attr(target_os = "macos", doc = "`~/Library/Application Support/bongos`.")]
    #[cfg_attr(target_os = "windows", doc = "`%LOCALAPPDATA%\\bongos`.")]
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "macos")),
        doc = "`$XDG_DATA_HOME/bongos`."
    )]
    #[arg(long, value_name = "DIR", value_hint = clap::ValueHint::DirPath)]
    user_data_dir: Option<String>,
    /// The paths to open in bongos (space-separated).
    ///
    /// Use `path:line:column` syntax to open a file at the given line and column.
    #[arg(trailing_var_arg = true, value_hint = clap::ValueHint::AnyPath)]
    paths_with_position: Vec<String>,
    /// Print the bongos version and the Zed release it was forked from.
    #[arg(short, long)]
    version: bool,
    /// Run bongos in the foreground (useful for debugging)
    #[arg(long)]
    foreground: bool,
    /// Custom path to the bongos app bundle or the editor binary
    #[arg(long)]
    editor: Option<PathBuf>,
    /// Not supported in the bongos CLI, only supported on the editor binary
    /// Will attempt to give the correct command to run
    #[arg(long)]
    system_specs: bool,
    /// Pairs of file paths to diff. Can be specified multiple times.
    /// When directories are provided, recurses into them and shows all changed files in a single multi-diff view.
    #[arg(long, action = clap::ArgAction::Append, num_args = 2, value_names = ["OLD_PATH", "NEW_PATH"], value_hint = clap::ValueHint::AnyPath)]
    diff: Vec<String>,
    /// Generate shell completions for bongos
    #[arg(long, value_names = ["SHELL"])]
    completions: Option<Shell>,
    /// Uninstall bongos from user system
    #[cfg(all(
        any(target_os = "linux", target_os = "macos"),
        not(feature = "no-bundled-uninstall")
    ))]
    #[arg(long)]
    uninstall: bool,

    /// Used for SSH/Git password authentication, to remove the need for netcat as a dependency,
    /// by having bongos act like netcat communicating over a Unix socket.
    #[arg(long, hide = true)]
    askpass: Option<String>,

    /// Start an app an agent can attach to. Everything on screen, including secrets, reaches the
    /// agent and through it the model provider.
    #[cfg(unix)]
    #[arg(long, hide = true)]
    agent_attach: bool,

    /// Relays an agent's attach stdio to the IDE; an app that is not attachable says so and exits.
    #[cfg(unix)]
    #[arg(long, hide = true)]
    attach_bridge: bool,
}

impl Args {
    /// The request of `--status`, `--daemon` or `--quit`, which carry no paths. `None` for a plain
    /// open. `interactive` is whether a person can answer the instance's questions.
    fn control_request(&self, interactive: bool) -> Option<CliRequest> {
        if self.status {
            Some(CliRequest::Status)
        } else if self.daemon {
            Some(CliRequest::Daemon)
        } else if self.quit {
            Some(CliRequest::Quit {
                force: self.force,
                interactive,
            })
        } else {
            None
        }
    }

    fn open_behavior(&self) -> cli::OpenBehavior {
        if self.add {
            cli::OpenBehavior::Add
        } else if self.existing {
            cli::OpenBehavior::ExistingWindow
        } else if self.classic {
            cli::OpenBehavior::Classic
        } else if self.reuse {
            cli::OpenBehavior::Reuse
        } else {
            cli::OpenBehavior::Default
        }
    }
}

/// What to do about a control request before talking to the instance.
#[derive(Debug, PartialEq)]
enum Preflight {
    /// Send the request (starting the app first when the request may).
    Proceed,
    /// Print `message` (when there is one) and exit with `status`, starting nothing.
    Exit {
        status: i32,
        message: Option<&'static str>,
    },
}

const NOT_RUNNING: &str = "bongos is not running";

/// Decides from whether an instance runs. `--status` and `--quit` never start the app, so with
/// none running they are answered here; `--daemon` with one running has nothing to do.
#[cfg(unix)]
fn preflight(
    request: &CliRequest,
    location: &bongos_server_model::InstanceLocation,
) -> Result<Preflight> {
    let presence = bongos_server_model::probe(location).with_context(|| {
        format!(
            "looking for a running bongos at {}",
            location.lock.display()
        )
    })?;
    Ok(match (request, presence) {
        (CliRequest::Status | CliRequest::Quit { .. }, bongos_server_model::Presence::Absent) => {
            Preflight::Exit {
                status: 1,
                message: Some(NOT_RUNNING),
            }
        }
        (CliRequest::Daemon, bongos_server_model::Presence::Running) => Preflight::Exit {
            status: 0,
            message: None,
        },
        _ => Preflight::Proceed,
    })
}

/// Whether the request is sent to a running instance only: starting the app for it would answer
/// nothing.
fn needs_running_instance(request: &CliRequest) -> bool {
    matches!(request, CliRequest::Status | CliRequest::Quit { .. })
}

/// Where the instance of this launch lives, found by the rules the app claims it with.
#[cfg(unix)]
fn instance_location(
    user_data_dir: Option<&str>,
) -> Result<bongos_server_model::InstanceLocation, String> {
    bongos_server_model::InstanceLocation::resolve(&bongos_server_model::LocationInputs::from_env(
        user_data_dir.map(PathBuf::from),
    ))
}

fn status_line(pid: u32, windows: usize) -> String {
    let noun = if windows == 1 { "window" } else { "windows" };
    format!("bongos is running (pid {pid}, {windows} {noun})")
}

/// What quitting would lose, as the client prints it.
fn quit_blockers_text(summary: &bongos_server_model::QuitSummary) -> String {
    format!(
        "bongos has work that quitting would lose: {}",
        summary.text()
    )
}

/// The choices of the terminal's quit question, in the order shown; the first is the default.
const QUIT_CHOICES: [(&str, bongos_server_model::QuitChoice); 3] = [
    ("Cancel", bongos_server_model::QuitChoice::Cancel),
    (
        "Save all and quit",
        bongos_server_model::QuitChoice::SaveAll,
    ),
    (
        "Quit discarding unsaved changes",
        bongos_server_model::QuitChoice::Discard,
    ),
];

/// The answer to the list: asked in an interactive terminal (cancel by default, and when the
/// question fails), `None` when no one can be asked, so the client only prints the list and the
/// instance answers with exit code 1.
fn quit_answer(
    interactive: bool,
    ask: impl FnOnce() -> Option<usize>,
) -> Option<bongos_server_model::QuitChoice> {
    if !interactive {
        return None;
    }
    let choice = ask()
        .and_then(|index| QUIT_CHOICES.get(index))
        .map_or(bongos_server_model::QuitChoice::Cancel, |(_, choice)| {
            *choice
        });
    Some(choice)
}

/// Asks in the terminal what to do with the list; `None` when the question fails.
fn ask_quit_choice() -> Option<usize> {
    dialoguer::Select::new()
        .with_prompt("Quit bongos?")
        .items(&QUIT_CHOICES.map(|(label, _)| label))
        .default(0)
        .interact()
        .ok()
}

/// Parses a path containing a position (e.g. `path:line:column`)
/// and returns its canonicalized string representation.
///
/// If a part of path doesn't exist, it will canonicalize the
/// existing part and append the non-existing part.
///
/// This method must return an absolute path, as many zed
/// crates assume absolute paths.
fn parse_path_with_position(argument_str: &str) -> anyhow::Result<String> {
    match Path::new(argument_str).canonicalize() {
        Ok(existing_path) => Ok(PathWithPosition::from_path(existing_path)),
        Err(_) => PathWithPosition::parse_str(argument_str).map_path(|mut path| {
            let curdir = env::current_dir().context("retrieving current directory")?;
            let mut children = Vec::new();
            let root;
            loop {
                // canonicalize handles './', and '/'.
                if let Ok(canonicalized) = fs::canonicalize(&path) {
                    root = canonicalized;
                    break;
                }
                // The comparison to `curdir` is just a shortcut
                // since we know it is canonical. The other one
                // is if `argument_str` is a string that starts
                // with a name (e.g. "foo/bar").
                if path == curdir || path == Path::new("") {
                    root = curdir;
                    break;
                }
                children.push(
                    path.file_name()
                        .with_context(|| format!("parsing as path with position {argument_str}"))?
                        .to_owned(),
                );
                if !path.pop() {
                    unreachable!("parsing as path with position {argument_str}");
                }
            }
            Ok(children.iter().rev().fold(root, |mut path, child| {
                path.push(child);
                path
            }))
        }),
    }
    .map(|path_with_pos| path_with_pos.to_string(&|path| path.to_string_lossy().into_owned()))
}

fn expand_directory_diff_pairs(
    diff_pairs: Vec<[String; 2]>,
) -> anyhow::Result<(Vec<[String; 2]>, Vec<TempDir>)> {
    let mut expanded = Vec::new();
    let mut temp_dirs = Vec::new();

    for pair in diff_pairs {
        let left = PathBuf::from(&pair[0]);
        let right = PathBuf::from(&pair[1]);

        if left.is_dir() && right.is_dir() {
            let (mut pairs, temp_dir) = expand_directory_pair(&left, &right)?;
            expanded.append(&mut pairs);
            if let Some(temp_dir) = temp_dir {
                temp_dirs.push(temp_dir);
            }
        } else {
            expanded.push(pair);
        }
    }

    Ok((expanded, temp_dirs))
}

fn expand_directory_pair(
    left: &Path,
    right: &Path,
) -> anyhow::Result<(Vec<[String; 2]>, Option<TempDir>)> {
    let left_files = collect_files(left)?;
    let right_files = collect_files(right)?;

    let mut rel_paths = BTreeSet::new();
    rel_paths.extend(left_files.keys().cloned());
    rel_paths.extend(right_files.keys().cloned());

    let mut temp_dir = TempDir::new()?;
    let mut temp_dir_used = false;
    let mut pairs = Vec::new();

    for rel in rel_paths {
        match (left_files.get(&rel), right_files.get(&rel)) {
            (Some(left_path), Some(right_path)) => {
                pairs.push([
                    left_path.to_string_lossy().into_owned(),
                    right_path.to_string_lossy().into_owned(),
                ]);
            }
            (Some(left_path), None) => {
                let stub = create_empty_stub(&mut temp_dir, &rel)?;
                temp_dir_used = true;
                pairs.push([
                    left_path.to_string_lossy().into_owned(),
                    stub.to_string_lossy().into_owned(),
                ]);
            }
            (None, Some(right_path)) => {
                let stub = create_empty_stub(&mut temp_dir, &rel)?;
                temp_dir_used = true;
                pairs.push([
                    stub.to_string_lossy().into_owned(),
                    right_path.to_string_lossy().into_owned(),
                ]);
            }
            (None, None) => {}
        }
    }

    let temp_dir = if temp_dir_used { Some(temp_dir) } else { None };
    Ok((pairs, temp_dir))
}

fn collect_files(root: &Path) -> anyhow::Result<BTreeMap<PathBuf, PathBuf>> {
    let mut files = BTreeMap::new();

    for entry in WalkDir::new(root) {
        let entry = entry?;
        if entry.file_type().is_file() {
            let rel = entry
                .path()
                .strip_prefix(root)
                .context("stripping directory prefix")?
                .to_path_buf();
            files.insert(rel, entry.into_path());
        }
    }

    Ok(files)
}

fn create_empty_stub(temp_dir: &mut TempDir, rel: &Path) -> anyhow::Result<PathBuf> {
    let stub_path = temp_dir.path().join(rel);
    if let Some(parent) = stub_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::File::create(&stub_path)?;
    Ok(stub_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use util::path;
    use util::paths::SanitizedPath;
    use util::test::TempTree;

    macro_rules! assert_path_eq {
        ($left:expr, $right:expr) => {
            assert_eq!(
                SanitizedPath::new(Path::new(&$left)),
                SanitizedPath::new(Path::new(&$right))
            )
        };
    }

    fn cwd() -> PathBuf {
        env::current_dir().unwrap()
    }

    static CWD_LOCK: Mutex<()> = Mutex::new(());

    fn with_cwd<T>(path: &Path, f: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
        let _lock = CWD_LOCK.lock();
        let old_cwd = cwd();
        env::set_current_dir(path)?;
        let result = f();
        env::set_current_dir(old_cwd)?;
        result
    }

    #[test]
    fn test_ssh_argument_is_a_url_not_a_path() {
        assert!(is_url("ssh://me@host/tmp"));
        assert!(is_url("file:///tmp/a"));
        assert!(!is_url("ssh:/me@host/tmp"));
        assert!(!is_url("some/path"));
    }

    #[test]
    fn test_removed_remote_flags_are_rejected() {
        for flag in ["--dev-server-token", "--wsl", "--dev-container"] {
            let result = Args::try_parse_from(["bongos", flag, "value"]);
            let error = result.expect_err(flag);
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::UnknownArgument,
                "{flag} must be an unknown flag"
            );
        }
        assert!(Args::try_parse_from(["bongos", "some/path"]).is_ok());
    }

    #[test]
    fn test_parse_non_existing_path() {
        // Absolute path
        let result = parse_path_with_position(path!("/non/existing/path.txt")).unwrap();
        assert_path_eq!(result, path!("/non/existing/path.txt"));

        // Absolute path in cwd
        let path = cwd().join(path!("non/existing/path.txt"));
        let expected = path.to_string_lossy().to_string();
        let result = parse_path_with_position(&expected).unwrap();
        assert_path_eq!(result, expected);

        // Relative path
        let result = parse_path_with_position(path!("non/existing/path.txt")).unwrap();
        assert_path_eq!(result, expected)
    }

    #[test]
    fn test_parse_existing_path() {
        let temp_tree = TempTree::new(json!({
            "file.txt": "",
        }));
        let file_path = temp_tree.path().join("file.txt");
        let expected = file_path.to_string_lossy().to_string();

        // Absolute path
        let result = parse_path_with_position(file_path.to_str().unwrap()).unwrap();
        assert_path_eq!(result, expected);

        // Relative path
        let result = with_cwd(temp_tree.path(), || parse_path_with_position("file.txt")).unwrap();
        assert_path_eq!(result, expected);
    }

    // NOTE:
    // While POSIX symbolic links are somewhat supported on Windows, they are an opt in by the user, and thus
    // we assume that they are not supported out of the box.
    #[cfg(not(windows))]
    #[test]
    fn test_parse_symlink_file() {
        let temp_tree = TempTree::new(json!({
            "target.txt": "",
        }));
        let target_path = temp_tree.path().join("target.txt");
        let symlink_path = temp_tree.path().join("symlink.txt");
        std::os::unix::fs::symlink(&target_path, &symlink_path).unwrap();

        // Absolute path
        let result = parse_path_with_position(symlink_path.to_str().unwrap()).unwrap();
        assert_eq!(result, target_path.to_string_lossy());

        // Relative path
        let result =
            with_cwd(temp_tree.path(), || parse_path_with_position("symlink.txt")).unwrap();
        assert_eq!(result, target_path.to_string_lossy());
    }

    #[cfg(not(windows))]
    #[test]
    fn test_parse_symlink_dir() {
        let temp_tree = TempTree::new(json!({
            "some": {
                "dir": { // symlink target
                    "ec": {
                        "tory": {
                            "file.txt": "",
        }}}}}));

        let target_file_path = temp_tree.path().join("some/dir/ec/tory/file.txt");
        let expected = target_file_path.to_string_lossy();

        let dir_path = temp_tree.path().join("some/dir");
        let symlink_path = temp_tree.path().join("symlink");
        std::os::unix::fs::symlink(&dir_path, &symlink_path).unwrap();

        // Absolute path
        let result =
            parse_path_with_position(symlink_path.join("ec/tory/file.txt").to_str().unwrap())
                .unwrap();
        assert_eq!(result, expected);

        // Relative path
        let result = with_cwd(temp_tree.path(), || {
            parse_path_with_position("symlink/ec/tory/file.txt")
        })
        .unwrap();
        assert_eq!(result, expected);
    }

    fn parse(words: &[&str]) -> Args {
        Args::try_parse_from(std::iter::once("bongos").chain(words.iter().copied())).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn status_asks_for_status_and_never_launches_when_absent() {
        let args = parse(&["--status"]);
        let request = args.control_request(false).unwrap();
        assert_eq!(request, CliRequest::Status);
        assert!(needs_running_instance(&request));

        // No lock file at the location: nothing is running.
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("run");
        let location = bongos_server_model::InstanceLocation {
            socket: dir.join("bongos-test.sock"),
            lock: dir.join("bongos-test.lock"),
            dir,
            data_dir: None,
        };
        assert_eq!(
            bongos_server_model::probe(&location).unwrap(),
            bongos_server_model::Presence::Absent
        );
        assert_eq!(
            preflight(&request, &location).unwrap(),
            Preflight::Exit {
                status: 1,
                message: Some("bongos is not running"),
            }
        );
        assert!(
            !location.dir.exists(),
            "status must not create the run directory"
        );
    }

    #[test]
    fn daemon_sends_daemon() {
        let args = parse(&["--daemon"]);
        assert_eq!(args.control_request(false), Some(CliRequest::Daemon));
        assert!(!needs_running_instance(&CliRequest::Daemon));
        assert_eq!(parse(&[]).control_request(false), None);
    }

    #[test]
    fn short_n_and_new_window_parse_alike() {
        let short = parse(&["-n", "some/file.rs"]);
        let long = parse(&["--new-window", "some/file.rs"]);
        assert!(short.new_window);
        assert!(long.new_window);
        assert_eq!(short.paths_with_position, long.paths_with_position);
        assert_eq!(short.open_behavior(), long.open_behavior());
        assert!(!parse(&["some/file.rs"]).new_window);
    }

    #[test]
    fn quit_force_carries_both_flags() {
        let forced = parse(&["--quit", "--force"]);
        assert_eq!(
            forced.control_request(true),
            Some(CliRequest::Quit {
                force: true,
                interactive: true,
            })
        );
        assert_eq!(
            parse(&["--quit"]).control_request(false),
            Some(CliRequest::Quit {
                force: false,
                interactive: false,
            })
        );
        assert!(Args::try_parse_from(["bongos", "--force"]).is_err());
    }

    #[test]
    fn quit_list_is_asked_only_in_an_interactive_terminal_and_cancels_by_default() {
        use bongos_server_model::{QuitChoice, QuitSummary};
        let summary = QuitSummary {
            unsaved: vec!["a.txt".into()],
            ..QuitSummary::default()
        };
        assert!(quit_blockers_text(&summary).contains("Unsaved: a.txt"));
        // Without a person to ask nothing is answered: the instance replies with exit code 1.
        assert_eq!(
            quit_answer(false, || panic!("a non-interactive client never asks")),
            None
        );
        assert_eq!(quit_answer(true, || Some(0)), Some(QuitChoice::Cancel));
        assert_eq!(quit_answer(true, || None), Some(QuitChoice::Cancel));
        assert_eq!(quit_answer(true, || Some(1)), Some(QuitChoice::SaveAll));
        assert_eq!(quit_answer(true, || Some(2)), Some(QuitChoice::Discard));
    }

    #[test]
    fn editor_args_put_url_then_data_dir_then_attach() {
        assert_eq!(
            editor_args("bongos-cli://x", None, false),
            ["bongos-cli://x"]
        );
        assert_eq!(
            editor_args("bongos-cli://x", Some("/data"), true),
            [
                "bongos-cli://x",
                "--user-data-dir",
                "/data",
                "--agent-attach"
            ]
        );
        assert_eq!(
            editor_args("bongos-cli://x", Some("/data"), false),
            ["bongos-cli://x", "--user-data-dir", "/data"]
        );
    }

    #[test]
    fn background_exec_list_carries_the_url_and_agent_attach() {
        let editor = Path::new("/opt/bongos/libexec/bongos-editor");
        assert_eq!(
            exec_args(editor, "bongos-cli://x", None, true),
            [
                "/opt/bongos/libexec/bongos-editor",
                "bongos-cli://x",
                "--agent-attach"
            ]
        );
        assert_eq!(
            exec_args(editor, "bongos-cli://x", None, false),
            ["/opt/bongos/libexec/bongos-editor", "bongos-cli://x"]
        );
    }

    #[test]
    fn attachable_bundle_start_runs_the_bundle_binary_with_agent_attach() {
        let editor = Path::new("/Applications/bongos.app/Contents/MacOS/bongos");
        let command = attach_spawn_command(editor, "bongos-cli://x", Some("/data"));
        assert_eq!(command.get_program(), editor.as_os_str());
        let args: Vec<&OsStr> = command.get_args().collect();
        assert_eq!(
            args,
            [
                "bongos-cli://x",
                "--user-data-dir",
                "/data",
                "--agent-attach"
            ]
        );
        assert!(
            command
                .get_envs()
                .any(|(key, value)| key == cli::FORCE_CLI_MODE_ENV_VAR_NAME && value.is_some())
        );
    }

    #[test]
    fn failed_attachable_start_names_the_path() {
        let root = tempfile::tempdir().unwrap();
        let editor = root.path().join("missing").join("bongos");
        let error = spawn_detached(
            attach_spawn_command(&editor, "bongos-cli://x", None),
            &editor,
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("cannot start {}", editor.display())
        );
    }

    #[test]
    fn attach_bridge_runs_the_editor_bridge_with_the_data_dir() {
        let editor = Path::new("/opt/bongos/libexec/bongos-editor");
        assert_eq!(
            attach_bridge_args(editor, Some("/data")),
            [
                "/opt/bongos/libexec/bongos-editor",
                "--attach-bridge",
                "--user-data-dir",
                "/data"
            ]
        );
        assert_eq!(
            attach_bridge_args(editor, None),
            ["/opt/bongos/libexec/bongos-editor", "--attach-bridge"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn attach_flags_parse_and_the_variable_alone_does_not_attach_while_gated() {
        use bongos_attach_model::{ATTACH_ENV_ON, attach_requested};
        let none = parse(&[]);
        assert!(!none.agent_attach && !none.attach_bridge);
        let flags = parse(&["--agent-attach", "--attach-bridge"]);
        assert!(flags.agent_attach && flags.attach_bridge);
        assert!(attach_requested(flags.agent_attach, None));
        assert_eq!(
            attach_requested(none.agent_attach, Some(OsStr::new("1"))),
            ATTACH_ENV_ON
        );
        assert!(!ATTACH_ENV_ON || attach_requested(false, Some(OsStr::new("1"))));
    }

    #[cfg(unix)]
    fn socket_inputs(data_dir: &Path) -> bongos_attach_model::SocketDirInputs {
        bongos_attach_model::SocketDirInputs {
            xdg_runtime_dir: None,
            data_dir: data_dir.to_path_buf(),
            custom_data_dir: true,
            uid: 0,
            pid: std::process::id(),
            host: false,
        }
    }

    #[cfg(unix)]
    fn test_location(root: &Path) -> bongos_server_model::InstanceLocation {
        let dir = root.join("run");
        bongos_server_model::InstanceLocation {
            socket: dir.join("bongos-test.sock"),
            lock: dir.join("bongos-test.lock"),
            dir,
            data_dir: None,
        }
    }

    /// Leaves a socket file of `pid` that nothing listens on, as a crashed app does.
    #[cfg(unix)]
    fn stale_attach_socket(data_dir: &Path, pid: i32) {
        let dir = data_dir.join("run");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(bongos_attach_model::attach_socket_name(pid));
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        assert!(path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn running_instance_that_is_not_attachable_is_refused_and_sent_nothing() {
        let root = tempfile::tempdir().unwrap();
        let location = test_location(root.path());
        let bongos_server_model::Claim::Primary(guard) =
            bongos_server_model::claim(&location, &bongos_server_model::RealClock::new()).unwrap()
        else {
            panic!("expected the primary");
        };
        let data_dir = root.path().join("data");
        let pid = bongos_server_model::holder_pid(&location).unwrap();
        stale_attach_socket(&data_dir, pid);
        let inputs = socket_inputs(&data_dir);

        assert!(attach_refused(true, Some(&location), &inputs));
        assert!(!attach_refused(false, Some(&location), &inputs));
        guard.socket().set_nonblocking(true).unwrap();
        let mut buf = [0u8; 64];
        assert_eq!(
            guard.socket().recv(&mut buf).unwrap_err().kind(),
            io::ErrorKind::WouldBlock,
            "nothing is sent to a refused instance"
        );
        assert!(bongos_attach_model::NOT_ATTACHABLE_RUNNING.contains("not attachable"));

        // The same instance listening on its own attach socket is handed the launch.
        let socket = data_dir
            .join("run")
            .join(bongos_attach_model::attach_socket_name(pid));
        fs::remove_file(&socket).unwrap();
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        assert!(!attach_refused(true, Some(&location), &inputs));
    }

    #[cfg(unix)]
    #[test]
    fn no_running_instance_starts_the_app_attachable() {
        let root = tempfile::tempdir().unwrap();
        let location = test_location(root.path());
        let inputs = socket_inputs(&root.path().join("data"));
        assert!(!attach_refused(true, Some(&location), &inputs));
        assert!(!attach_refused(true, None, &inputs));
        assert!(
            exec_args(Path::new("/bin/bongos"), "bongos-cli://x", None, true)
                .contains(&OsString::from("--agent-attach"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn stale_attach_socket_of_a_dead_pid_is_not_live() {
        use bongos_attach_model::{RunningInstance, live_attach_socket, running_instance};
        let root = tempfile::tempdir().unwrap();
        let data_dir = root.path().join("data");
        let pid = 999_999_999;
        stale_attach_socket(&data_dir, pid);
        let inputs = socket_inputs(&data_dir);
        assert_eq!(live_attach_socket(&inputs, pid), None);
        assert_eq!(
            running_instance(Some(pid), &inputs),
            RunningInstance::Refuse
        );
    }

    #[test]
    fn path_with_line_and_column_still_parses() {
        let args = parse(&["src/main.rs:12:3"]);
        assert_eq!(args.paths_with_position, vec!["src/main.rs:12:3"]);

        let temp_tree = TempTree::new(json!({
            "file.txt": "",
        }));
        let expected = temp_tree.path().join("file.txt");
        let argument = format!("{}:12:3", expected.display());
        let result = parse_path_with_position(&argument).unwrap();
        assert_eq!(result, format!("{}:12:3", expected.display()));
    }
}

fn main() {
    if let Err(error) = run() {
        eprintln!("error: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    #[cfg(unix)]
    util::prevent_root_execution();

    // Intercept version designators
    #[cfg(target_os = "macos")]
    if let Some(channel) = std::env::args().nth(1).filter(|arg| arg.starts_with("--")) {
        // When the first argument is a name of a release channel, we're going to spawn off the CLI of that version, with trailing args passed along.
        use std::str::FromStr as _;

        if let Ok(channel) = release_channel::ReleaseChannel::from_str(&channel[2..]) {
            return mac_os::spawn_channel_cli(channel, std::env::args().skip(2).collect());
        }
    }

    // Before any thread or child: the editor this starts sees attach only as `--agent-attach`.
    let attach_env = take_attach_env();

    // Must happen before clap — SSH invokes cli.exe directly as SSH_ASKPASS
    // and passes the socket path via env var to avoid argument parsing.
    if let Ok(socket) = std::env::var("ZED_ASKPASS_SOCKET") {
        askpass::main_from_args(&socket, std::env::args().skip(1));
        return Ok(());
    }

    // `bongos lanes|run|host ...` is the lanes' command line, before clap sees the arguments.
    #[cfg(unix)]
    {
        let words: Vec<String> = std::env::args().skip(1).collect();
        if bongos_engine_cli::lanes_cli::is_lanes_word(words.first().map(String::as_str)) {
            let app = Detect::detect(None).context("Bundle detection")?;
            let version = release_channel::AppVersion::load(
                bongos_version::COMMITTED,
                option_env!("ZED_BUILD_ID"),
                option_env!("ZED_COMMIT_SHA")
                    .map(|sha| release_channel::AppCommitSha::new(sha.to_string())),
            );
            let env = bongos_engine_cli::lanes_cli::RealEnv {
                program: app.path(),
                bongos_version: version.to_string(),
            };
            let outcome = bongos_engine_cli::lanes_cli::execute(&words, &env);
            print!("{}", outcome.stdout);
            eprint!("{}", outcome.stderr);
            std::process::exit(outcome.code);
        }
    }

    let args = Args::parse();

    // `bongos --askpass` Makes bongos operate in nc/netcat mode for use with askpass
    if let Some(socket) = &args.askpass {
        askpass::main(socket);
        return Ok(());
    }

    // Before bundle detection, so a CLI without its editor still says which version it is.
    if args.version {
        println!("{}", bongos_version::version_line("bongos"));
        println!("{}", bongos_version::fork_line());
        return Ok(());
    }

    // Set custom data directory before any path operations: `--user-data-dir`, else
    // `$BONGOS_DATA_DIR`, forwarded as `--user-data-dir` to the app this starts.
    let user_data_dir = bongos_server_model::data_dir_override(args.user_data_dir.as_deref());
    if let Some(dir) = &user_data_dir {
        paths::set_custom_data_dir(dir);
    }

    let app = Detect::detect(args.editor.as_deref()).context("Bundle detection")?;

    // `--attach-bridge` is the editor's bridge, run in place of this process.
    #[cfg(unix)]
    if args.attach_bridge {
        return Err(exec_attach_bridge(&app.path(), user_data_dir.as_deref()));
    }

    #[cfg(unix)]
    let attach = bongos_attach_model::attach_requested(args.agent_attach, attach_env.as_deref());
    #[cfg(not(unix))]
    let attach = {
        let _ = attach_env;
        false
    };

    if let Some(shell) = &args.completions {
        let file_path = std::env::current_exe()?;
        let file_name = file_path
            .file_name()
            .and_then(OsStr::to_str)
            .ok_or("--completions expects a UTF-8 name for cli bin")
            .map_err(anyhow::Error::msg)?;
        let mut cmd = Args::command();
        cmd.set_bin_name(file_name);
        cmd.build();
        crate::completions::main(&cmd, shell);
        return Ok(());
    }

    if args.system_specs {
        let path = app.path();
        let msg = [
            "The `--system-specs` argument is not supported in the bongos CLI, only on the editor binary.",
            "To retrieve the system specs on the command line, run the following command:",
            &format!("{} --system-specs", path.display()),
        ];
        anyhow::bail!(msg.join("\n"));
    }

    #[cfg(all(
        any(target_os = "linux", target_os = "macos"),
        not(feature = "no-bundled-uninstall")
    ))]
    if args.uninstall {
        static UNINSTALL_SCRIPT: &[u8] = include_bytes!("../../../script/uninstall.sh");

        let tmp_dir = tempfile::tempdir()?;
        let script_path = tmp_dir.path().join("uninstall.sh");
        fs::write(&script_path, UNINSTALL_SCRIPT)?;

        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755))?;

        let status = std::process::Command::new("sh")
            .arg(&script_path)
            .env("BONGOS_CHANNEL", &*release_channel::RELEASE_CHANNEL_NAME)
            .status()
            .context("Failed to execute uninstall script")?;

        std::process::exit(status.code().unwrap_or(1));
    }

    let interactive = io::stdin().is_terminal() && io::stdout().is_terminal();
    let control_request = args.control_request(interactive);
    if let Some(request) = &control_request {
        #[cfg(unix)]
        {
            let location = instance_location(user_data_dir.as_deref())
                .map_err(|reason| anyhow::anyhow!("cannot find the bongos instance: {reason}"))?;
            if let Preflight::Exit { status, message } = preflight(request, &location)? {
                if let Some(message) = message {
                    println!("{message}");
                }
                std::process::exit(status);
            }
        }
        #[cfg(not(unix))]
        anyhow::bail!("{request:?} is not available on this platform yet");
    }

    let (server, server_name) =
        IpcOneShotServer::<IpcHandshake>::new().context("Handshake before bongos spawn")?;
    let url = format!("bongos-cli://{server_name}");

    let open_behavior = args.open_behavior();
    let connect_only = control_request.as_ref().is_some_and(needs_running_instance);

    let env = {
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        {
            use collections::HashMap;

            // On Linux, the desktop entry uses the CLI to spawn the editor.
            // We need to handle env vars correctly since std::env::vars() may not contain
            // project-specific vars (e.g. those set by direnv).
            // By setting env to None here, the LSP will use worktree env vars instead,
            // which is what we want.
            if !std::io::stdout().is_terminal() {
                None
            } else {
                Some(std::env::vars().collect::<HashMap<_, _>>())
            }
        }

        #[cfg(target_os = "windows")]
        {
            // On Windows, by default, a child process inherits a copy of the environment block of the parent process.
            // So we don't need to pass env vars explicitly.
            None
        }

        #[cfg(not(any(target_os = "linux", target_os = "freebsd", target_os = "windows")))]
        {
            use collections::HashMap;

            Some(std::env::vars().collect::<HashMap<_, _>>())
        }
    };

    let exit_status = Arc::new(Mutex::new(None));
    let mut paths = vec![];
    let mut urls = vec![];
    let mut diff_paths = vec![];
    let mut stdin_tmp_file: Option<fs::File> = None;
    let mut anonymous_fd_tmp_files = vec![];

    // Check if any diff paths are directories to determine diff_all mode
    let diff_all_mode = args
        .diff
        .chunks(2)
        .any(|pair| Path::new(&pair[0]).is_dir() || Path::new(&pair[1]).is_dir());

    for path in args.diff.chunks(2) {
        let left = parse_path_with_position(&path[0])?;
        let right = parse_path_with_position(&path[1])?;
        for diff_path in [&left, &right] {
            anyhow::ensure!(
                Path::new(diff_path).exists(),
                "--diff path does not exist: {diff_path}"
            );
        }
        diff_paths.push([left, right]);
    }

    let (expanded_diff_paths, temp_dirs) = expand_directory_diff_pairs(diff_paths)?;
    diff_paths = expanded_diff_paths;
    // Prevent automatic cleanup of temp directories containing empty stub files
    // for directory diffs. The CLI process may exit before bongos has read these
    // files (e.g., when RPC-ing into an already-running instance). The files
    // live in the OS temp directory and will be cleaned up on reboot.
    for temp_dir in temp_dirs {
        let _ = temp_dir.keep();
    }

    for path in args.paths_with_position.iter() {
        if is_url(path) {
            urls.push(path.to_string());
        } else if path == "-" && args.paths_with_position.len() == 1 {
            let file = NamedTempFile::new()?;
            paths.push(file.path().to_string_lossy().into_owned());
            let (file, _) = file.keep()?;
            stdin_tmp_file = Some(file);
        } else if let Some(file) = anonymous_fd(path) {
            let tmp_file = NamedTempFile::new()?;
            paths.push(tmp_file.path().to_string_lossy().into_owned());
            let (tmp_file, _) = tmp_file.keep()?;
            anonymous_fd_tmp_files.push((file, tmp_file));
        } else {
            paths.push(parse_path_with_position(path)?);
        }
    }

    rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .stack_size(10 * 1024 * 1024)
        .thread_name(|ix| format!("RayonWorker{}", ix))
        .build_global()
        .unwrap();

    let sender: JoinHandle<anyhow::Result<()>> = thread::Builder::new()
        .name("CliReceiver".to_string())
        .spawn({
            let exit_status = exit_status.clone();
            let user_data_dir_for_thread = user_data_dir.clone();
            move || {
                let (_, handshake) = server.accept().context("Handshake after bongos spawn")?;
                let (tx, rx) = (handshake.requests, handshake.responses);

                let request = control_request.unwrap_or_else(|| CliRequest::Open {
                    paths,
                    urls,
                    diff_paths,
                    diff_all: diff_all_mode,
                    wait: args.wait,
                    open_behavior,
                    env,
                    user_data_dir: user_data_dir_for_thread,
                    cwd: env::current_dir().ok(),
                    new_window: args.new_window,
                });

                tx.send(request)?;

                while let Ok(response) = rx.recv() {
                    match response {
                        CliResponse::Ping => {}
                        CliResponse::Stdout { message } => println!("{message}"),
                        CliResponse::Stderr { message } => eprintln!("{message}"),
                        CliResponse::Exit { status } => {
                            exit_status.lock().replace(status);
                            return Ok(());
                        }
                        CliResponse::PromptOpenBehavior => {
                            let behavior = prompt_open_behavior()
                                .unwrap_or(cli::CliBehaviorSetting::ExistingWindow);
                            tx.send(CliRequest::SetOpenBehavior { behavior })?;
                        }
                        CliResponse::Status { pid, windows } => {
                            println!("{}", status_line(pid, windows));
                        }
                        CliResponse::QuitBlockers(summary) => {
                            eprintln!("{}", quit_blockers_text(&summary));
                            // The instance answers with the exit code. Without a person to ask
                            // it is 1; the instance may also have its answer already (from its
                            // window), so a failed send is not an error.
                            if let Some(choice) = quit_answer(interactive, ask_quit_choice) {
                                tx.send(CliRequest::QuitAnswer(choice)).ok();
                            }
                        }
                    }
                }

                Ok(())
            }
        })
        .unwrap();

    let stdin_pipe_handle: Option<JoinHandle<anyhow::Result<()>>> =
        stdin_tmp_file.map(|mut tmp_file| {
            thread::Builder::new()
                .name("CliStdin".to_string())
                .spawn(move || {
                    let mut stdin = std::io::stdin().lock();
                    if !io::IsTerminal::is_terminal(&stdin) {
                        io::copy(&mut stdin, &mut tmp_file)?;
                    }
                    Ok(())
                })
                .unwrap()
        });

    let anonymous_fd_pipe_handles: Vec<_> = anonymous_fd_tmp_files
        .into_iter()
        .map(|(mut file, mut tmp_file)| {
            thread::Builder::new()
                .name("CliAnonymousFd".to_string())
                .spawn(move || io::copy(&mut file, &mut tmp_file))
                .unwrap()
        })
        .collect();

    if args.foreground {
        app.run_foreground(url, user_data_dir.as_deref(), attach)?;
    } else {
        if connect_only {
            app.connect(url, user_data_dir.as_deref())?;
        } else {
            // An attachable launch is handed only to an instance that is attachable itself.
            #[cfg(unix)]
            if attach_refused(
                attach,
                instance_location(user_data_dir.as_deref()).ok().as_ref(),
                &bongos_attach_model::SocketDirInputs::from_env(
                    paths::data_dir().clone(),
                    paths::has_custom_data_dir(),
                ),
            ) {
                eprintln!("{}", bongos_attach_model::NOT_ATTACHABLE_RUNNING);
                std::process::exit(1);
            }
            app.launch(url, user_data_dir.as_deref(), attach)?;
        }
        sender.join().unwrap()?;
        if let Some(handle) = stdin_pipe_handle {
            handle.join().unwrap()?;
        }
        for handle in anonymous_fd_pipe_handles {
            handle.join().unwrap()?;
        }
    }

    if let Some(exit_status) = exit_status.lock().take() {
        std::process::exit(exit_status);
    }
    Ok(())
}

fn anonymous_fd(path: &str) -> Option<fs::File> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::{self, FromRawFd};

        let fd_str = path.strip_prefix("/proc/self/fd/")?;

        let link = fs::read_link(path).ok()?;
        if !link.starts_with("memfd:") {
            return None;
        }

        let fd: fd::RawFd = fd_str.parse().ok()?;
        let file = unsafe { fs::File::from_raw_fd(fd) };
        Some(file)
    }
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    {
        use std::os::{
            fd::{self, FromRawFd},
            unix::fs::FileTypeExt,
        };

        let fd_str = path.strip_prefix("/dev/fd/")?;

        let metadata = fs::metadata(path).ok()?;
        let file_type = metadata.file_type();
        if !file_type.is_fifo() && !file_type.is_socket() {
            return None;
        }
        let fd: fd::RawFd = fd_str.parse().ok()?;
        let file = unsafe { fs::File::from_raw_fd(fd) };
        Some(file)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
    {
        _ = path;
        // not implemented for bsd, windows. Could be, but isn't yet
        None
    }
}

/// Shows an interactive prompt asking the user to choose the default open
/// behavior for `bongos <path>`. Returns `None` if the prompt cannot be shown
/// (e.g. stdin is not a terminal) or the user cancels.
fn prompt_open_behavior() -> Option<cli::CliBehaviorSetting> {
    if !std::io::stdin().is_terminal() {
        return None;
    }

    let blue = console::Style::new().blue();
    let items = [
        format!(
            "Add to existing bongos window ({})",
            blue.apply_to("bongos --existing")
        ),
        format!("Open a new window ({})", blue.apply_to("bongos --classic")),
    ];

    let prompt = format!(
        "Configure default behavior for {}\n{}",
        blue.apply_to("bongos <path>"),
        console::style("You can change this later in bongos settings"),
    );

    let selection = dialoguer::Select::new()
        .with_prompt(&prompt)
        .items(&items)
        .default(0)
        .interact()
        .ok()?;

    Some(if selection == 0 {
        cli::CliBehaviorSetting::ExistingWindow
    } else {
        cli::CliBehaviorSetting::NewWindow
    })
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
mod linux {
    use std::{
        env, io,
        os::unix::net::{SocketAddr, UnixDatagram},
        path::{Path, PathBuf},
        process::{self, ExitStatus},
        thread,
        time::Duration,
    };

    use anyhow::{Context as _, anyhow};
    use cli::FORCE_CLI_MODE_ENV_VAR_NAME;
    use fork::Fork;

    use crate::{Detect, InstalledApp};

    struct App(PathBuf);

    impl Detect {
        pub fn detect(path: Option<&Path>) -> anyhow::Result<impl InstalledApp> {
            let path = if let Some(path) = path {
                path.to_path_buf().canonicalize()?
            } else {
                let cli = env::current_exe()?;
                let dir = cli.parent().context("no parent path for cli")?;

                // libexec is the standard, lib/bongos is for Arch (and other non-libexec distros),
                // ./bongos is for the target directory in development builds.
                let possible_locations = [
                    "../libexec/bongos-editor",
                    "../lib/bongos/bongos-editor",
                    "./bongos",
                ];
                possible_locations
                    .iter()
                    .find_map(|p| dir.join(p).canonicalize().ok().filter(|path| path != &cli))
                    .with_context(|| {
                        format!("could not find any of: {}", possible_locations.join(", "))
                    })?
            };

            Ok(App(path))
        }
    }

    impl InstalledApp for App {
        fn version_string(&self) -> String {
            format!(
                "bongos {}{}{} – {}",
                if *release_channel::RELEASE_CHANNEL_NAME == "stable" {
                    "".to_string()
                } else {
                    format!("{} ", *release_channel::RELEASE_CHANNEL_NAME)
                },
                option_env!("RELEASE_VERSION").unwrap_or_default(),
                match option_env!("ZED_COMMIT_SHA") {
                    Some(commit_sha) => format!(" {commit_sha} "),
                    None => "".to_string(),
                },
                self.0.display(),
            )
        }

        fn launch(
            &self,
            ipc_url: String,
            user_data_dir: Option<&str>,
            attach: bool,
        ) -> anyhow::Result<()> {
            // With no usable location the app is started, and reports why.
            let location = crate::instance_location(user_data_dir).ok();
            cli::launch::launch_or_connect(
                location.as_ref(),
                &ipc_url,
                &bongos_server_model::RealClock::new(),
                || self.boot_background(ipc_url.clone(), user_data_dir, attach),
            )
        }

        fn connect(&self, ipc_url: String, user_data_dir: Option<&str>) -> anyhow::Result<()> {
            let location = crate::instance_location(user_data_dir)
                .map_err(|reason| anyhow!("cannot find the bongos instance: {reason}"))?;
            cli::launch::launch_or_connect(
                Some(&location),
                &ipc_url,
                &bongos_server_model::RealClock::new(),
                || Err(anyhow!(crate::NOT_RUNNING)),
            )
        }

        fn run_foreground(
            &self,
            ipc_url: String,
            user_data_dir: Option<&str>,
            attach: bool,
        ) -> io::Result<ExitStatus> {
            std::process::Command::new(self.0.clone())
                .args(crate::editor_args(&ipc_url, user_data_dir, attach))
                .status()
        }

        fn path(&self) -> PathBuf {
            self.0.clone()
        }
    }

    impl App {
        fn boot_background(
            &self,
            ipc_url: String,
            user_data_dir: Option<&str>,
            attach: bool,
        ) -> anyhow::Result<()> {
            let path = &self.0;

            match fork::fork() {
                Ok(Fork::Parent(_)) => Ok(()),
                Ok(Fork::Child) => {
                    unsafe { std::env::set_var(FORCE_CLI_MODE_ENV_VAR_NAME, "") };
                    if fork::setsid().is_err() {
                        eprintln!("failed to setsid: {}", std::io::Error::last_os_error());
                        process::exit(1);
                    }
                    if fork::close_fd().is_err() {
                        eprintln!("failed to close_fd: {}", std::io::Error::last_os_error());
                    }
                    let args = crate::exec_args(path, &ipc_url, user_data_dir, attach);
                    let error = exec::execvp(path.clone(), &args);
                    // if exec succeeded, we never get here.
                    eprintln!("failed to exec {:?}: {}", path, error);
                    process::exit(1)
                }
                Err(_) => Err(anyhow!(io::Error::last_os_error())),
            }
        }

        fn wait_for_socket(
            &self,
            sock_addr: &SocketAddr,
            sock: &mut UnixDatagram,
        ) -> Result<(), std::io::Error> {
            for _ in 0..100 {
                thread::sleep(Duration::from_millis(10));
                if sock.connect_addr(sock_addr).is_ok() {
                    return Ok(());
                }
            }
            sock.connect_addr(sock_addr)
        }
    }
}

#[cfg(target_os = "windows")]
mod windows {
    use anyhow::Context;
    use release_channel::app_identifier;
    use windows::{
        Win32::{
            Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GENERIC_WRITE, GetLastError},
            Storage::FileSystem::{
                CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_MODE, OPEN_EXISTING, WriteFile,
            },
            System::Threading::CreateMutexW,
        },
        core::HSTRING,
    };

    use crate::{Detect, InstalledApp};
    use std::io;
    use std::path::{Path, PathBuf};
    use std::process::{ExitStatus, Stdio};

    fn check_single_instance() -> bool {
        let mutex = unsafe {
            CreateMutexW(
                None,
                false,
                &HSTRING::from(format!("{}-Instance-Mutex", app_identifier())),
            )
            .expect("Unable to create instance sync event")
        };
        let last_err = unsafe { GetLastError() };
        let _ = unsafe { CloseHandle(mutex) };
        last_err != ERROR_ALREADY_EXISTS
    }

    struct App(PathBuf);

    impl InstalledApp for App {
        fn version_string(&self) -> String {
            format!(
                "bongos {}{}{} – {}",
                if *release_channel::RELEASE_CHANNEL_NAME == "stable" {
                    "".to_string()
                } else {
                    format!("{} ", *release_channel::RELEASE_CHANNEL_NAME)
                },
                option_env!("RELEASE_VERSION").unwrap_or_default(),
                match option_env!("ZED_COMMIT_SHA") {
                    Some(commit_sha) => format!(" {commit_sha} "),
                    None => "".to_string(),
                },
                self.0.display(),
            )
        }

        fn launch(
            &self,
            ipc_url: String,
            user_data_dir: Option<&str>,
            _attach: bool,
        ) -> anyhow::Result<()> {
            if check_single_instance() {
                let mut cmd = std::process::Command::new(self.0.clone());
                cmd.arg(ipc_url);
                if let Some(dir) = user_data_dir {
                    cmd.arg("--user-data-dir").arg(dir);
                }
                cmd.stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                cmd.spawn()?;
            } else {
                unsafe {
                    let pipe = CreateFileW(
                        &HSTRING::from(format!("\\\\.\\pipe\\{}-Named-Pipe", app_identifier())),
                        GENERIC_WRITE.0,
                        FILE_SHARE_MODE::default(),
                        None,
                        OPEN_EXISTING,
                        FILE_FLAGS_AND_ATTRIBUTES::default(),
                        None,
                    )?;
                    let message = ipc_url.as_bytes();
                    let mut bytes_written = 0;
                    WriteFile(pipe, Some(message), Some(&mut bytes_written), None)?;
                    CloseHandle(pipe)?;
                }
            }
            Ok(())
        }

        fn run_foreground(
            &self,
            ipc_url: String,
            user_data_dir: Option<&str>,
            _attach: bool,
        ) -> io::Result<ExitStatus> {
            let mut cmd = std::process::Command::new(self.0.clone());
            cmd.arg(ipc_url).arg("--foreground");
            if let Some(dir) = user_data_dir {
                cmd.arg("--user-data-dir").arg(dir);
            }
            cmd.spawn()?.wait()
        }

        fn path(&self) -> PathBuf {
            self.0.clone()
        }
    }

    impl Detect {
        pub fn detect(path: Option<&Path>) -> anyhow::Result<impl InstalledApp> {
            let path = if let Some(path) = path {
                path.to_path_buf().canonicalize()?
            } else {
                let cli = std::env::current_exe()?;
                let dir = cli.parent().context("no parent path for cli")?;

                // ../bongos.exe is the standard, lib/bongos is for MSYS2, ./bongos.exe is for the target
                // directory in development builds.
                let possible_locations = [
                    "../bongos.exe",
                    "../lib/bongos/bongos-editor.exe",
                    "./bongos.exe",
                ];
                possible_locations
                    .iter()
                    .find_map(|p| dir.join(p).canonicalize().ok().filter(|path| path != &cli))
                    .context(format!(
                        "could not find any of: {}",
                        possible_locations.join(", ")
                    ))?
            };

            Ok(App(path))
        }
    }
}

#[cfg(target_os = "macos")]
mod mac_os {
    use anyhow::{Context as _, Result};
    use core_foundation::{
        array::{CFArray, CFIndex},
        base::TCFType as _,
        string::kCFStringEncodingUTF8,
        url::{CFURL, CFURLCreateWithBytes},
    };
    use core_services::{
        LSLaunchURLSpec, LSOpenFromURLSpec, kLSLaunchDefaults, kLSLaunchDontSwitch,
    };
    use serde::Deserialize;
    use std::{
        ffi::OsStr,
        fs, io,
        path::{Path, PathBuf},
        process::{Command, ExitStatus},
        ptr,
    };

    use cli::FORCE_CLI_MODE_ENV_VAR_NAME;

    use crate::{Detect, InstalledApp};

    #[derive(Debug, Deserialize)]
    struct InfoPlist {
        #[serde(rename = "CFBundleShortVersionString")]
        bundle_short_version_string: String,
    }

    enum Bundle {
        App {
            app_bundle: PathBuf,
            plist: InfoPlist,
        },
        LocalPath {
            executable: PathBuf,
        },
    }

    fn locate_bundle() -> Result<PathBuf> {
        let cli_path = std::env::current_exe()?.canonicalize()?;
        let mut app_path = cli_path.clone();
        while app_path.extension() != Some(OsStr::new("app")) {
            anyhow::ensure!(
                app_path.pop(),
                "cannot find app bundle containing {cli_path:?}"
            );
        }
        Ok(app_path)
    }

    impl Detect {
        pub fn detect(path: Option<&Path>) -> anyhow::Result<impl InstalledApp> {
            let bundle_path = if let Some(bundle_path) = path {
                bundle_path
                    .canonicalize()
                    .with_context(|| format!("Args bundle path {bundle_path:?} canonicalization"))?
            } else {
                locate_bundle().context("bundle autodiscovery")?
            };

            match bundle_path.extension().and_then(|ext| ext.to_str()) {
                Some("app") => {
                    let plist_path = bundle_path.join("Contents/Info.plist");
                    let plist =
                        plist::from_file::<_, InfoPlist>(&plist_path).with_context(|| {
                            format!("Reading *.app bundle plist file at {plist_path:?}")
                        })?;
                    Ok(Bundle::App {
                        app_bundle: bundle_path,
                        plist,
                    })
                }
                _ => Ok(Bundle::LocalPath {
                    executable: bundle_path,
                }),
            }
        }
    }

    impl InstalledApp for Bundle {
        fn version_string(&self) -> String {
            format!("bongos {} – {}", self.version(), self.path().display(),)
        }

        fn launch(
            &self,
            url: String,
            user_data_dir: Option<&str>,
            attach: bool,
        ) -> anyhow::Result<()> {
            // A running instance is reached on its socket, as on Linux; `open -a` (the app
            // bundle's LaunchServices call) only starts it.
            let location = crate::instance_location(user_data_dir).ok();
            cli::launch::launch_or_connect(
                location.as_ref(),
                &url,
                &bongos_server_model::RealClock::new(),
                || self.start(&url, user_data_dir, attach),
            )
        }

        fn connect(&self, url: String, user_data_dir: Option<&str>) -> anyhow::Result<()> {
            let location = crate::instance_location(user_data_dir)
                .map_err(|reason| anyhow::anyhow!("cannot find the bongos instance: {reason}"))?;
            cli::launch::launch_or_connect(
                Some(&location),
                &url,
                &bongos_server_model::RealClock::new(),
                || Err(anyhow::anyhow!(crate::NOT_RUNNING)),
            )
        }

        fn run_foreground(
            &self,
            ipc_url: String,
            user_data_dir: Option<&str>,
            attach: bool,
        ) -> io::Result<ExitStatus> {
            Command::new(InstalledApp::path(self))
                .args(crate::editor_args(&ipc_url, user_data_dir, attach))
                .status()
        }

        fn path(&self) -> PathBuf {
            match self {
                Bundle::App { app_bundle, .. } => app_bundle.join("Contents/MacOS/bongos"),
                Bundle::LocalPath { executable, .. } => executable.clone(),
            }
        }
    }

    impl Bundle {
        fn version(&self) -> String {
            match self {
                Self::App { plist, .. } => plist.bundle_short_version_string.clone(),
                Self::LocalPath { .. } => "<development>".to_string(),
            }
        }

        fn path(&self) -> &Path {
            match self {
                Self::App { app_bundle, .. } => app_bundle,
                Self::LocalPath { executable, .. } => executable,
            }
        }

        /// Starts the app with `url` as its first argument. An attachable start runs the editor
        /// binary itself, never LaunchServices, which would drop `--agent-attach`.
        fn start(
            &self,
            url: &str,
            user_data_dir: Option<&str>,
            attach: bool,
        ) -> anyhow::Result<()> {
            if attach {
                let editor = InstalledApp::path(self);
                let command = crate::attach_spawn_command(&editor, url, user_data_dir);
                return crate::spawn_detached(command, &editor);
            }
            let url = url.to_string();
            match self {
                Self::App { app_bundle, .. } => {
                    let app_path = app_bundle;

                    let status = unsafe {
                        let app_url = CFURL::from_path(app_path, true)
                            .with_context(|| format!("invalid app path {app_path:?}"))?;
                        let url_to_open = CFURL::wrap_under_create_rule(CFURLCreateWithBytes(
                            ptr::null(),
                            url.as_ptr(),
                            url.len() as CFIndex,
                            kCFStringEncodingUTF8,
                            ptr::null(),
                        ));
                        // equivalent to: open bongos-cli:... -a /Applications/bongos\ Preview.app
                        let urls_to_open =
                            CFArray::from_copyable(&[url_to_open.as_concrete_TypeRef()]);
                        LSOpenFromURLSpec(
                            &LSLaunchURLSpec {
                                appURL: app_url.as_concrete_TypeRef(),
                                itemURLs: urls_to_open.as_concrete_TypeRef(),
                                passThruParams: ptr::null(),
                                launchFlags: kLSLaunchDefaults | kLSLaunchDontSwitch,
                                asyncRefCon: ptr::null_mut(),
                            },
                            ptr::null_mut(),
                        )
                    };

                    anyhow::ensure!(
                        status == 0,
                        "cannot start app bundle {}",
                        self.version_string()
                    );
                }

                Self::LocalPath { executable, .. } => {
                    let executable_parent = executable
                        .parent()
                        .with_context(|| format!("Executable {executable:?} path has no parent"))?;
                    let subprocess_stdout_file = fs::File::create(
                        executable_parent.join("bongos_dev.log"),
                    )
                    .with_context(|| format!("Log file creation in {executable_parent:?}"))?;
                    let subprocess_stdin_file =
                        subprocess_stdout_file.try_clone().with_context(|| {
                            format!("Cloning descriptor for file {subprocess_stdout_file:?}")
                        })?;
                    let mut command = std::process::Command::new(executable);
                    command.env(FORCE_CLI_MODE_ENV_VAR_NAME, "");
                    if let Some(dir) = user_data_dir {
                        command.arg("--user-data-dir").arg(dir);
                    }
                    command
                        .stderr(subprocess_stdout_file)
                        .stdout(subprocess_stdin_file)
                        .arg(url);

                    command
                        .spawn()
                        .with_context(|| format!("Spawning {command:?}"))?;
                }
            }

            Ok(())
        }
    }

    pub(super) fn spawn_channel_cli(
        channel: release_channel::ReleaseChannel,
        leftover_args: Vec<String>,
    ) -> Result<()> {
        use anyhow::bail;

        let app_path_prompt = format!(
            "POSIX path of (path to application \"{}\")",
            channel.display_name()
        );
        let app_path_output = Command::new("osascript")
            .arg("-e")
            .arg(&app_path_prompt)
            .output()?;
        if !app_path_output.status.success() {
            bail!(
                "Could not determine app path for {}",
                channel.display_name()
            );
        }
        let app_path = String::from_utf8(app_path_output.stdout)?.trim().to_owned();
        let cli_path = format!("{app_path}/Contents/MacOS/cli");
        Command::new(cli_path).args(leftover_args).spawn()?;
        Ok(())
    }
}
