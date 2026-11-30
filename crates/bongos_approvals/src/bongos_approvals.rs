//! Keeps jobs away from what approvals depend on.
//!
//! Every process registers the locations no job may write ([`bongos_confine::protected`]): each
//! recorded project's run state and repository, the engine host sockets' directory and the
//! approval keys' directory. The list is computed again whenever the per-machine record of
//! project locations changes; a record that cannot be read keeps the last list.
//!
//! While `approval_integrity.enforce` is on, the sockets a job could reach the user's session
//! through are hidden from sandboxed jobs ([`sandbox::hidden`]): the engine host sockets'
//! directory, the session bus and the keyring's directory. Turning it off hides nothing again.
//!
//! The lists come from pure functions of their inputs ([`protected_locations`],
//! [`hidden_paths`]); [`init`] and [`watch`] feed them this process's real values.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bongos_confine::protected::{self, ProtectedKind, ProtectedLocation};
use bongos_project_repo::{Location, RepositoryLocations};
use fs::Fs;
use futures::StreamExt as _;
use gpui::{App, AppContext as _};
use settings::{RegisterSetting, Settings, SettingsContent, SettingsStore};

pub mod approvers;
pub mod grants;
pub mod keys;
pub mod pairing;
pub mod verify_view;
pub mod window;

#[cfg(test)]
mod approvers_tests;
#[cfg(test)]
mod grants_tests;
#[cfg(test)]
mod pairing_tests;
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

/// The `approval_integrity` settings this crate reads.
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct ApprovalIntegritySettings {
    /// Whether approvals are enforced; while on, session sockets are hidden from jobs.
    pub enforce: bool,
}

impl Settings for ApprovalIntegritySettings {
    fn from_settings(content: &SettingsContent) -> Self {
        Self {
            enforce: content
                .approval_integrity
                .as_ref()
                .and_then(|settings| settings.enforce)
                .unwrap_or(false),
        }
    }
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

/// The paths hidden from sandboxed jobs. Nothing while `enforce` is off. Otherwise the hosts
/// directory below `state_dir`; the session bus, by the path of a `unix:path=` entry of
/// `session_bus_address`, else `bus` in `runtime_dir`; and `keyring` in `runtime_dir`. With no
/// `runtime_dir` only the hosts directory and a bus named by its path are hidden.
pub fn hidden_paths(
    state_dir: &Path,
    session_bus_address: Option<&str>,
    runtime_dir: Option<&Path>,
    enforce: bool,
) -> Vec<PathBuf> {
    if !enforce {
        return Vec::new();
    }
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

    /// Reads the record and replaces the protected locations.
    fn refresh_protected(&self) {
        let record = RepositoryLocations::load(&self.record);
        let list = protected_after_read(
            record.as_ref().map(|record| record.locations()),
            &protected::current(),
            &self.state,
            &self.data,
        );
        protected::set(list);
    }

    /// Replaces the hidden paths for `enforce`, making the hosts directory when it is hidden.
    fn apply_hidden(&self, enforce: bool) {
        let bus = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok();
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from);
        let hidden = hidden_paths(&self.state, bus.as_deref(), runtime.as_deref(), enforce);
        if enforce && let Err(error) = make_private_dir(&hosts_dir(&self.state)) {
            log::error!("approvals: cannot make the engine host sockets' directory: {error}");
        }
        sandbox::hidden::set(hidden);
    }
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

/// Makes the approvals directory, registers this process's protected locations from the record
/// of project locations, and registers the trusted approvers file as what approvals are
/// verified against ([`register_verifiers`]). Runs in every process, windows and the headless
/// engine host alike, once the data directory is known and before any project opens; nothing
/// is hidden until [`watch`] reads the settings.
pub fn init() {
    let dirs = Dirs::of_process();
    if let Err(error) = make_private_dir(&approvals_dir(&dirs.data)) {
        log::error!(
            "approvals: cannot make {}: {error}",
            approvals_dir(&dirs.data).display()
        );
    }
    dirs.refresh_protected();
    register_verifiers(&dirs.data);
}

/// Makes the trusted approvers file below `data_dir` the source every project of this process
/// verifies approvals against: at the landing check, and in a host, a window's signed approval.
/// It needs no key: a process with no signer (the headless engine host) verifies through it.
pub fn register_verifiers(data_dir: &Path) {
    bongos_project_repo::ApprovalVerifiers::set(Arc::new(approvers::LiveApprovers::new(
        approvals_dir(data_dir),
    )));
}

/// Keeps the lists current in a running app: the protected locations whenever the record of
/// project locations changes, the hidden paths whenever `approval_integrity.enforce` changes.
/// Needs the settings store and the global [`Fs`].
pub fn watch(cx: &mut App) {
    let dirs = Arc::new(Dirs::of_process());

    let mut enforce = ApprovalIntegritySettings::get_global(cx).enforce;
    dirs.apply_hidden(enforce);
    let settings_dirs = dirs.clone();
    cx.observe_global::<SettingsStore>(move |cx| {
        let now = ApprovalIntegritySettings::get_global(cx).enforce;
        if now != enforce {
            enforce = now;
            settings_dirs.apply_hidden(now);
        }
    })
    .detach();

    let fs = <dyn Fs>::global(cx);
    cx.background_spawn(async move {
        if let Err(error) = std::fs::create_dir_all(&dirs.state) {
            log::error!("approvals: cannot watch {}: {error}", dirs.state.display());
            return;
        }
        let (mut events, _watcher) = fs.watch(&dirs.state, Duration::from_millis(100)).await;
        // A change between `init` and the watch starting is caught by reading once now.
        dirs.refresh_protected();
        let record_name = dirs.record.file_name();
        while let Some(batch) = events.next().await {
            if batch
                .iter()
                .any(|event| event.path.file_name() == record_name || event.path == dirs.state)
            {
                dirs.refresh_protected();
            }
        }
    })
    .detach();
}
