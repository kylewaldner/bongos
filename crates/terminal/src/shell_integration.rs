//! Shell integration: makes bash, zsh and fish print bongos marks.
//!
//! A shell terminal (one with no task) whose `terminal.shell_integration` setting is on starts its
//! shell with a script that prints, around every command line, the marks that
//! `bongos_terminal_capture`'s scanner reads:
//!
//! ```text
//! ESC ] 7417 ; bongos ; <nonce> ; A                          prompt start
//! ESC ] 7417 ; bongos ; <nonce> ; B ; <cwd> ; <command>      command line accepted (base64 fields)
//! ESC ] 7417 ; bongos ; <nonce> ; C                          output starts
//! ESC ] 7417 ; bongos ; <nonce> ; D ; <exit status>          command finished
//! ```
//!
//! each ended by BEL. The nonce is 16 random bytes in hex, new for every terminal. The shell gets it
//! in [`NONCE_ENV`]; the script moves it into an unexported shell variable and unsets the
//! environment variable, so children, nested shells, tmux and ssh sessions do not inherit it. This
//! is not a defense against a process of the same user reading the shell's own initial environment
//! (`/proc/<shell pid>/environ`), which still holds it. Fish runs its script after `conf.d` and
//! `config.fish`, so the nonce is still exported while those run, and a program they start (an
//! `exec tmux` autostart, say) inherits it.
//!
//! The scripts are embedded in the binary and written on first use to
//! `<base>/<content hash>/` (by default `<data dir>/shell_integration/<content hash>/`):
//!
//! ```text
//! bongos.bash    bash --rcfile <dir>/bongos.bash -i
//! bongos.fish    fish --init-command "source <dir>/bongos.fish"
//! zsh/.zshenv    ZDOTDIR=<dir>/zsh, the user's ZDOTDIR in BONGOS_USER_ZDOTDIR
//! zsh/.zprofile
//! zsh/.zshrc
//! zsh/.zlogin
//! ```
//!
//! A hash directory is written under a unique temporary name and renamed into place, so it never
//! holds a partial script, and two writers at once both end with the same valid content. Once in
//! place it is only read. When the scripts cannot be written the terminal starts exactly as it
//! would with the setting off.

use std::{
    fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
};

use collections::HashMap;
use sha2::{Digest as _, Sha256};
use task::Shell;
use util::ResultExt as _;

/// The environment variable that carries the terminal's nonce to the shell script.
pub const NONCE_ENV: &str = "BONGOS_TERM_NONCE";
/// The environment variable that carries the user's `ZDOTDIR` to the zsh scripts; unset when the
/// user has none.
pub const USER_ZDOTDIR_ENV: &str = "BONGOS_USER_ZDOTDIR";
/// Set to `1` when bash should read the login profile files instead of `.bashrc`.
pub const BASH_LOGIN_ENV: &str = "BONGOS_SHELL_LOGIN";
/// The environment variable that carries the slave path of the terminal's standard error PTY to
/// the shell script; unset when the terminal has none.
pub const ERR_TTY_ENV: &str = "BONGOS_TERM_ERR_TTY";

/// The first bash that can save fd 2 in a descriptor it picks (`exec {fd}>&2`).
pub const BASH_SEPARATE_STDERR_SINCE: (u32, u32) = (4, 1);
/// Whether zsh gets a standard error PTY of its own. Off until a real zsh run proves it; its
/// script already holds the hooks, so turning this on is the whole change.
pub const ZSH_SEPARATE_STDERR: bool = false;

/// Whether a shell's commands get their standard error on a PTY of its own, apart from standard
/// output, or the fallback: one PTY, and every record not separable. This is the one place that
/// decides it per shell. `bash_version` is the (major, minor) of the bash that will run; an
/// unknown version falls back.
pub fn separate_stderr(shell: IntegratedShell, bash_version: Option<(u32, u32)>) -> bool {
    match shell {
        IntegratedShell::Bash => {
            bash_version.is_some_and(|version| version >= BASH_SEPARATE_STDERR_SINCE)
        }
        IntegratedShell::Zsh => ZSH_SEPARATE_STDERR,
        IntegratedShell::Fish => false,
    }
}

/// The (major, minor) version in `bash --version` output: `GNU bash, version 5.2.21(1)-release`.
pub fn parse_bash_version(output: &str) -> Option<(u32, u32)> {
    let rest = &output[output.find("version ")? + "version ".len()..];
    let mut parts = rest.split(|c: char| !c.is_ascii_digit());
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    Some((major, minor))
}

/// The version of the bash at `program`, from `<program> --version` (which reads no startup
/// file), remembered per program for the life of the process. None when it cannot be told.
pub async fn bash_version(program: &str) -> Option<(u32, u32)> {
    static KNOWN: std::sync::Mutex<Vec<(String, Option<(u32, u32)>)>> =
        std::sync::Mutex::new(Vec::new());
    if let Some((_, version)) = KNOWN
        .lock()
        .ok()?
        .iter()
        .find(|(known, _)| known == program)
    {
        return *version;
    }
    let version = util::command::new_command(program)
        .arg("--version")
        .stdin(util::command::Stdio::null())
        .stderr(util::command::Stdio::null())
        .output()
        .await
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| parse_bash_version(&String::from_utf8_lossy(&output.stdout)));
    KNOWN.lock().ok()?.push((program.to_string(), version));
    version
}

/// The directory, under the data directory, that holds one directory of scripts per content hash.
pub const DIRECTORY_NAME: &str = "shell_integration";

/// The name prefix of a hash directory being written.
pub const TEMP_PREFIX: &str = ".tmp-";

/// The embedded scripts, by path relative to the hash directory.
pub const SCRIPTS: &[(&str, &str)] = &[
    (
        "bongos.bash",
        include_str!("../../../assets/shell_integration/bongos.bash"),
    ),
    (
        "bongos.fish",
        include_str!("../../../assets/shell_integration/bongos.fish"),
    ),
    (
        "zsh/.zshenv",
        include_str!("../../../assets/shell_integration/zsh/.zshenv"),
    ),
    (
        "zsh/.zprofile",
        include_str!("../../../assets/shell_integration/zsh/.zprofile"),
    ),
    (
        "zsh/.zshrc",
        include_str!("../../../assets/shell_integration/zsh/.zshrc"),
    ),
    (
        "zsh/.zlogin",
        include_str!("../../../assets/shell_integration/zsh/.zlogin"),
    ),
];

/// A shell bongos has a script for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntegratedShell {
    Bash,
    Zsh,
    Fish,
}

/// Which shell to inject and how, decided from the configuration alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellPlan {
    pub shell: IntegratedShell,
    pub program: String,
    /// The configured shell asked for a login shell.
    pub login: bool,
}

/// The program, arguments and extra environment of an injected shell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Injection {
    pub shell: IntegratedShell,
    pub program: String,
    pub args: Vec<String>,
    /// Added to (and overriding) the terminal's environment.
    pub env: Vec<(String, String)>,
    pub nonce: String,
}

/// Where the scripts go outside tests: `<data dir>/shell_integration`.
pub fn default_base_dir() -> PathBuf {
    paths::data_dir().join(DIRECTORY_NAME)
}

/// Decides whether a terminal's shell is injected. Only a shell terminal (`is_task` false) on this
/// machine (`is_remote` false) with the setting on, running bash, zsh or fish with no arguments
/// other than the login flags, is.
pub fn plan(shell: &Shell, is_task: bool, is_remote: bool, enabled: bool) -> Option<ShellPlan> {
    if !enabled || is_task || is_remote || cfg!(windows) {
        return None;
    }
    let (program, login) = match shell {
        // Alacritty starts the system shell as a login shell on macOS and as a plain one elsewhere.
        Shell::System => (system_shell()?, cfg!(target_os = "macos")),
        Shell::Program(program) => (program.clone(), false),
        Shell::WithArguments { program, args, .. } => {
            if !args.iter().all(|argument| is_login_flag(argument)) {
                return None;
            }
            (program.clone(), !args.is_empty())
        }
    };
    let name = Path::new(&program).file_name()?.to_str()?;
    let shell = match name {
        "bash" => IntegratedShell::Bash,
        "zsh" => IntegratedShell::Zsh,
        "fish" => IntegratedShell::Fish,
        _ => return None,
    };
    Some(ShellPlan {
        shell,
        program,
        login,
    })
}

fn is_login_flag(argument: &str) -> bool {
    matches!(argument, "-l" | "--login")
}

/// The shell alacritty starts for [`Shell::System`]: `$SHELL`, then the user's passwd entry.
#[cfg(unix)]
fn system_shell() -> Option<String> {
    if let Ok(shell) = std::env::var("SHELL") {
        return Some(shell);
    }
    passwd_shell()
}

#[cfg(not(unix))]
fn system_shell() -> Option<String> {
    None
}

#[cfg(unix)]
fn passwd_shell() -> Option<String> {
    let mut buffer = vec![0 as libc::c_char; 4096];
    // SAFETY: an all-zero passwd is a valid value for getpwuid_r to fill in.
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: every pointer is valid for the duration of the call and the length is the buffer's.
    let status = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            &mut entry,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut result,
        )
    };
    if status != 0 || result.is_null() || entry.pw_shell.is_null() {
        return None;
    }
    // SAFETY: getpwuid_r succeeded, so pw_shell points at a NUL-terminated string in `buffer`.
    let shell = unsafe { std::ffi::CStr::from_ptr(entry.pw_shell) };
    shell.to_str().ok().map(str::to_string)
}

/// The arguments and environment that start `plan`'s shell with the scripts in `script_dir`.
/// `user_zdotdir` is the `ZDOTDIR` the shell would otherwise get. None when a path is not UTF-8.
pub fn injection(
    plan: &ShellPlan,
    script_dir: &Path,
    nonce: String,
    user_zdotdir: Option<String>,
) -> Option<Injection> {
    let mut env = vec![(NONCE_ENV.to_string(), nonce.clone())];
    let login_args = || {
        if plan.login {
            vec!["-l".to_string()]
        } else {
            Vec::new()
        }
    };
    let args = match plan.shell {
        IntegratedShell::Bash => {
            if plan.login {
                env.push((BASH_LOGIN_ENV.to_string(), "1".to_string()));
            }
            let rcfile = script_dir.join("bongos.bash").to_str()?.to_string();
            vec!["--rcfile".to_string(), rcfile, "-i".to_string()]
        }
        IntegratedShell::Zsh => {
            let zdotdir = script_dir.join("zsh").to_str()?.to_string();
            env.push(("ZDOTDIR".to_string(), zdotdir));
            if let Some(user_zdotdir) = user_zdotdir {
                env.push((USER_ZDOTDIR_ENV.to_string(), user_zdotdir));
            }
            login_args()
        }
        IntegratedShell::Fish => {
            let script = script_dir.join("bongos.fish");
            let mut args = login_args();
            args.push("--init-command".to_string());
            args.push(format!("source {}", fish_quote(script.to_str()?)));
            args
        }
    };
    Some(Injection {
        shell: plan.shell,
        program: plan.program.clone(),
        args,
        env,
        nonce,
    })
}

/// Quotes `text` as one fish word.
fn fish_quote(text: &str) -> String {
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('\'');
    for character in text.chars() {
        if matches!(character, '\\' | '\'') {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    quoted.push('\'');
    quoted
}

/// Writes the scripts under `base_dir` (see [`write_scripts`]) and builds `plan`'s injection with a
/// new nonce. None, and the terminal starts as it would with the setting off, when the scripts
/// could not be written (logged as a warning).
pub fn prepare(
    plan: &ShellPlan,
    base_dir: &Path,
    user_zdotdir: Option<String>,
) -> Option<Injection> {
    let script_dir = match write_scripts(base_dir) {
        Ok(script_dir) => script_dir,
        Err(error) => {
            log::warn!(
                "shell integration is off for this terminal: could not write its scripts under {}: {error}",
                base_dir.display()
            );
            return None;
        }
    };
    injection(plan, &script_dir, new_nonce(), user_zdotdir)
}

/// The program and arguments, and the environment, to start the terminal with: the injected ones
/// when there is an injection, the given ones unchanged otherwise.
pub fn apply(
    injection: Option<&Injection>,
    shell: Option<(String, Vec<String>)>,
    env: &HashMap<String, String>,
) -> (Option<(String, Vec<String>)>, HashMap<String, String>) {
    let Some(injection) = injection else {
        return (shell, env.clone());
    };
    let mut env = env.clone();
    env.extend(injection.env.iter().cloned());
    (
        Some((injection.program.clone(), injection.args.clone())),
        env,
    )
}

/// A new terminal nonce: 16 random bytes in hex.
pub fn new_nonce() -> String {
    to_hex(&rand::random::<[u8; 16]>())
}

fn to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut text, byte| {
        write!(text, "{byte:02x}").ok();
        text
    })
}

/// The name of the scripts' hash directory: a hash of every path and content.
pub fn content_hash() -> String {
    let mut hasher = Sha256::new();
    for (path, content) in SCRIPTS {
        hasher.update(path.as_bytes());
        hasher.update([0]);
        hasher.update(content.as_bytes());
        hasher.update([0]);
    }
    to_hex(&hasher.finalize()[..16])
}

/// Makes sure `<base_dir>/<content hash>/` holds the embedded scripts and returns it. An existing
/// valid directory is used as it is; otherwise the scripts are written to a unique temporary
/// directory and renamed into place.
pub fn write_scripts(base_dir: &Path) -> io::Result<PathBuf> {
    let target = base_dir.join(content_hash());
    if holds_scripts(&target) {
        return Ok(target);
    }
    create_base_dir(base_dir)?;
    let temp = base_dir.join(format!(
        "{TEMP_PREFIX}{}-{}",
        std::process::id(),
        to_hex(&rand::random::<[u8; 8]>())
    ));
    let result = write_tree(&temp).and_then(|()| install(&temp, &target));
    if temp.exists() {
        fs::remove_dir_all(&temp).log_err();
    }
    result.map(|()| target)
}

/// Writes the scripts into a new directory that only the user can read or change, whatever the
/// umask: a script another user could edit would run in this user's shells.
fn write_tree(directory: &Path) -> io::Result<()> {
    create_private_dir(directory)?;
    for (path, content) in SCRIPTS {
        let file = directory.join(path);
        if let Some(parent) = file.parent()
            && !parent.is_dir()
        {
            create_private_dir(parent)?;
        }
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        options.open(&file)?.write_all(content.as_bytes())?;
    }
    Ok(())
}

/// Creates `base_dir` (its parents as the umask says, the base itself only for this user) when it
/// is missing. On unix a base that others can change and that belongs to someone else is refused:
/// they could swap the scripts between the check and the shell reading them.
fn create_base_dir(base_dir: &Path) -> io::Result<()> {
    if let Some(parent) = base_dir.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    match create_private_dir(base_dir) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && base_dir.is_dir() => {}
        Err(error) => return Err(error),
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let metadata = fs::metadata(base_dir)?;
        if metadata.uid() != effective_uid() && metadata.mode() & 0o022 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "{} belongs to another user and others can change it",
                    base_dir.display()
                ),
            ));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn effective_uid() -> libc::uid_t {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(path)
}

fn install(temp: &Path, target: &Path) -> io::Result<()> {
    let error = match fs::rename(temp, target) {
        Ok(()) => return Ok(()),
        Err(error) => error,
    };
    // Another writer got there first with the same content.
    if holds_scripts(target) {
        return Ok(());
    }
    // A damaged entry (edited, cut short by a power loss, a symlink, or open to other users) is
    // moved aside, not removed in place: a concurrent writer may rename a valid directory in at
    // any moment, and removing in place could delete its files.
    if fs::symlink_metadata(target).is_err() {
        return Err(error);
    }
    let base_dir = target.parent().unwrap_or(Path::new("."));
    let aside = base_dir.join(format!(
        "{TEMP_PREFIX}{}-damaged-{}",
        std::process::id(),
        to_hex(&rand::random::<[u8; 8]>())
    ));
    match fs::rename(target, &aside) {
        // A concurrent writer renamed its valid directory in after the check above: put it back
        // (or keep the one yet another writer put in meanwhile) rather than delete it.
        Ok(()) if holds_scripts(&aside) => {
            if fs::rename(&aside, target).is_ok() {
                return Ok(());
            }
            remove_entry(&aside).log_err();
            if holds_scripts(target) {
                return Ok(());
            }
        }
        Ok(()) => {
            remove_entry(&aside).log_err();
        }
        // Another writer moved it aside first.
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    fs::rename(temp, target).or_else(|error| {
        // Lost the race to a concurrent writer whose directory is valid.
        if holds_scripts(target) {
            Ok(())
        } else {
            Err(error)
        }
    })
}

fn remove_entry(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

/// Whether `directory` holds exactly the embedded scripts, in real directories and files (no
/// symlink anywhere) that, on unix, belong to this user and that no one else can change.
fn holds_scripts(directory: &Path) -> bool {
    if !is_private(directory, true) {
        return false;
    }
    SCRIPTS.iter().all(|(path, content)| {
        let file = directory.join(path);
        let parents_private = Path::new(path)
            .ancestors()
            .skip(1)
            .filter(|parent| !parent.as_os_str().is_empty())
            .all(|parent| is_private(&directory.join(parent), true));
        parents_private
            && is_private(&file, false)
            && fs::read(&file).is_ok_and(|bytes| bytes == content.as_bytes())
    })
}

fn is_private(path: &Path, is_dir: bool) -> bool {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return false;
    };
    let kind_ok = if is_dir {
        metadata.is_dir()
    } else {
        metadata.is_file()
    };
    if !kind_ok {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if metadata.uid() != effective_uid() || metadata.mode() & 0o022 != 0 {
            return false;
        }
    }
    true
}
