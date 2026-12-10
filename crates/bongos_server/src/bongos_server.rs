//! The long-lived bongos instance: one session that outlives its windows. While `server.enabled`
//! is on, the session keeps every buffer a window opened until it is killed, remembers which
//! buffers and windows were used last, and shares the projects of windows on the same folders.
//! It also keeps a recovery file for every unsaved buffer it holds, and quits on `SIGTERM` or
//! `SIGHUP` without losing one, and outlives its last window ([`survival`]). While it is off (the
//! default) nothing here acts, and a `--wait` open waits as it always did. The [`windows`] commands
//! open another window on the same project and close windows without asking about unsaved buffers.
//! [`quit::Quit`] lists what quitting would lose and asks once about all of it.

mod kill;
pub mod quit;
mod recovery;
mod session;
mod settings;
mod signals;
pub mod survival;
mod wait;
pub mod windows;

pub use kill::{CANCEL_KEY, DISCARD_KEY, Kill, SAVE_KEY};
pub use quit::{Quit, QuitHost};
pub use recovery::{DataDir, RECOVERY_DEBOUNCE, RecoveryRecord, RecoveryStore, recovery_file};
pub use session::Session;
pub use settings::ServerSettings;
pub use signals::{Signal, SignalSource};
pub use survival::ensure_window;
pub use wait::{
    Abort, BUSY, Finish, KEY_CONTEXT as WAIT_BUFFER_CONTEXT, NOT_WAITED, WaitBuffer, WaitRegistry,
    WaiterId, close_buffer_everywhere,
};

use gpui::App;

/// Creates the global [`Session`], which follows the `server.enabled` setting, its
/// [`RecoveryStore`] under the app's data directory, the signal handling, and the
/// [`WaitRegistry`] with the `buffer` finish and abort actions, the `buffer` kill action and the
/// `window` actions.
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
    wait::init(cx);
    kill::init(cx);
    survival::init(cx);
    windows::init(cx);
    quit::init(cx);
    if let Some(hooks) = signal_hooks {
        signals::init(hooks, cx);
    }
}

#[cfg(test)]
mod kill_tests;
#[cfg(test)]
mod quit_tests;
#[cfg(test)]
mod recovery_tests;
#[cfg(test)]
mod session_tests;
#[cfg(test)]
mod signals_tests;
#[cfg(test)]
mod survival_tests;
#[cfg(test)]
mod wait_tests;
#[cfg(test)]
mod windows_tests;
