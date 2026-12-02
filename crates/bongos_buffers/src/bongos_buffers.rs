//! Scratch buffers: buffers that belong to no file. This crate holds the `buffer` scratch
//! actions and their commands, their settings, their palette visibility, the registry of live
//! scratch buffers, their rows in the buffer switcher and saving one to a file.

pub mod actions;
pub mod commands;
pub mod registry;
pub mod save;
pub mod settings;
pub mod switcher;

pub use registry::{Origin, Scratch, ScratchAddon, ScratchBuffers};
pub use settings::ScratchBuffersSettings;

use gpui::App;

/// Declares the prefix argument of the scratch actions, registers them in every workspace and
/// keeps them hidden from the command palette while `scratch_buffers.enabled` is false. Installs
/// the scratch registry, which turns untitled editors into scratch buffers while the setting is
/// on, and adds the scratch buffers to the buffer switcher. Call after `command_palette_hooks::init`.
pub fn init(cx: &mut App) {
    actions::init(cx);
    registry::init(cx);
    save::init(cx);
    switcher::init(cx);
}
