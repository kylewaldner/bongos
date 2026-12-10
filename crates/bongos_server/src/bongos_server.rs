//! The long-lived bongos instance: one session that outlives its windows. While `server.enabled`
//! is on, the session keeps every buffer a window opened until it is killed, remembers which
//! buffers and windows were used last, and shares the projects of windows on the same folders.
//! While it is off (the default) nothing here acts.

mod session;
mod settings;

pub use session::Session;
pub use settings::ServerSettings;

use gpui::App;

/// Creates the global [`Session`], which follows the `server.enabled` setting.
pub fn init(cx: &mut App) {
    session::init(cx);
}

#[cfg(test)]
mod session_tests;
