//! Where a project's socket lives and how the writer binds it: `<state dir>/hosts/<12 hex>.sock`
//! (short enough for the 108-byte limit of a socket path), the directory mode 0700 and the
//! socket 0600. A stale socket left by a writer that died is removed before binding.
//!
//! A state directory deep enough to push that path past the limit gets a short alias instead:
//! `/tmp/bongos-hosts-<uid>/<12 hex of the hosts directory>`, a symlink to the hosts directory
//! in a directory only this user owns and may enter (mode 0700). The socket file itself still
//! lives in the hosts directory; only the name the writer binds and clients connect to is short.

use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
pub use bongos_engine_cli::project_hex;

/// The longest socket path `bind` and `connect` accept: `sun_path` holds it and a NUL byte.
#[cfg(any(target_os = "linux", target_os = "android"))]
const MAX_SOCKET_PATH: usize = 107;
#[cfg(not(any(target_os = "linux", target_os = "android")))]
const MAX_SOCKET_PATH: usize = 103;

/// The directory of every project's socket on this machine.
pub fn default_hosts_dir() -> PathBuf {
    paths::state_dir().join("hosts")
}

/// The socket of project `project_id` in `hosts_dir`: the first 12 hex digits of the SHA-256 of
/// the id, so any id gives a short path. When `hosts_dir` itself is too long for a socket path,
/// the socket is named through the short alias of `hosts_dir` (see the module documentation).
pub fn socket_path(hosts_dir: &Path, project_id: &str) -> PathBuf {
    socket_path_in(hosts_dir, project_id, &fallback_root())
}

/// The short aliases' directory: `/tmp/bongos-hosts-<uid>`. Not `TMPDIR`, which may be as long
/// as the state directory.
fn fallback_root() -> PathBuf {
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    PathBuf::from(format!("/tmp/bongos-hosts-{uid}"))
}

fn socket_path_in(hosts_dir: &Path, project_id: &str, fallback_root: &Path) -> PathBuf {
    let name = format!("{}.sock", project_hex(project_id));
    let preferred = hosts_dir.join(&name);
    if preferred.as_os_str().len() <= MAX_SOCKET_PATH {
        preferred
    } else {
        alias_of(hosts_dir, fallback_root).join(name)
    }
}

/// The short alias of `hosts_dir` in `fallback_root`.
fn alias_of(hosts_dir: &Path, fallback_root: &Path) -> PathBuf {
    fallback_root.join(project_hex(&hosts_dir.to_string_lossy()))
}

/// The engine host's log of project `project_id` in this machine's logs folder.
pub fn default_host_log_path(project_id: &str) -> PathBuf {
    host_log_path(paths::logs_dir(), project_id)
}

/// The engine host's log of project `project_id`: `<logs_dir>/engine-host-<12 hex>.log`.
pub fn host_log_path(logs_dir: &Path, project_id: &str) -> PathBuf {
    logs_dir.join(format!("engine-host-{}.log", project_hex(project_id)))
}

/// Binds the socket of project `project_id` in `hosts_dir` (at [`socket_path`], making the short
/// alias when that path needs one) and returns it with the path clients connect to.
pub fn bind_project_socket(hosts_dir: &Path, project_id: &str) -> Result<(UnixListener, PathBuf)> {
    bind_project_socket_in(hosts_dir, project_id, &fallback_root())
}

fn bind_project_socket_in(
    hosts_dir: &Path,
    project_id: &str,
    fallback_root: &Path,
) -> Result<(UnixListener, PathBuf)> {
    let path = socket_path_in(hosts_dir, project_id, fallback_root);
    if !path.starts_with(hosts_dir) {
        make_alias(hosts_dir, fallback_root)?;
    }
    Ok((bind_socket(&path)?, path))
}

/// Makes `fallback_root` (a private directory of this user) and in it the alias of `hosts_dir`.
fn make_alias(hosts_dir: &Path, fallback_root: &Path) -> Result<()> {
    let target = std::path::absolute(hosts_dir)
        .with_context(|| format!("resolving {}", hosts_dir.display()))?;
    std::fs::create_dir_all(&target).with_context(|| format!("creating {}", target.display()))?;
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700))
        .with_context(|| format!("restricting {}", target.display()))?;
    private_dir(fallback_root)?;
    let alias = alias_of(hosts_dir, fallback_root);
    // Another writer of the same hosts directory may make the same alias at the same time.
    for _ in 0..2 {
        match std::fs::symlink_metadata(&alias) {
            Ok(meta) if meta.file_type().is_symlink() => {
                if std::fs::read_link(&alias).ok().as_deref() == Some(target.as_path()) {
                    return Ok(());
                }
                std::fs::remove_file(&alias)
                    .with_context(|| format!("removing {}", alias.display()))?;
            }
            Ok(_) => bail!("{} exists and is not a symlink", alias.display()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", alias.display()));
            }
        }
        match std::os::unix::fs::symlink(&target, &alias) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("making {}", alias.display()));
            }
        }
    }
    bail!("{} keeps changing", alias.display())
}

/// Makes `dir` with mode 0700 when absent, then checks that it is a real directory (not a
/// symlink) owned by this user, and makes it 0700 when it is not.
fn private_dir(dir: &Path) -> Result<()> {
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error).with_context(|| format!("creating {}", dir.display())),
    }
    let meta =
        std::fs::symlink_metadata(dir).with_context(|| format!("reading {}", dir.display()))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        bail!("{} is not a directory", dir.display());
    }
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    if meta.uid() != uid {
        bail!(
            "{} belongs to another user (uid {})",
            dir.display(),
            meta.uid()
        );
    }
    if meta.mode() & 0o7777 != 0o700 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("restricting {}", dir.display()))?;
    }
    Ok(())
}

/// Binds the socket at `path`. A socket file nobody answers on is a dead writer's and is
/// removed; one a live process answers on is refused.
pub fn bind_socket(path: &Path) -> Result<UnixListener> {
    let directory = path.parent().context("the socket path has no directory")?;
    std::fs::create_dir_all(directory)
        .with_context(|| format!("creating {}", directory.display()))?;
    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))
        .with_context(|| format!("restricting {}", directory.display()))?;
    if std::fs::symlink_metadata(path).is_ok() {
        if UnixStream::connect(path).is_ok() {
            bail!("another process serves {}", path.display());
        }
        log::info!("removing the stale socket {}", path.display());
        std::fs::remove_file(path).with_context(|| format!("removing {}", path.display()))?;
    }
    let listener =
        UnixListener::bind(path).with_context(|| format!("binding {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("restricting {}", path.display()))?;
    Ok(listener)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    use tempfile::TempDir;

    /// A fresh directory for the short aliases: in /tmp, since the test's own TMPDIR may be as long
    /// as a socket path may be.
    fn short_root() -> TempDir {
        tempfile::Builder::new()
            .prefix("bongos-hosts-test-")
            .tempdir_in("/tmp")
            .unwrap()
    }

    /// A hosts directory in `base` whose socket path is longer than any socket path may be.
    fn long_hosts_dir(base: &Path) -> PathBuf {
        let hosts = base.join("x".repeat(60)).join("y".repeat(60)).join("hosts");
        assert!(hosts.as_os_str().len() > MAX_SOCKET_PATH);
        hosts
    }

    #[test]
    fn a_short_hosts_dir_keeps_the_socket_in_it() {
        let root = Path::new("/fallback");
        let path = socket_path_in(Path::new("/state/hosts"), "p1", root);
        assert_eq!(
            path,
            Path::new("/state/hosts").join(format!("{}.sock", project_hex("p1")))
        );
    }

    #[test]
    fn a_long_hosts_dir_names_the_socket_through_a_short_alias() {
        let base = TempDir::new().unwrap();
        let short = short_root();
        let root = short.path().join("r");
        let hosts = long_hosts_dir(base.path());
        let path = socket_path_in(&hosts, "p1", &root);
        assert!(path.starts_with(&root), "{}", path.display());
        assert!(path.as_os_str().len() <= MAX_SOCKET_PATH);
        assert_eq!(
            path,
            socket_path_in(&hosts, "p1", &root),
            "the path is stable"
        );
        let other = base.path().join("z".repeat(120)).join("hosts");
        assert_ne!(
            path,
            socket_path_in(&other, "p1", &root),
            "each hosts dir has its own alias"
        );
        assert_ne!(path, socket_path_in(&hosts, "p2", &root));
    }

    #[test]
    fn binding_through_the_alias_puts_the_socket_in_the_hosts_dir() {
        let base = TempDir::new().unwrap();
        let short = short_root();
        let root = short.path().join("r");
        let hosts = long_hosts_dir(base.path());
        let (listener, path) = bind_project_socket_in(&hosts, "p1", &root).unwrap();
        assert!(path.starts_with(&root));
        UnixStream::connect(&path).expect("a client connects by the short path");
        let socket = hosts.join(format!("{}.sock", project_hex("p1")));
        assert!(
            std::fs::symlink_metadata(&socket).is_ok(),
            "the socket file is in the hosts dir"
        );
        let meta = std::fs::symlink_metadata(&root).unwrap();
        assert!(meta.is_dir());
        assert_eq!(meta.mode() & 0o7777, 0o700);
        assert_eq!(std::fs::metadata(&hosts).unwrap().mode() & 0o7777, 0o700);

        // A second writer of the same project is refused; a rebind after the first is gone works.
        assert!(bind_project_socket_in(&hosts, "p1", &root).is_err());
        drop(listener);
        bind_project_socket_in(&hosts, "p1", &root).expect("the stale socket is replaced");
    }

    #[test]
    fn a_symlinked_fallback_root_is_refused() {
        let base = TempDir::new().unwrap();
        let elsewhere = base.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        let short = short_root();
        let root = short.path().join("r");
        std::os::unix::fs::symlink(&elsewhere, &root).unwrap();
        let error = bind_project_socket_in(&long_hosts_dir(base.path()), "p1", &root).unwrap_err();
        assert!(
            format!("{error:#}").contains("is not a directory"),
            "{error:#}"
        );
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
    }

    #[test]
    fn a_loose_fallback_root_is_made_private_and_a_wrong_alias_is_replaced() {
        let base = TempDir::new().unwrap();
        let short = short_root();
        let root = short.path().join("r");
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        let hosts = long_hosts_dir(base.path());
        let decoy = base.path().join("decoy");
        std::fs::create_dir(&decoy).unwrap();
        std::os::unix::fs::symlink(&decoy, alias_of(&hosts, &root)).unwrap();

        let (_listener, path) = bind_project_socket_in(&hosts, "p1", &root).unwrap();
        UnixStream::connect(&path).expect("a client connects by the short path");
        assert_eq!(std::fs::metadata(&root).unwrap().mode() & 0o7777, 0o700);
        assert_eq!(std::fs::read_link(alias_of(&hosts, &root)).unwrap(), hosts);
        assert_eq!(std::fs::read_dir(&decoy).unwrap().count(), 0);
    }
}
