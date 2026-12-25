//! Where the IDE MCP server listens: one private Unix socket per bongos process,
//! `<dir>/mcp-<pid>.sock`. The engine host's (`mcp-host-<pid>.sock`) and the attach server's
//! (`attach-<pid>.sock`) sockets follow the same rules in the same directory ([`SocketKind`]).
//!
//! `<dir>` is the first usable of `$XDG_RUNTIME_DIR/bongos/` (only when that variable names an
//! absolute directory the user owns with mode `0700`) and `<bongos data dir>/run/`. When a custom
//! data directory is set (`--user-data-dir`), `<dir>` is always `<data dir>/run/`. The socket is
//! never put under the temp directory: a confined process can be given a fresh `/tmp`, where a
//! client would not find it.
//!
//! The directory is created `0700`; an existing one must be a real directory (not a symlink) owned
//! by the user with no group or other bits, or it is refused (never `chmod`ed or reused) and the
//! next one is tried. A socket path over [`MAX_SOCKET_PATH_BYTES`] also tries the next directory.
//! Before binding, the directory's stale sockets are swept. The socket is bound, made `0600` and
//! checked with `lstat`; on any failure no socket file is left behind.

use std::fs::{self, DirBuilder, Permissions};
use std::io;
use std::os::unix::fs::{
    DirBuilderExt as _, FileTypeExt as _, MetadataExt as _, PermissionsExt as _,
};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};

/// The longest socket path used. Linux's `sun_path` holds 108 bytes and macOS's 104.
pub const MAX_SOCKET_PATH_BYTES: usize = 100;

/// What decides the socket directory, read from the process by [`SocketDirInputs::from_env`] and
/// passed explicitly by tests, so no test reads the real environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SocketDirInputs {
    /// `$XDG_RUNTIME_DIR`, when set.
    pub xdg_runtime_dir: Option<PathBuf>,
    /// The bongos data directory; its `run/` subdirectory is the fallback.
    pub data_dir: PathBuf,
    /// Whether the data directory was chosen by the user (`--user-data-dir`), in which case the
    /// socket always goes under it.
    pub custom_data_dir: bool,
    /// The effective uid of this process.
    pub uid: u32,
    /// The pid the socket is named after.
    pub pid: u32,
    /// Whether this is the engine host, whose socket is named `mcp-host-<pid>.sock` so that
    /// manual-setup discovery (which takes the single `mcp-<pid>.sock`) never sees it.
    pub host: bool,
}

impl SocketDirInputs {
    /// The inputs of this process: `$XDG_RUNTIME_DIR`, its effective uid and pid, with the given
    /// data directory and whether that directory is a custom one.
    pub fn from_env(data_dir: PathBuf, custom_data_dir: bool) -> Self {
        Self {
            xdg_runtime_dir: std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
            data_dir,
            custom_data_dir,
            uid: nix::unistd::geteuid().as_raw(),
            pid: std::process::id(),
            host: false,
        }
    }

    /// The directories to try in order, first usable wins, each either a directory or why its
    /// rule did not apply.
    pub fn candidates(&self) -> Vec<Result<PathBuf, String>> {
        let mut candidates = Vec::new();
        if !self.custom_data_dir
            && let Some(xdg) = &self.xdg_runtime_dir
        {
            candidates.push(runtime_dir_usable(xdg, self.uid).map(|()| xdg.join("bongos")));
        }
        candidates.push(Ok(self.data_dir.join("run")));
        candidates
    }

    /// The kind of socket [`bind_socket`] binds for these inputs: the engine host's when
    /// [`Self::host`] is set, the IDE MCP server's otherwise.
    pub fn kind(&self) -> SocketKind {
        if self.host {
            SocketKind::Host
        } else {
            SocketKind::Mcp
        }
    }
}

/// What a socket in the socket directory serves; it names the socket file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SocketKind {
    /// The IDE MCP server: `mcp-<pid>.sock`.
    Mcp,
    /// The engine host's MCP server: `mcp-host-<pid>.sock`.
    Host,
    /// The attach server, through which an agent drives the app's windows: `attach-<pid>.sock`.
    Attach,
}

impl SocketKind {
    /// The file name prefix before the pid.
    pub fn prefix(self) -> &'static str {
        match self {
            SocketKind::Mcp => "mcp-",
            SocketKind::Host => "mcp-host-",
            SocketKind::Attach => "attach-",
        }
    }

    /// The socket file name of process `pid`: `<prefix><pid>.sock`.
    pub fn file_name(self, pid: u32) -> String {
        format!("{}{pid}.sock", self.prefix())
    }

    /// The pid in a socket file name of this kind, or `None` for any other name.
    pub fn pid_of(self, name: &str) -> Option<i32> {
        prefixed_pid(name, self.prefix())
    }

    /// The pid of a file a sweep before binding this kind may remove. The MCP server and the
    /// engine host sweep each other's names, as they always did; the attach sweep touches only
    /// attach sockets, so it never removes a live MCP socket of its own process (and the MCP
    /// sweep never removes the attach socket of its own process).
    fn swept_pid(self, name: &str) -> Option<i32> {
        match self {
            SocketKind::Mcp | SocketKind::Host => {
                socket_pid(name).or_else(|| host_socket_pid(name))
            }
            SocketKind::Attach => SocketKind::Attach.pid_of(name),
        }
    }
}

/// The pid in `<prefix><pid>.sock`, or `None` for any other name.
pub(crate) fn prefixed_pid(name: &str, prefix: &str) -> Option<i32> {
    let digits = name.strip_prefix(prefix)?.strip_suffix(".sock")?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse::<i32>().ok().filter(|pid| *pid > 0)
}

/// The socket file name of process `pid`: `mcp-<pid>.sock`.
pub fn socket_file_name(pid: u32) -> String {
    format!("mcp-{pid}.sock")
}

/// The socket file name of the engine host of process `pid`: `mcp-host-<pid>.sock`.
pub fn host_socket_file_name(pid: u32) -> String {
    format!("mcp-host-{pid}.sock")
}

/// Whether `$XDG_RUNTIME_DIR` (`dir`) is absolute and names a directory owned by `uid` with mode
/// `0700`.
fn runtime_dir_usable(dir: &Path, uid: u32) -> Result<(), String> {
    if !dir.is_absolute() {
        return Err("XDG_RUNTIME_DIR is not an absolute path".to_string());
    }
    let metadata =
        fs::metadata(dir).map_err(|error| format!("XDG_RUNTIME_DIR {}: {error}", dir.display()))?;
    if !metadata.is_dir() {
        return Err(format!(
            "XDG_RUNTIME_DIR {} is not a directory",
            dir.display()
        ));
    }
    if metadata.uid() != uid || metadata.mode() & 0o777 != 0o700 {
        return Err(format!(
            "XDG_RUNTIME_DIR {} is not a mode 0700 directory of uid {uid}",
            dir.display()
        ));
    }
    Ok(())
}

/// Creates `dir` (and missing parents) with mode `0700`, or checks the one that exists: a
/// directory, not a symlink, owned by `uid`, with no group or other bits. Nothing is ever
/// `chmod`ed.
fn prepare_dir(dir: &Path, uid: u32) -> Result<(), String> {
    match DirBuilder::new().recursive(true).mode(0o700).create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(format!("cannot create {}: {error}", dir.display())),
    }
    let metadata =
        fs::symlink_metadata(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    if metadata.file_type().is_symlink() {
        return Err(format!("{} is a symlink", dir.display()));
    }
    if !metadata.is_dir() {
        return Err(format!("{} is not a directory", dir.display()));
    }
    if metadata.uid() != uid {
        return Err(format!("{} is not owned by uid {uid}", dir.display()));
    }
    if metadata.mode() & 0o077 != 0 {
        return Err(format!(
            "{} is open to other users (mode {:o})",
            dir.display(),
            metadata.mode() & 0o777
        ));
    }
    Ok(())
}

/// Binds `mcp-<pid>.sock` in the first usable directory, after sweeping that directory's stale
/// sockets. Returns the socket path and the bound listener, or every rule's reason for refusing.
pub fn bind_socket(inputs: &SocketDirInputs) -> Result<(PathBuf, UnixListener), String> {
    bind_socket_with(inputs, &pid_alive)
}

/// Binds the socket of `kind` (named by [`SocketKind::file_name`] after `inputs.pid`, whatever
/// `inputs.host` says) by the rules of [`bind_socket`]: the first usable directory, created
/// `0700`, swept of that kind's stale sockets, and a `0600` socket. Returns the socket path and
/// the bound listener, or every rule's reason for refusing.
pub fn bind_socket_as(
    inputs: &SocketDirInputs,
    kind: SocketKind,
) -> Result<(PathBuf, UnixListener), String> {
    bind_kind_with(inputs, kind, &pid_alive)
}

fn bind_socket_with(
    inputs: &SocketDirInputs,
    alive: &dyn Fn(i32) -> bool,
) -> Result<(PathBuf, UnixListener), String> {
    bind_kind_with(inputs, inputs.kind(), alive)
}

fn bind_kind_with(
    inputs: &SocketDirInputs,
    kind: SocketKind,
    alive: &dyn Fn(i32) -> bool,
) -> Result<(PathBuf, UnixListener), String> {
    let mut causes = Vec::new();
    for candidate in inputs.candidates() {
        match candidate.and_then(|dir| bind_in(&dir, inputs, kind, alive)) {
            Ok(bound) => return Ok(bound),
            Err(cause) => causes.push(cause),
        }
    }
    Err(causes.join("; "))
}

fn bind_in(
    dir: &Path,
    inputs: &SocketDirInputs,
    kind: SocketKind,
    alive: &dyn Fn(i32) -> bool,
) -> Result<(PathBuf, UnixListener), String> {
    let path = dir.join(kind.file_name(inputs.pid));
    if path.as_os_str().len() > MAX_SOCKET_PATH_BYTES {
        return Err(format!(
            "{} is longer than {MAX_SOCKET_PATH_BYTES} bytes",
            path.display()
        ));
    }
    prepare_dir(dir, inputs.uid)?;
    sweep_kind_with(dir, inputs.pid, kind, alive);
    bind_secure(&path, inputs.uid)
}

/// Binds `path`, makes it `0600` and checks it; on a failure no socket file is left.
fn bind_secure(path: &Path, uid: u32) -> Result<(PathBuf, UnixListener), String> {
    let listener = UnixListener::bind(path)
        .map_err(|error| format!("cannot bind {}: {error}", path.display()))?;
    if let Err(cause) = secure_socket(path, uid) {
        drop(listener);
        fs::remove_file(path).ok();
        return Err(cause);
    }
    Ok((path.to_path_buf(), listener))
}

/// Makes the bound socket `0600` and checks the result with `lstat`: a socket, owned by `uid`,
/// mode `0600`.
fn secure_socket(path: &Path, uid: u32) -> Result<(), String> {
    fs::set_permissions(path, Permissions::from_mode(0o600))
        .map_err(|error| format!("cannot chmod {}: {error}", path.display()))?;
    let metadata =
        fs::symlink_metadata(path).map_err(|error| format!("{}: {error}", path.display()))?;
    if !metadata.file_type().is_socket()
        || metadata.uid() != uid
        || metadata.mode() & 0o777 != 0o600
    {
        return Err(format!(
            "{} is not a mode 0600 socket of uid {uid}",
            path.display()
        ));
    }
    Ok(())
}

/// The pid in a socket file name `mcp-<pid>.sock`, or `None` for any other name.
pub fn socket_pid(name: &str) -> Option<i32> {
    prefixed_pid(name, "mcp-")
}

/// The pid in an engine host's socket file name `mcp-host-<pid>.sock`, or `None` for any other
/// name.
pub fn host_socket_pid(name: &str) -> Option<i32> {
    prefixed_pid(name, "mcp-host-")
}

/// Whether a process `pid` exists (`kill(pid, 0)` does not answer `ESRCH`; a process of another
/// user answers `EPERM` and counts as alive).
pub fn pid_alive(pid: i32) -> bool {
    !matches!(
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None),
        Err(nix::errno::Errno::ESRCH)
    )
}

/// Removes every `mcp-<pid>.sock` in `dir` whose process is gone, and the one named after
/// `own_pid` (left by a crash of an earlier process with this pid). Live processes' sockets and
/// other names are kept. Returns the removed paths.
pub fn sweep_stale(dir: &Path, own_pid: u32) -> Vec<PathBuf> {
    sweep_stale_with(dir, own_pid, &pid_alive)
}

/// The sweep [`bind_socket_as`] runs before binding `kind`: as [`sweep_stale`], over the names a
/// sweep for `kind` may remove. The MCP and engine host kinds sweep `mcp-<pid>.sock` and
/// `mcp-host-<pid>.sock` (what [`sweep_stale`] does); the attach kind sweeps only
/// `attach-<pid>.sock`. Returns the removed paths.
pub fn sweep_stale_as(dir: &Path, own_pid: u32, kind: SocketKind) -> Vec<PathBuf> {
    sweep_kind_with(dir, own_pid, kind, &pid_alive)
}

fn sweep_stale_with(dir: &Path, own_pid: u32, alive: &dyn Fn(i32) -> bool) -> Vec<PathBuf> {
    sweep_kind_with(dir, own_pid, SocketKind::Mcp, alive)
}

fn sweep_kind_with(
    dir: &Path,
    own_pid: u32,
    kind: SocketKind,
    alive: &dyn Fn(i32) -> bool,
) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut removed = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|name| kind.swept_pid(name)) else {
            continue;
        };
        if u32::try_from(pid).is_ok_and(|pid| pid == own_pid) || !alive(pid) {
            let path = entry.path();
            if fs::remove_file(&path).is_ok() {
                removed.push(path);
            }
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const OWN: u32 = 4001;
    const LIVE: u32 = 4002;
    const DEAD: u32 = 4003;

    /// Only `OWN` and `LIVE` run.
    fn alive(pid: i32) -> bool {
        u32::try_from(pid).is_ok_and(|pid| pid == OWN || pid == LIVE)
    }

    fn uid() -> u32 {
        nix::unistd::geteuid().as_raw()
    }

    /// A short temporary directory (socket paths must stay under 100 bytes), removed when dropped.
    fn temp() -> (TempDir, PathBuf) {
        let system = std::env::temp_dir();
        let root = if system.as_os_str().len() <= 32 {
            system
        } else {
            PathBuf::from("/tmp")
        };
        let temp = tempfile::Builder::new()
            .prefix("bms")
            .tempdir_in(root)
            .unwrap();
        let base = fs::canonicalize(temp.path()).unwrap();
        assert!(base.as_os_str().len() <= 40, "{base:?} is too long");
        (temp, base)
    }

    fn inputs(base: &Path, xdg: Option<&Path>, pid: u32) -> SocketDirInputs {
        SocketDirInputs {
            xdg_runtime_dir: xdg.map(Path::to_path_buf),
            data_dir: base.join("data"),
            custom_data_dir: false,
            uid: uid(),
            pid,
            host: false,
        }
    }

    fn open(inputs: &SocketDirInputs) -> Result<(PathBuf, UnixListener), String> {
        bind_socket_with(inputs, &alive)
    }

    fn private_dir(path: &Path) {
        DirBuilder::new().mode(0o700).create(path).unwrap();
        fs::set_permissions(path, Permissions::from_mode(0o700)).unwrap();
    }

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().mode() & 0o777
    }

    fn assert_private_socket(path: &Path) {
        let metadata = fs::symlink_metadata(path).unwrap();
        assert!(metadata.file_type().is_socket());
        assert_eq!(metadata.mode() & 0o777, 0o600);
        assert_eq!(metadata.uid(), uid());
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn socket_without_runtime_dir_goes_to_data_dir_run() {
        let (_temp, base) = temp();
        let (path, _listener) = open(&inputs(&base, None, OWN)).unwrap();
        assert_eq!(path, base.join("data/run/mcp-4001.sock"));
        assert!(!path.starts_with(std::env::temp_dir().join(format!("bongos-{}", uid()))));
        assert_private_socket(&path);
        // A missing or relative runtime dir falls back the same way.
        let relative = PathBuf::from("relative/run");
        let missing = base.join("missing");
        for xdg in [&relative, &missing] {
            let (path, _listener) = open(&inputs(&base, Some(xdg), OWN)).unwrap();
            assert_eq!(path.parent().unwrap(), base.join("data/run"), "{xdg:?}");
        }
    }

    #[test]
    fn socket_first_use_dir_is_0700() {
        let (_temp, base) = temp();
        let xdg = base.join("xdg");
        private_dir(&xdg);
        let (path, _listener) = open(&inputs(&base, Some(&xdg), OWN)).unwrap();
        assert_eq!(path, xdg.join("bongos/mcp-4001.sock"));
        assert_eq!(mode(&xdg.join("bongos")), 0o700);
        assert_private_socket(&path);
        // The fallback is created 0700 too.
        let (path, _listener) = open(&inputs(&base, None, OWN)).unwrap();
        assert_eq!(mode(path.parent().unwrap()), 0o700);
    }

    #[test]
    fn socket_unsafe_existing_dir_is_refused_and_next_taken() {
        let (_temp, base) = temp();
        let xdg = base.join("xdg");
        private_dir(&xdg);
        let dir = xdg.join("bongos");
        // Open to others: refused, never repaired.
        private_dir(&dir);
        fs::set_permissions(&dir, Permissions::from_mode(0o755)).unwrap();
        let (path, listener) = open(&inputs(&base, Some(&xdg), OWN)).unwrap();
        assert_eq!(path.parent().unwrap(), base.join("data/run"));
        assert_eq!(mode(&dir), 0o755);
        assert!(names(&dir).is_empty());
        drop(listener);
        fs::remove_dir(&dir).unwrap();
        // A symlink to a private directory: refused.
        let target = base.join("target");
        private_dir(&target);
        std::os::unix::fs::symlink(&target, &dir).unwrap();
        let (path, _listener) = open(&inputs(&base, Some(&xdg), OWN)).unwrap();
        assert_eq!(path.parent().unwrap(), base.join("data/run"));
        assert!(names(&target).is_empty());
        // Owned by another uid: refused.
        let cause = prepare_dir(&target, uid().wrapping_add(1)).unwrap_err();
        assert!(cause.contains("not owned"), "{cause}");
        assert_eq!(mode(&target), 0o700);
    }

    #[test]
    fn socket_path_over_100_bytes_takes_next_dir() {
        let (_temp, base) = temp();
        let xdg = base.join("x".repeat(100 - base.as_os_str().len()));
        private_dir(&xdg);
        let (path, _listener) = open(&inputs(&base, Some(&xdg), OWN)).unwrap();
        assert_eq!(path.parent().unwrap(), base.join("data/run"));
        assert!(path.as_os_str().len() <= MAX_SOCKET_PATH_BYTES);
        assert!(
            !xdg.join("bongos").exists(),
            "no directory made for a refused path"
        );
        // With no candidate short enough, the reason is reported.
        let mut long = inputs(&base, None, OWN);
        long.data_dir = base.join("d".repeat(100 - base.as_os_str().len()));
        let cause = open(&long).unwrap_err();
        assert!(cause.contains("longer than 100 bytes"), "{cause}");
    }

    #[test]
    fn socket_bind_or_chmod_failure_leaves_no_file() {
        let (_temp, base) = temp();
        // The check after chmod fails (the socket is not of the expected uid).
        let dir = base.join("dir");
        private_dir(&dir);
        let path = dir.join(socket_file_name(OWN));
        let cause = bind_secure(&path, uid().wrapping_add(1)).unwrap_err();
        assert!(cause.contains("not a mode 0600 socket"), "{cause}");
        assert!(fs::symlink_metadata(&path).is_err());
        assert!(names(&dir).is_empty());
        // Bind fails (no such directory).
        let path = base.join("missing").join(socket_file_name(OWN));
        let cause = bind_secure(&path, uid()).unwrap_err();
        assert!(cause.contains("cannot bind"), "{cause}");
        assert!(fs::symlink_metadata(&path).is_err());
        // Bind fails through every candidate: the path is taken by a directory the sweep keeps.
        let run = base.join("data/run");
        fs::create_dir_all(run.join(socket_file_name(OWN)).join("busy")).unwrap();
        fs::set_permissions(&run, Permissions::from_mode(0o700)).unwrap();
        let cause = open(&inputs(&base, None, OWN)).unwrap_err();
        assert!(cause.contains("cannot bind"), "{cause}");
        assert!(
            !fs::symlink_metadata(run.join(socket_file_name(OWN)))
                .unwrap()
                .file_type()
                .is_socket()
        );
    }

    #[test]
    fn socket_crash_leftover_between_bind_and_chmod_is_swept() {
        let (_temp, base) = temp();
        let run = base.join("data/run");
        fs::create_dir_all(&run).unwrap();
        fs::set_permissions(&run, Permissions::from_mode(0o700)).unwrap();
        // Bound but never chmodded, as a crash would leave them.
        for pid in [OWN, DEAD] {
            let leftover = run.join(socket_file_name(pid));
            drop(UnixListener::bind(&leftover).unwrap());
            fs::set_permissions(&leftover, Permissions::from_mode(0o777)).unwrap();
        }
        let (path, _listener) = open(&inputs(&base, None, OWN)).unwrap();
        assert_eq!(path, run.join("mcp-4001.sock"));
        assert_private_socket(&path);
        assert_eq!(names(&run), vec!["mcp-4001.sock".to_string()]);
    }

    #[test]
    fn host_socket_has_its_own_name_and_is_swept_when_stale() {
        let (_temp, base) = temp();
        let run = base.join("data/run");
        fs::create_dir_all(&run).unwrap();
        fs::set_permissions(&run, Permissions::from_mode(0o700)).unwrap();
        let stale = run.join(host_socket_file_name(DEAD));
        drop(UnixListener::bind(&stale).unwrap());
        let mut host = inputs(&base, None, OWN);
        host.host = true;
        let (path, _listener) = open(&host).unwrap();
        assert_eq!(path, run.join("mcp-host-4001.sock"));
        assert_private_socket(&path);
        assert_eq!(names(&run), vec!["mcp-host-4001.sock".to_string()]);
        assert_eq!(socket_pid("mcp-host-4001.sock"), None);
        assert_eq!(host_socket_pid("mcp-host-4001.sock"), Some(4001));
        assert_eq!(host_socket_pid("mcp-4001.sock"), None);
    }

    #[test]
    fn socket_sweep_removes_dead_and_keeps_live() {
        let (_temp, base) = temp();
        let dir = base.join("dir");
        private_dir(&dir);
        for name in [
            "mcp-4001.sock",
            "mcp-4002.sock",
            "mcp-4003.sock",
            "mcp-abc.sock",
            "mcp-0.sock",
            "chat-4003.sock",
            "notes.txt",
        ] {
            fs::write(dir.join(name), "").unwrap();
        }
        let mut removed = sweep_stale_with(&dir, OWN, &alive);
        removed.sort();
        assert_eq!(
            removed,
            vec![dir.join("mcp-4001.sock"), dir.join("mcp-4003.sock")]
        );
        assert_eq!(
            names(&dir),
            vec![
                "chat-4003.sock",
                "mcp-0.sock",
                "mcp-4002.sock",
                "mcp-abc.sock",
                "notes.txt"
            ]
        );
        assert_eq!(socket_pid("mcp-4002.sock"), Some(4002));
        assert_eq!(socket_pid("mcp-99999999999.sock"), None);
    }

    #[test]
    fn socket_instances_are_isolated() {
        let (_temp, base) = temp();
        let (first, _first) = open(&inputs(&base, None, OWN)).unwrap();
        let (second, _second) = open(&inputs(&base, None, LIVE)).unwrap();
        assert_ne!(first, second);
        assert_private_socket(&first);
        assert_private_socket(&second);
        assert_eq!(
            names(&base.join("data/run")),
            vec!["mcp-4001.sock", "mcp-4002.sock"]
        );
        // A custom data dir ignores a usable runtime dir.
        let xdg = base.join("xdg");
        private_dir(&xdg);
        let mut custom = inputs(&base, Some(&xdg), DEAD);
        custom.data_dir = base.join("custom");
        custom.custom_data_dir = true;
        let (path, _listener) = open(&custom).unwrap();
        assert_eq!(path, base.join("custom/run/mcp-4003.sock"));
        assert_private_socket(&path);
        assert!(!xdg.join("bongos").exists());
    }

    fn open_as(
        inputs: &SocketDirInputs,
        kind: SocketKind,
    ) -> Result<(PathBuf, UnixListener), String> {
        bind_kind_with(inputs, kind, &alive)
    }

    fn private_run_dir(base: &Path) -> PathBuf {
        let run = base.join("data/run");
        fs::create_dir_all(&run).unwrap();
        fs::set_permissions(&run, Permissions::from_mode(0o700)).unwrap();
        run
    }

    #[test]
    fn socket_kinds_name_their_files() {
        assert_eq!(SocketKind::Mcp.file_name(7), socket_file_name(7));
        assert_eq!(SocketKind::Host.file_name(7), host_socket_file_name(7));
        assert_eq!(SocketKind::Attach.file_name(7), "attach-7.sock");
        assert_eq!(SocketKind::Attach.pid_of("attach-7.sock"), Some(7));
        for other in [
            "mcp-7.sock",
            "mcp-host-7.sock",
            "attach-0.sock",
            "attach-x.sock",
        ] {
            assert_eq!(SocketKind::Attach.pid_of(other), None, "{other}");
        }
        assert_eq!(SocketKind::Mcp.pid_of("attach-7.sock"), None);
        let (_temp, base) = temp();
        let mut host = inputs(&base, None, OWN);
        assert_eq!(host.kind(), SocketKind::Mcp);
        host.host = true;
        assert_eq!(host.kind(), SocketKind::Host);
    }

    #[test]
    fn attach_socket_is_0600_in_a_0700_dir_made_on_first_use() {
        let (_temp, base) = temp();
        let xdg = base.join("xdg");
        private_dir(&xdg);
        assert!(!xdg.join("bongos").exists());
        let (path, _listener) =
            open_as(&inputs(&base, Some(&xdg), OWN), SocketKind::Attach).unwrap();
        assert_eq!(path, xdg.join("bongos/attach-4001.sock"));
        assert_eq!(mode(&xdg.join("bongos")), 0o700);
        assert_private_socket(&path);
        // The fallback directory is made 0700 on first use too.
        assert!(!base.join("data/run").exists());
        let (path, _listener) = open_as(&inputs(&base, None, OWN), SocketKind::Attach).unwrap();
        assert_eq!(path, base.join("data/run/attach-4001.sock"));
        assert_eq!(mode(&base.join("data/run")), 0o700);
        assert_private_socket(&path);
    }

    #[test]
    fn attach_bind_failure_returns_the_reason_and_leaves_the_mcp_socket() {
        let (_temp, base) = temp();
        let run = private_run_dir(&base);
        let (mcp, _mcp_listener) = open(&inputs(&base, None, OWN)).unwrap();
        // The attach path is taken by a directory, which no sweep removes.
        fs::create_dir_all(run.join("attach-4001.sock/busy")).unwrap();
        let cause = open_as(&inputs(&base, None, OWN), SocketKind::Attach).unwrap_err();
        assert!(cause.contains("cannot bind"), "{cause}");
        assert!(cause.contains("attach-4001.sock"), "{cause}");
        assert_private_socket(&mcp);
        assert!(std::os::unix::net::UnixStream::connect(&mcp).is_ok());
    }

    #[test]
    fn attach_sweep_removes_only_stale_attach_sockets() {
        let (_temp, base) = temp();
        let dir = base.join("dir");
        private_dir(&dir);
        let all = [
            "attach-4001.sock",
            "attach-4002.sock",
            "attach-4003.sock",
            "attach-abc.sock",
            "mcp-4001.sock",
            "mcp-4003.sock",
            "mcp-host-4003.sock",
        ];
        for name in all {
            fs::write(dir.join(name), "").unwrap();
        }
        let mut removed = sweep_kind_with(&dir, OWN, SocketKind::Attach, &alive);
        removed.sort();
        assert_eq!(
            removed,
            vec![dir.join("attach-4001.sock"), dir.join("attach-4003.sock")]
        );
        assert_eq!(
            names(&dir),
            vec![
                "attach-4002.sock",
                "attach-abc.sock",
                "mcp-4001.sock",
                "mcp-4003.sock",
                "mcp-host-4003.sock"
            ]
        );
        // The MCP sweep, unchanged, never removes an attach socket, even its own pid's.
        let mut removed = sweep_stale_with(&dir, OWN, &alive);
        removed.sort();
        assert_eq!(
            removed,
            vec![
                dir.join("mcp-4001.sock"),
                dir.join("mcp-4003.sock"),
                dir.join("mcp-host-4003.sock")
            ]
        );
        assert_eq!(names(&dir), vec!["attach-4002.sock", "attach-abc.sock"]);
    }

    #[test]
    fn mcp_and_attach_listeners_bind_different_names_in_one_dir() {
        let (_temp, base) = temp();
        let both = inputs(&base, None, OWN);
        let (attach, _attach) = open_as(&both, SocketKind::Attach).unwrap();
        // Binding the MCP socket second sweeps its own pid's names, never the attach socket.
        let (mcp, _mcp) = open(&both).unwrap();
        assert_ne!(attach, mcp);
        assert_eq!(attach.parent(), mcp.parent());
        assert_eq!(
            names(&base.join("data/run")),
            vec!["attach-4001.sock", "mcp-4001.sock"]
        );
        for path in [&attach, &mcp] {
            assert_private_socket(path);
            assert!(std::os::unix::net::UnixStream::connect(path).is_ok());
        }
    }
}
