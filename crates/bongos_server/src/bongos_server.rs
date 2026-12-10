//! The long-lived bongos instance: one session that outlives its windows. While `server.enabled`
//! is on, the session keeps every buffer a window opened until it is killed, remembers which
//! buffers and windows were used last, and shares the projects of windows on the same folders.
//! It also keeps a recovery file for every unsaved buffer it holds, and quits on `SIGTERM` or
//! `SIGHUP` without losing one. While it is off (the default) nothing here acts.

mod recovery;
mod session;
mod settings;
mod signals;

pub use recovery::{DataDir, RECOVERY_DEBOUNCE, RecoveryRecord, RecoveryStore, recovery_file};
pub use session::Session;
pub use settings::ServerSettings;
pub use signals::{Signal, SignalSource};

use gpui::App;

/// Creates the global [`Session`], which follows the `server.enabled` setting, its
/// [`RecoveryStore`] under the app's data directory, and the signal handling.
pub fn init(cx: &mut App) {
    init_with(DataDir::App, signals::SignalHooks::system(), cx);
}

pub(crate) fn init_with(
    data_dir: DataDir,
    signal_hooks: Option<signals::SignalHooks>,
    cx: &mut App,
) {
    recovery::init(data_dir, cx);
    session::init(cx);
    if let Some(hooks) = signal_hooks {
        signals::init(hooks, cx);
    }
}

#[cfg(test)]
mod recovery_tests;
#[cfg(test)]
mod session_tests;
#[cfg(test)]
mod signals_tests;
