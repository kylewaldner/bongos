//! The scratch `buffer` actions. They are hidden from the command palette while
//! `scratch_buffers.enabled` is false; until the commands exist each handler only echoes.

use std::any::TypeId;

use bongos_emacs::prefix_arg::{Meaning, declare};
use command_palette_hooks::CommandPaletteFilter;
use gpui::{Action, App, Context, Window, actions};
use settings::{Settings as _, SettingsStore};
use workspace::{MinibufferMessageKind, MinibufferRouting, Workspace};

use crate::ScratchBuffersSettings;

actions!(
    buffer,
    [
        /// Opens the scratch buffer.
        Scratch,
        /// Opens a new scratch buffer.
        NewScratch,
        /// Switches the buffer to fundamental mode.
        FundamentalMode,
        /// Kills the scratch buffer.
        KillScratch,
        /// Switches the buffer between read-only and editable.
        ToggleReadOnly,
    ]
);

/// What the echo area says while `scratch_buffers.enabled` is false.
pub const OFF_MESSAGE: &str = "Scratch buffers are off (scratch_buffers.enabled)";

/// What the echo area says while the commands are on but not built yet.
pub const NOT_AVAILABLE_MESSAGE: &str = "Scratch buffers are not available yet.";

/// The actions that read a prefix argument.
pub const READS: [&str; 1] = ["buffer::Scratch"];

/// The actions that have no use for a prefix argument.
pub const IGNORED: [&str; 4] = [
    "buffer::NewScratch",
    "buffer::FundamentalMode",
    "buffer::KillScratch",
    "buffer::ToggleReadOnly",
];

/// Every scratch action, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    vec![
        TypeId::of::<Scratch>(),
        TypeId::of::<NewScratch>(),
        TypeId::of::<FundamentalMode>(),
        TypeId::of::<KillScratch>(),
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
    cx.observe_new(|workspace: &mut Workspace, _, _| register(workspace))
        .detach();
    sync_palette(cx);
    cx.observe_global::<SettingsStore>(sync_palette).detach();
}

fn sync_palette(cx: &mut App) {
    let enabled = ScratchBuffersSettings::get_global(cx).enabled;
    let types = action_types();
    CommandPaletteFilter::update_global(cx, |filter, _| {
        if enabled {
            filter.show_action_types(&types);
        } else {
            filter.hide_action_types(&types);
        }
    });
}

fn register(workspace: &mut Workspace) {
    register_stub::<Scratch>(workspace);
    register_stub::<NewScratch>(workspace);
    register_stub::<FundamentalMode>(workspace);
    register_stub::<KillScratch>(workspace);
    register_stub::<ToggleReadOnly>(workspace);
}

fn register_stub<A: Action>(workspace: &mut Workspace) {
    workspace.register_action(
        |_, _: &A, window: &mut Window, cx: &mut Context<Workspace>| {
            let message = if ScratchBuffersSettings::get_global(cx).enabled {
                NOT_AVAILABLE_MESSAGE
            } else {
                OFF_MESSAGE
            };
            MinibufferRouting::message(window, cx, message, MinibufferMessageKind::Message);
        },
    );
}

#[cfg(test)]
#[path = "actions_tests.rs"]
mod tests;
