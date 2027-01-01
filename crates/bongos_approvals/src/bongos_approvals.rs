//! Keeps jobs away from what approvals depend on.
//!
//! Every process registers the locations no job may write ([`bongos_confine::protected`]): each
//! recorded project's run state and repository, the engine host sockets' directory and the
//! approval keys' directory. The list is computed again whenever the per-machine record of
//! project locations changes; a record that cannot be read keeps the last list.
//!
//! The sockets a job could reach the user's session
//! through are hidden from sandboxed jobs ([`sandbox::hidden`]): the engine host sockets'
//! directory, the session bus and the keyring's directory.
//!
//! The lists come from pure functions of their inputs ([`protected_locations`],
//! [`hidden_paths`]); [`init`] and [`watch`] feed them this process's real values.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bongos_confine::protected::{ProtectedKind, ProtectedLocation, ProtectedLocations};
use bongos_project_repo::{Location, RepositoryLocations};
use fs::Fs;
use futures::StreamExt as _;
use gpui::{App, AppContext as _};
use settings::{SettingsContent, SettingsStore};

pub mod approvers;
pub mod change_pairing;
pub mod grants;
pub mod keys;
pub mod pairing;
pub mod person_command;
pub mod project_sources;
pub mod verify_view;
pub mod window;

pub use change_pairing::{PairingTerminal, StdioTerminal, TerminalPairing};

#[cfg(test)]
mod approvers_tests;
#[cfg(test)]
mod change_pairing_tests;
#[cfg(test)]
mod grants_tests;
#[cfg(test)]
mod pairing_tests;
#[cfg(test)]
mod person_command_tests;
#[cfg(test)]
mod project_sources_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod window_tests;

/// The name of the lock file in the approvals directory that serializes key creation and
/// changes to the trusted approvers file.
pub const KEYS_LOCK: &str = "keys.lock";

/// Takes the exclusive lock on [`KEYS_LOCK`] in `approvals_dir`, making the directory first.
/// Blocks until the lock is free; it is held until the returned file is dropped, and the
/// operating system releases it if the holder exits.
pub(crate) fn lock_keys(approvals_dir: &Path) -> std::io::Result<std::fs::File> {
    make_private_dir(approvals_dir)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(approvals_dir.join(KEYS_LOCK))?;
    file.lock()?;
    Ok(file)
}

/// Replaces `path` with `contents`: written to a temporary file in the same directory, synced,
/// renamed over `path`, then the directory synced. Owner-only on unix.
pub(crate) fn write_atomically(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    let dir = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "the path has no directory",
        )
    })?;
    std::fs::create_dir_all(dir)?;
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(
        ".tmp-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let temp = dir.join(name);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let written = (|| {
        let mut file = options.open(&temp)?;
        file.write_all(contents)?;
        file.sync_all()?;
        std::fs::rename(&temp, path)
    })();
    if let Err(error) = written {
        std::fs::remove_file(&temp).ok();
        return Err(error);
    }
    std::fs::File::open(dir)?.sync_all()
}

/// Whether `content` still sets `approval_integrity.enforce`, a removed setting: signed
/// approvals are always enforced and the value is ignored.
pub fn sets_removed_enforce(content: &SettingsContent) -> bool {
    content
        .approval_integrity
        .as_ref()
        .is_some_and(|settings| settings.enforce.is_some())
}

/// Logs a warning when `content` still sets the removed `approval_integrity.enforce`. Returns
/// whether it did.
pub fn warn_about_ignored_enforce(content: &SettingsContent) -> bool {
    let present = sets_removed_enforce(content);
    if present {
        log::warn!(
            "settings: `approval_integrity.enforce` is ignored; signed approvals are always enforced. Remove it from your settings file."
        );
    }
    present
}

/// The directory of the engine host sockets below the per-machine state directory.
pub fn hosts_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("hosts")
}

/// The directory of the approval keys below the data directory.
pub fn approvals_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("approvals")
}

/// The locations no job may write: each of `locations`' run state and repository, the hosts
/// directory below `state_dir` and the approvals directory below `data_dir`.
pub fn protected_locations(
    locations: &[Location],
    state_dir: &Path,
    data_dir: &Path,
) -> Vec<ProtectedLocation> {
    let mut list = Vec::new();
    for location in locations {
        list.push(ProtectedLocation {
            path: location.state.clone(),
            kind: ProtectedKind::RunState,
        });
        list.push(ProtectedLocation {
            path: location.repository.clone(),
            kind: ProtectedKind::Master,
        });
    }
    list.push(ProtectedLocation {
        path: hosts_dir(state_dir),
        kind: ProtectedKind::HostSocket,
    });
    list.push(ProtectedLocation {
        path: approvals_dir(data_dir),
        kind: ProtectedKind::Approvals,
    });
    list.dedup();
    list
}

/// The protected list after reading the record: its locations when it was read; otherwise the
/// error is logged and `last` is kept (with the hosts and approvals directories, should it lack
/// them), so a failed read never shrinks the list.
pub fn protected_after_read<E: std::fmt::Display>(
    record: Result<&[Location], E>,
    last: &[ProtectedLocation],
    state_dir: &Path,
    data_dir: &Path,
) -> Vec<ProtectedLocation> {
    match record {
        Ok(locations) => protected_locations(locations, state_dir, data_dir),
        Err(error) => {
            log::error!(
                "approvals: keeping the protected locations, the record of project locations cannot be read: {error}"
            );
            let mut list = last.to_vec();
            for base in protected_locations(&[], state_dir, data_dir) {
                if !list.contains(&base) {
                    list.push(base);
                }
            }
            list
        }
    }
}

/// The paths hidden from sandboxed jobs: the hosts directory below `state_dir`; the session bus, by the path of a `unix:path=` entry of
/// `session_bus_address`, else `bus` in `runtime_dir`; and `keyring` in `runtime_dir`. With no
/// `runtime_dir` only the hosts directory and a bus named by its path are hidden.
pub fn hidden_paths(
    state_dir: &Path,
    session_bus_address: Option<&str>,
    runtime_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let mut paths = vec![hosts_dir(state_dir)];
    let bus_paths = session_bus_address.map(bus_paths).unwrap_or_default();
    if bus_paths.is_empty() {
        paths.extend(runtime_dir.map(|dir| dir.join("bus")));
    } else {
        paths.extend(bus_paths);
    }
    paths.extend(runtime_dir.map(|dir| dir.join("keyring")));
    paths.dedup();
    paths
}

/// The socket paths of the `unix:path=` entries of a D-Bus address.
fn bus_paths(address: &str) -> Vec<PathBuf> {
    address
        .split(';')
        .filter_map(|entry| entry.trim().strip_prefix("unix:"))
        .filter_map(|options| {
            options
                .split(',')
                .find_map(|option| option.strip_prefix("path="))
        })
        .filter(|path| !path.is_empty())
        .map(|path| PathBuf::from(unescape(path)))
        .collect()
}

/// Decodes the `%xx` escapes of a D-Bus address value.
fn unescape(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && let Some(hex) = value.get(index + 1..index + 3)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// This process's directories.
struct Dirs {
    state: PathBuf,
    data: PathBuf,
    record: PathBuf,
}

impl Dirs {
    fn of_process() -> Self {
        Self {
            state: paths::state_dir().clone(),
            data: paths::data_dir().clone(),
            record: RepositoryLocations::default_path(),
        }
    }

    /// Reads the record and replaces the protected locations of `protected`.
    fn refresh_protected(&self, protected: &ProtectedLocations) {
        let record = RepositoryLocations::load(&self.record);
        let list = protected_after_read(
            record.as_ref().map(|record| record.locations()),
            &protected.current(),
            &self.state,
            &self.data,
        );
        protected.set(list);
    }

    /// Replaces the hidden paths, making the hosts directory.
    fn apply_hidden(&self) {
        let bus = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok();
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from);
        let hidden = hidden_paths(&self.state, bus.as_deref(), runtime.as_deref());
        if let Err(error) = make_private_dir(&hosts_dir(&self.state)) {
            log::error!("approvals: cannot make the engine host sockets' directory: {error}");
        }
        sandbox::hidden::set(hidden);
    }
}

/// Warns once per appearance when the user's settings file sets the removed enforce setting.
fn check_removed_enforce(cx: &App, warned: &mut bool) {
    let user = cx.global::<SettingsStore>().raw_user_settings();
    let now = user.is_some_and(|user| sets_removed_enforce(&user.content));
    if now && !*warned {
        user.map(|user| warn_about_ignored_enforce(&user.content));
    }
    *warned = now;
}

/// Makes `dir` (and its parents), owner-only on unix.
fn make_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Makes the approvals directory, registers the protected locations of `hooks` from the record
/// of project locations, and registers the trusted approvers file as what approvals are
/// verified against ([`register_verifiers`]). Runs in every process, windows and the headless
/// engine host alike, once the data directory is known and before any project opens; nothing
/// is hidden until [`watch`] reads the settings.
pub fn init(hooks: &Arc<bongos_project_repo::ProjectHooks>) {
    let dirs = Dirs::of_process();
    if let Err(error) = make_private_dir(&approvals_dir(&dirs.data)) {
        log::error!(
            "approvals: cannot make {}: {error}",
            approvals_dir(&dirs.data).display()
        );
    }
    dirs.refresh_protected(&hooks.protected_locations);
    register_verifiers(&dirs.data, hooks);
}

/// Makes the trusted approvers file below `data_dir` the source every project of `hooks`
/// verifies approvals against: at the landing check, and in a host, a window's signed approval.
/// It needs no key: a process with no signer (the headless engine host) verifies through it.
pub fn register_verifiers(data_dir: &Path, hooks: &bongos_project_repo::ProjectHooks) {
    hooks
        .approval_verifiers
        .set(Arc::new(approvers::LiveApprovers::new(approvals_dir(
            data_dir,
        ))));
}

/// Keeps the lists current in a running app: the protected locations whenever the record of
/// project locations changes. The hidden paths are set once; a leftover `approval_integrity.enforce`
/// in the user's settings is warned about and ignored.
/// Needs the settings store and the global [`Fs`].
pub fn watch(cx: &mut App) {
    let dirs = Arc::new(Dirs::of_process());
    let protected = bongos_project_repo::project_hooks_or_install(cx)
        .protected_locations
        .clone();

    dirs.apply_hidden();
    let mut warned = false;
    check_removed_enforce(cx, &mut warned);
    cx.observe_global::<SettingsStore>(move |cx| check_removed_enforce(cx, &mut warned))
        .detach();

    let fs = <dyn Fs>::global(cx);
    cx.background_spawn(async move {
        if let Err(error) = std::fs::create_dir_all(&dirs.state) {
            log::error!("approvals: cannot watch {}: {error}", dirs.state.display());
            return;
        }
        let (mut events, _watcher) = fs.watch(&dirs.state, Duration::from_millis(100)).await;
        // A change between `init` and the watch starting is caught by reading once now.
        dirs.refresh_protected(&protected);
        let record_name = dirs.record.file_name();
        while let Some(batch) = events.next().await {
            if batch
                .iter()
                .any(|event| event.path.file_name() == record_name || event.path == dirs.state)
            {
                dirs.refresh_protected(&protected);
            }
        }
    })
    .detach();
}
