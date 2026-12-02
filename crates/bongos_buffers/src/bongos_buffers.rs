//! Scratch buffers: buffers that belong to no file. This crate holds the `buffer` scratch
//! actions, their settings and their palette visibility.

pub mod actions;
pub mod settings;

pub use settings::ScratchBuffersSettings;

use gpui::App;

/// Declares the prefix argument of the scratch actions, registers them in every workspace and
/// keeps them hidden from the command palette while `scratch_buffers.enabled` is false. Call
/// after `command_palette_hooks::init`.
pub fn init(cx: &mut App) {
    actions::init(cx);
}
