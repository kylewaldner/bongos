//! The record of `state/host.json`: which process holds a project's writer. The engine host
//! writes it and the command line reads it, so both use these types and agree on one shape. It
//! names a live writer only while its pid runs with the start time it recorded; a record naming
//! a dead pid or another start time is never live.

use std::path::{Path, PathBuf};

use bongos_core::process::{process_is, start_time};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Which kind of process holds the writer.
pub use crate::wire::HostMode;

/// The file's name in a project's state part.
pub const HOST_FILE: &str = "host.json";

/// `host.json` of the project whose state part is `state`, `None` when there is none or it does
/// not parse.
pub fn read_host_info(state: &Path) -> Option<HostInfo> {
    let bytes = std::fs::read(state.join(HOST_FILE)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Set while the writer moves to another process (the handover).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Moving {
    pub to_pid: u32,
    /// The start time of `to_pid` as the system reports it, so a reused pid is not taken for
    /// the process the writer moves to; `None` where the system reports none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_start_time: Option<u64>,
}

impl Moving {
    /// A move to the running process `pid`.
    pub fn to(pid: u32) -> Self {
        Self {
            to_pid: pid,
            to_start_time: start_time(pid),
        }
    }

    /// Whether the process the writer moves to runs now.
    pub fn is_live(&self) -> bool {
        self.is_live_by(&process_is)
    }

    /// [`Self::is_live`] as `alive` says.
    pub fn is_live_by(&self, alive: Alive<'_>) -> bool {
        alive(self.to_pid, self.to_start_time)
    }
}

/// Whether a pid runs now with a start time: [`process_is`] in the app, a fake in tests.
pub type Alive<'a> = &'a dyn Fn(u32, Option<u64>) -> bool;

/// The move in progress `host.json` records, `None` when it records none or a stale one: both
/// the writer it names and the process it moves to are dead (pid and start time checked), so
/// nobody finishes it and an opener goes to the lock as usual.
pub fn move_in_progress(info: &HostInfo) -> Option<&Moving> {
    move_in_progress_by(info, &process_is)
}

/// [`move_in_progress`] with liveness as `alive` says. A live process the writer moves to, or a
/// live writer, makes the move not stale.
pub fn move_in_progress_by<'a>(info: &'a HostInfo, alive: Alive<'_>) -> Option<&'a Moving> {
    let moving = info.moving.as_ref()?;
    (moving.is_live_by(alive) || info.is_live_by(alive)).then_some(moving)
}

/// The contents of `host.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostInfo {
    pub pid: u32,
    /// The writer's start time as the system reports it (clock ticks since boot on Linux);
    /// `None` where the system reports none.
    pub start_time: Option<u64>,
    /// The socket the writer serves, `None` when it serves none (lanes off in a window).
    pub socket: Option<PathBuf>,
    pub bongos_version: String,
    pub mode: HostMode,
    pub started: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moving: Option<Moving>,
}

impl HostInfo {
    /// The record of this process as the writer.
    pub fn this_process(
        mode: HostMode,
        socket: Option<PathBuf>,
        bongos_version: &str,
        started: DateTime<Utc>,
    ) -> Self {
        let pid = std::process::id();
        Self {
            pid,
            start_time: start_time(pid),
            socket,
            bongos_version: bongos_version.to_string(),
            mode,
            started,
            moving: None,
        }
    }

    /// Whether the process it names is running now with the start time it recorded.
    pub fn is_live(&self) -> bool {
        self.is_live_by(&process_is)
    }

    /// [`Self::is_live`] as `alive` says.
    pub fn is_live_by(&self, alive: Alive<'_>) -> bool {
        alive(self.pid, self.start_time)
    }
}

#[cfg(test)]
#[path = "host_file_tests.rs"]
mod host_file_tests;
