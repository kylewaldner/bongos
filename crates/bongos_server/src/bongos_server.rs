//! The long-lived bongos instance: one session that outlives its windows. While `server.enabled`
//! is on, the session keeps every buffer a window opened until it is killed, remembers which
//! buffers and windows were used last, and shares the projects of windows on the same folders.
//! It also keeps a recovery file for every unsaved buffer it holds, and quits on `SIGTERM` or
//! `SIGHUP` without losing one, and outlives its last window ([`survival`]). While it is off (the
//! default) nothing here acts, and a `--wait` open waits as it always did. The [`windows`] commands
//! open another window on the same project and close windows without asking about unsaved buffers.
//! [`quit::Quit`] lists what quitting would lose and asks once about all of it. The [`tray`] icon
//! offers New Window and Quit while the server runs, on Linux.

mod kill;
mod login;
pub mod quit;
mod recovery;
mod session;
mod settings;
mod signals;
pub mod survival;
pub mod tray;
mod wait;
pub mod windows;

pub use kill::{CANCEL_KEY, DISCARD_KEY, Kill, SAVE_KEY};
pub use login::{
    LOGIN_OFFERED_KEY, LOGIN_QUESTION, LoginConfig, LoginHost, Platform, SystemLoginHost,
    Systemctl, ToggleStartAtLogin, offer_login_at_first_window, set_login,
    set_setup as set_login_setup, state_text as login_state_text, toggle_login,
};
pub use quit::{Quit, QuitHost};
pub use recovery::{
    AskRecovery, DataDir, Leftovers, RECOVERY_DEBOUNCE, RecoveryQuestion, RecoveryRecord,
    RecoveryStore, offer_recovery, offer_recovery_at_first_window, recovery_file,
    set_aside_leftovers,
};
pub use session::Session;
pub use settings::ServerSettings;
pub use signals::{Signal, SignalSource};
pub use survival::ensure_window;
pub use tray::{TrayHost, TrayItem, TrayState};
pub use wait::{
    Abort, BUSY, Finish, KEY_CONTEXT as WAIT_BUFFER_CONTEXT, NOT_WAITED, WaitBuffer, WaitRegistry,
    WaiterId, close_buffer_everywhere,
};

use gpui::App;

/// Creates the global [`Session`], which follows the `server.enabled` setting, its
/// [`RecoveryStore`] under the app's data directory, the signal handling, and the
/// [`WaitRegistry`] with the `buffer` finish and abort actions, the `buffer` kill action and the
/// `window` actions, and the tray icon where the desktop has a tray.
pub fn init(cx: &mut App) {
    init_with(
        DataDir::App,
        signals::SignalHooks::system(),
        tray::system_host(),
        cx,
    );
}

pub(crate) fn init_with(
    data_dir: DataDir,
    signal_hooks: Option<signals::SignalHooks>,
    tray_host: Option<std::rc::Rc<dyn TrayHost>>,
    cx: &mut App,
) {
    recovery::init(data_dir, cx);
    session::init(cx);
    wait::init(cx);
    kill::init(cx);
    survival::init(cx);
    windows::init(cx);
    quit::init(cx);
    login::init(cx);
    if let Some(hooks) = signal_hooks {
        signals::init(hooks, cx);
    }
    if let Some(host) = tray_host {
        tray::init(host, cx);
    }
}

/// What tests of other crates drive the server through.
#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use gpui::App;

    use crate::{DataDir, Signal};

    /// Points the recovery files at `data_dir` instead of the app's data directory, with a fresh
    /// store in place of the one [`crate::init`] made.
    pub fn use_data_dir(data_dir: DataDir, cx: &mut App) {
        crate::recovery::init(data_dir, cx);
    }

    /// Hands `signal` to the server as the signal thread does.
    pub fn deliver_signal(signal: Signal, cx: &App) {
        crate::signals::deliver(signal, cx);
    }
}

#[cfg(test)]
mod kill_tests;
#[cfg(test)]
mod login_tests;
#[cfg(test)]
mod offer_tests;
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
mod tray_tests;
#[cfg(test)]
mod wait_tests;
#[cfg(test)]
mod windows_tests;
