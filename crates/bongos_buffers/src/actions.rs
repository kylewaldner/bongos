//! The `buffer` actions. The scratch ones are hidden from the command palette while
//! `scratch_buffers.enabled` is false, and each handler (see [`crate::commands`]) then only echoes.
//! [`KillBuffer`] (see [`crate::kill`]) is always shown.

use std::any::TypeId;

use bongos_emacs::prefix_arg::{Meaning, declare};
use command_palette_hooks::FeatureGate;
use gpui::{App, actions};
use settings::Settings as _;
use workspace::Workspace;

use crate::{ScratchBuffersSettings, commands, kill};

actions!(
    buffer,
    [
        /// Opens the scratch buffer.
        Scratch,
        /// Opens a new scratch buffer.
        NewScratch,
        /// Switches the buffer to fundamental mode.
        FundamentalMode,
        /// Switches the buffer between read-only and editable.
        ToggleReadOnly,
        /// Kills the active buffer: closes it in every window, after asking when that would lose
        /// unsaved changes or a running process.
        KillBuffer,
    ]
);

/// What the echo area says while `scratch_buffers.enabled` is false.
pub const OFF_MESSAGE: &str = "Scratch buffers are off (scratch_buffers.enabled)";

/// The actions that read a prefix argument.
pub const READS: [&str; 1] = ["buffer::Scratch"];

/// The actions that have no use for a prefix argument.
pub const IGNORED: [&str; 3] = [
    "buffer::NewScratch",
    "buffer::FundamentalMode",
    "buffer::ToggleReadOnly",
];

/// The name of the kill action, which has no use for a prefix argument and is never hidden.
pub const KILL_BUFFER: &str = "buffer::KillBuffer";

/// Every scratch action, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    vec![
        TypeId::of::<Scratch>(),
        TypeId::of::<NewScratch>(),
        TypeId::of::<FundamentalMode>(),
        TypeId::of::<ToggleReadOnly>(),
    ]
}

/// Declares the prefix argument of every action, registers the handlers of every workspace and
/// syncs the command palette with `scratch_buffers.enabled`.
pub fn init(cx: &mut App) {
    for name in READS {
        declare(cx, name, Meaning::Reads);
    }
    for name in IGNORED {
        declare(cx, name, Meaning::Ignored);
    }
    declare(cx, KILL_BUFFER, Meaning::Ignored);
    cx.observe_new(|workspace: &mut Workspace, _, _| register(workspace))
        .detach();
    palette_gate().install(cx);
}

/// The palette gate of the scratch actions: shown while `scratch_buffers.enabled` is true and
/// hidden while it is false.
fn palette_gate() -> FeatureGate {
    FeatureGate::new("scratch-buffers", action_types(), scratch_buffers_enabled)
}

fn scratch_buffers_enabled(cx: &App) -> bool {
    ScratchBuffersSettings::get_global(cx).enabled
}

fn register(workspace: &mut Workspace) {
    commands::register(workspace);
    kill::register(workspace);
}

#[cfg(test)]
#[path = "actions_tests.rs"]
mod tests;
