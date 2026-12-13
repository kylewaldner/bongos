//! Paths that sandboxed jobs must not reach, such as a credential store's
//! directory or the user's session bus socket.
//!
//! The set is process-wide: [`set`] replaces it and every [`crate::Sandbox::wrap`]
//! reads one [`current`] snapshot, so a command is built against a single,
//! consistent list even if the set changes while it is being wrapped.
//!
//! On Linux each hidden path that exists is mounted over after every other
//! bind: a directory with an empty tmpfs, any other file (a socket) with
//! `/dev/null`. A missing path is skipped. A path that vanishes between that
//! check and the launch makes `bwrap` fail the start (the mount needs the
//! path, and a read-only root can't recreate it; a writable root gets it
//! recreated empty under the mount), so the job never runs with the path
//! visible. On macOS each hidden
//! path gets a Seatbelt rule that denies connecting to a Unix socket at or
//! under it.
//!
//! The session bus: a `unix:path=` bus address is hidden when the caller puts
//! that path in the set (with `DBUS_SESSION_BUS_ADDRESS` unset the bus is
//! `$XDG_RUNTIME_DIR/bus`, which the caller supplies the same way). An abstract
//! address (`unix:abstract=`) has no path a mount can cover, so while the set
//! is non-empty a job that keeps the host network namespace is refused, and a
//! job in its own network namespace (where the host's abstract sockets are
//! unreachable) starts with `DBUS_SESSION_BUS_ADDRESS` removed from its
//! environment. With nothing hidden the bus is left alone.
//!
//! The workflow program-node tests that run under the real sandbox (the `wait`
//! built-in's sandboxed condition tests, including the `gh` condition, and the
//! program runner's real-sandbox tests) pass unchanged with a temporary hosts
//! directory and the session bus path hidden; they needed nothing from either.
//! A sandboxed command's environment is only the variables the runner names
//! (`HOME`, `LANG`, `PATH`, `PWD`, `TMPDIR` and the node's own), `gh` gets its
//! credentials from the `GH_TOKEN`/`GITHUB_TOKEN` family of variables the
//! runner passes for the task's host, and nothing in those commands reads the
//! session bus, the keyring or a hosts file.

use std::path::PathBuf;
use std::sync::{PoisonError, RwLock};

static HIDDEN: RwLock<Vec<PathBuf>> = RwLock::new(Vec::new());

/// Replace the set of hidden paths. Commands wrapped after this call use the
/// new set; commands already wrapped keep the set they were built with.
pub fn set(paths: Vec<PathBuf>) {
    *HIDDEN.write().unwrap_or_else(PoisonError::into_inner) = paths;
}

/// A snapshot of the current set of hidden paths.
pub fn current() -> Vec<PathBuf> {
    HIDDEN
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// The environment variable that names the session bus.
#[cfg(target_os = "linux")]
pub(crate) const SESSION_BUS_VAR: &str = "DBUS_SESSION_BUS_ADDRESS";

/// The refusal for a job that would keep reaching an abstract session bus.
#[cfg(target_os = "linux")]
pub(crate) const ABSTRACT_BUS_REFUSAL: &str =
    "the session bus is an abstract socket and cannot be hidden from a job with network access";

/// Whether a D-Bus address names an abstract Unix socket. An address may list
/// several `;`-separated entries, each `transport:key=value,...`; any abstract
/// entry counts, since a client may fall back to it.
#[cfg(target_os = "linux")]
pub(crate) fn is_abstract_bus_address(address: &str) -> bool {
    address.split(';').any(|entry| {
        entry.trim().strip_prefix("unix:").is_some_and(|options| {
            options
                .split(',')
                .any(|option| option.starts_with("abstract="))
        })
    })
}

/// Serializes the tests that change the process-wide set.
#[cfg(all(test, target_os = "linux"))]
pub(crate) static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn abstract_bus_addresses_are_recognized() {
        assert!(is_abstract_bus_address(
            "unix:abstract=/tmp/dbus-AbC,guid=0123"
        ));
        assert!(is_abstract_bus_address(
            "unix:path=/run/user/1/bus;unix:abstract=/tmp/dbus-x"
        ));
        assert!(!is_abstract_bus_address("unix:path=/run/user/1/bus"));
        assert!(!is_abstract_bus_address(""));
    }
}
