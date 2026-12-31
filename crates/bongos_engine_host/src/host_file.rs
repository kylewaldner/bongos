//! `state/host.json`: which process holds a project's writer, written atomically by that process
//! right after it took the writer lock. It names a live writer only while its pid runs with the
//! start time it recorded; a file naming a dead pid or another start time is never live.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use bongos_core::fs::{FileMode, WriteOptions, write_atomic_with_options};
use bongos_project_repo::Location;

pub use bongos_core::process::process_is;
pub use bongos_engine_cli::host_record::{
    Alive, HostInfo, Moving, move_in_progress, move_in_progress_by,
};

/// The file's name in a project's state part.
pub const HOST_FILE: &str = "host.json";

/// An [`Alive`] to keep: [`process_is`] unless a test injects another.
pub type ProcessCheck = Arc<dyn Fn(u32, Option<u64>) -> bool + Send + Sync>;

/// The [`ProcessCheck`] of the system: [`process_is`].
pub fn system_process_check() -> ProcessCheck {
    Arc::new(process_is)
}

/// The path of `host.json` for `location`.
pub fn host_file_path(location: &Location) -> PathBuf {
    location.state.join(HOST_FILE)
}

/// Writes `info` to `host.json` atomically: a temporary file in the same directory, flushed to
/// disk, then renamed over the old one; a failed write leaves no temporary file. An existing
/// file keeps its mode and a new one gets the umask's. Only the writer calls it, after taking
/// the lock.
pub fn write_host_file(location: &Location, info: &HostInfo) -> Result<()> {
    let path = host_file_path(location);
    let options = WriteOptions {
        mode: FileMode::KeepOrUmask,
    };
    write_atomic_with_options(&path, &serde_json::to_vec_pretty(info)?, options)
        .with_context(|| format!("writing {}", path.display()))
}

/// `host.json` of `location` as written, `None` when there is none or it cannot be read.
pub fn read_host_file(location: &Location) -> Option<HostInfo> {
    let bytes = std::fs::read(host_file_path(location)).ok()?;
    match serde_json::from_slice(&bytes) {
        Ok(info) => Some(info),
        Err(error) => {
            log::warn!("reading host.json of {}: {error}", location.id);
            None
        }
    }
}

/// `host.json` of `location` when it names a live writer.
pub fn live_host(location: &Location) -> Option<HostInfo> {
    read_host_file(location).filter(HostInfo::is_live)
}
