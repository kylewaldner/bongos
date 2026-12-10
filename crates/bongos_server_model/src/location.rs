//! Where the one running bongos instance of a channel is found: a directory holding its socket and
//! its lock file.
//!
//! By default the directory is the first usable of `$XDG_RUNTIME_DIR/bongos/` (only when the
//! variable names an absolute directory the user owns with mode `0700`) and
//! `<temp dir>/bongos-<uid>/`. The directory is created `0700`; an existing one must be a real
//! directory (not a symlink) owned by the user with no group or other bits, or it is refused (never
//! `chmod`ed or reused) and the next one is tried. A socket path over [`MAX_SOCKET_PATH_BYTES`] also
//! tries the next directory.
//!
//! A data directory given by `--user-data-dir` (which wins) or `BONGOS_DATA_DIR` moves the directory
//! to `<data dir>/run/`, so an instance started with an override never meets the default one.

use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
use std::path::{Path, PathBuf};

/// The longest socket path used. Linux's `sun_path` holds 108 bytes and macOS's 104.
pub const MAX_SOCKET_PATH_BYTES: usize = 100;

/// What decides the location, read from the process by [`LocationInputs::from_env`] and passed by
/// tests, so no test reads the real environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocationInputs {
    /// `$XDG_RUNTIME_DIR`, when set.
    pub xdg_runtime_dir: Option<PathBuf>,
    /// `std::env::temp_dir()`.
    pub tmp_dir: PathBuf,
    /// The effective uid of this process.
    pub uid: u32,
    /// The release channel's name, such as `stable`.
    pub channel: String,
    /// The `--user-data-dir` flag, when given.
    pub user_data_dir_flag: Option<PathBuf>,
    /// `$BONGOS_DATA_DIR`, when set to a non-empty UTF-8 value (as [`crate::env_data_dir`] reads it).
    pub env_data_dir: Option<PathBuf>,
}

impl LocationInputs {
    /// The inputs of this process, with the data directory flag as the command line gave it.
    pub fn from_env(user_data_dir_flag: Option<PathBuf>) -> Self {
        Self {
            xdg_runtime_dir: std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
            tmp_dir: std::env::temp_dir(),
            uid: nix::unistd::geteuid().as_raw(),
            channel: release_channel::RELEASE_CHANNEL.dev_name().to_string(),
            user_data_dir_flag,
            env_data_dir: crate::env_data_dir().map(PathBuf::from),
        }
    }
}

/// Where an instance lives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstanceLocation {
    /// The directory holding the socket and the lock file.
    pub dir: PathBuf,
    /// `<dir>/bongos-<channel>.sock`.
    pub socket: PathBuf,
    /// `<dir>/bongos-<channel>.lock`.
    pub lock: PathBuf,
    /// The data directory the instance runs with, when an override gave one.
    pub data_dir: Option<PathBuf>,
}

impl InstanceLocation {
    /// Picks (and creates) the directory. Returns every rule's reason when none is usable.
    pub fn resolve(inputs: &LocationInputs) -> Result<Self, String> {
        let data_dir = inputs
            .user_data_dir_flag
            .clone()
            .or_else(|| inputs.env_data_dir.clone());
        let mut causes = Vec::new();
        let candidates = match &data_dir {
            // The only candidate: a data directory long enough to push the socket path over
            // `MAX_SOCKET_PATH_BYTES` leaves no usable location, and the error says so. Falling
            // back to a default directory would let the override meet the default instance.
            Some(data_dir) => vec![Ok(data_dir.join("run"))],
            None => default_candidates(inputs),
        };
        for candidate in candidates {
            let dir = match candidate {
                Ok(dir) => dir,
                Err(cause) => {
                    causes.push(cause);
                    continue;
                }
            };
            let location = Self::at(dir, &inputs.channel, data_dir.clone());
            if location.socket.as_os_str().len() > MAX_SOCKET_PATH_BYTES {
                causes.push(format!(
                    "{} is longer than {MAX_SOCKET_PATH_BYTES} bytes",
                    location.socket.display()
                ));
                continue;
            }
            match prepare_dir(&location.dir, inputs.uid) {
                Ok(()) => return Ok(location),
                Err(cause) => causes.push(cause),
            }
        }
        Err(format!(
            "no usable bongos run directory: {}",
            causes.join("; ")
        ))
    }

    fn at(dir: PathBuf, channel: &str, data_dir: Option<PathBuf>) -> Self {
        Self {
            socket: dir.join(format!("bongos-{channel}.sock")),
            lock: dir.join(format!("bongos-{channel}.lock")),
            dir,
            data_dir,
        }
    }
}

fn default_candidates(inputs: &LocationInputs) -> Vec<Result<PathBuf, String>> {
    let mut candidates = Vec::new();
    if let Some(xdg) = &inputs.xdg_runtime_dir {
        candidates.push(runtime_dir_usable(xdg, inputs.uid).map(|()| xdg.join("bongos")));
    }
    candidates.push(Ok(inputs.tmp_dir.join(format!("bongos-{}", inputs.uid))));
    candidates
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

/// Creates `dir` with mode `0700`, or checks the one that exists: a directory, not a symlink, owned
/// by `uid`, with no group or other bits. Nothing is ever `chmod`ed.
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn set_mode(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn inputs(xdg: Option<&Path>, tmp: &Path) -> LocationInputs {
        LocationInputs {
            xdg_runtime_dir: xdg.map(Path::to_path_buf),
            tmp_dir: tmp.to_path_buf(),
            uid: nix::unistd::geteuid().as_raw(),
            channel: "stable".to_string(),
            user_data_dir_flag: None,
            env_data_dir: None,
        }
    }

    #[test]
    fn xdg_dir_used_when_private_and_owned() {
        let xdg = tempfile::tempdir().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        set_mode(xdg.path(), 0o700);
        let location = InstanceLocation::resolve(&inputs(Some(xdg.path()), tmp.path())).unwrap();
        assert_eq!(location.dir, xdg.path().join("bongos"));
        assert_eq!(location.data_dir, None);
        let mode = fs::metadata(&location.dir).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    #[test]
    fn xdg_dir_refused_when_open_to_others() {
        let xdg = tempfile::tempdir().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        set_mode(xdg.path(), 0o755);
        let location = InstanceLocation::resolve(&inputs(Some(xdg.path()), tmp.path())).unwrap();
        let uid = nix::unistd::geteuid().as_raw();
        assert_eq!(location.dir, tmp.path().join(format!("bongos-{uid}")));
        assert!(!xdg.path().join("bongos").exists());
        assert_eq!(fs::metadata(xdg.path()).unwrap().mode() & 0o777, 0o755);
    }

    #[test]
    fn over_long_socket_path_falls_back_to_next_candidate() {
        let root = tempfile::tempdir().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let xdg = root.path().join("x".repeat(120));
        DirBuilder::new().mode(0o700).create(&xdg).unwrap();
        let location = InstanceLocation::resolve(&inputs(Some(&xdg), tmp.path())).unwrap();
        let uid = nix::unistd::geteuid().as_raw();
        assert_eq!(location.dir, tmp.path().join(format!("bongos-{uid}")));
        assert!(!xdg.join("bongos").exists());
    }

    #[test]
    fn user_data_dir_flag_beats_env_and_moves_dir() {
        let xdg = tempfile::tempdir().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let flag = tempfile::tempdir().unwrap();
        let env = tempfile::tempdir().unwrap();
        set_mode(xdg.path(), 0o700);
        let mut with_env = inputs(Some(xdg.path()), tmp.path());
        with_env.env_data_dir = Some(env.path().to_path_buf());
        let only_env = InstanceLocation::resolve(&with_env).unwrap();
        assert_eq!(only_env.dir, env.path().join("run"));
        assert_eq!(only_env.data_dir.as_deref(), Some(env.path()));
        with_env.user_data_dir_flag = Some(flag.path().to_path_buf());
        let location = InstanceLocation::resolve(&with_env).unwrap();
        assert_eq!(location.dir, flag.path().join("run"));
        assert_eq!(location.data_dir.as_deref(), Some(flag.path()));
        assert_ne!(
            location.socket,
            InstanceLocation::resolve(&inputs(Some(xdg.path()), tmp.path()))
                .unwrap()
                .socket
        );
    }

    #[test]
    fn socket_and_lock_names_carry_the_channel() {
        let xdg = tempfile::tempdir().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        set_mode(xdg.path(), 0o700);
        let mut nightly = inputs(Some(xdg.path()), tmp.path());
        nightly.channel = "nightly".to_string();
        let location = InstanceLocation::resolve(&nightly).unwrap();
        assert_eq!(location.socket, location.dir.join("bongos-nightly.sock"));
        assert_eq!(location.lock, location.dir.join("bongos-nightly.lock"));
    }
}
