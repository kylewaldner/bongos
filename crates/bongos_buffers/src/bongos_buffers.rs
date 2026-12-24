//! Scratch buffers: buffers that belong to no file. This crate holds the `buffer` scratch
//! actions and their commands, their settings, their palette visibility, the registry of live
//! scratch buffers, their rows in the buffer switcher, saving one to a file, the notice that
//! quitting discards their text, and the interface ([`api`]) other features use to put output in
//! a named scratch buffer. It also kills buffers of the live buffer registry ([`kill`]) and keeps
//! hidden buffers within their limits ([`limit`]).

pub mod actions;
pub mod api;
pub mod append;
pub mod commands;
pub mod kill;
pub mod kinds;
pub mod limit;
pub mod quit;
pub mod registry;
pub mod restore;
pub mod save;
pub mod settings;
pub mod side;
pub mod switcher;

#[cfg(test)]
#[path = "terminal_buffer_tests.rs"]
mod terminal_buffer_tests;

pub use quit::{announce_quit, quit_notice};
pub use registry::{Origin, Scratch, ScratchAddon, ScratchBuffers};
pub use settings::ScratchBuffersSettings;

use gpui::App;

/// Declares the prefix argument of the scratch actions, registers them in every workspace and
/// keeps them hidden from the command palette while `scratch_buffers.enabled` is false. Installs
/// the scratch registry, which turns untitled editors into scratch buffers while the setting is
/// on, adds the scratch buffers to the buffer switcher and logs the quit notice when the app
/// quits. Installs `buffer: kill buffer` as the live buffer registry's kill handler and runs the
/// hidden buffer limits after each buffer switch. Saves the hidden buffers and restores them at the
/// next start ([`restore`]). Call after
/// `command_palette_hooks::init` and `bongos_buffers_core::init`.
pub fn init(cx: &mut App) {
    actions::init(cx);
    registry::init(cx);
    save::init(cx);
    quit::init(cx);
    switcher::init(cx);
    side::init(cx);
    kill::init(cx);
    kinds::file::init(cx);
    kinds::scratch::init(cx);
    kinds::item::init(cx);
    limit::init(cx);
    restore::init(cx);
}
