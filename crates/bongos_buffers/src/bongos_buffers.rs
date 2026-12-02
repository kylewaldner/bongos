//! Scratch buffers: buffers that belong to no file. This crate holds the `buffer` scratch
//! actions, their settings, their palette visibility and the registry of live scratch buffers.

pub mod actions;
pub mod registry;
pub mod settings;

pub use registry::{Origin, Scratch, ScratchAddon, ScratchBuffers};
pub use settings::ScratchBuffersSettings;

use gpui::App;

/// Declares the prefix argument of the scratch actions, registers them in every workspace and
/// keeps them hidden from the command palette while `scratch_buffers.enabled` is false. Installs
/// the scratch registry, which turns untitled editors into scratch buffers while the setting is
/// on. Call after `command_palette_hooks::init`.
pub fn init(cx: &mut App) {
    actions::init(cx);
    registry::init(cx);
}
