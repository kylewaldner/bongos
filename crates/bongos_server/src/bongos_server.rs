//! The long-lived bongos instance: one session that outlives its windows. While `server.enabled`
//! is on, the session keeps every buffer a window opened until it is killed, remembers which
//! buffers and windows were used last, and shares the projects of windows on the same folders.
//! While it is off (the default) nothing here acts, and a `--wait` open waits as it always did.

mod session;
mod settings;
mod wait;

pub use session::Session;
pub use settings::ServerSettings;
pub use wait::{
    Abort, BUSY, Finish, KEY_CONTEXT as WAIT_BUFFER_CONTEXT, NOT_WAITED, WaitBuffer, WaitRegistry,
    WaiterId, close_buffer_everywhere,
};

use gpui::App;

/// Creates the global [`Session`], which follows the `server.enabled` setting, and the
/// [`WaitRegistry`] with the `buffer` finish and abort actions.
pub fn init(cx: &mut App) {
    session::init(cx);
    wait::init(cx);
}

#[cfg(test)]
mod session_tests;
#[cfg(test)]
mod wait_tests;
