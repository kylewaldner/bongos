//! The views of supervision: the Supervision view, the `supervision:`, `heal:`, `overrun:`,
//! `roll:` and `workflow:` commands and the dumps. The engine, `bongos_supervision`, knows none
//! of them; [`init_palette`] and [`register`] hook them into the app.

pub mod heal_command;
mod heal_promote_command;
pub mod overrun_command;
pub mod roll_command;
mod settings_rows;
pub mod supervision_commands;
pub mod supervision_dump;
pub mod supervision_view;

use gpui::App;
use workspace::Workspace;

pub use supervision_view::{SupervisionView, show_supervision_view};

/// Hides the supervision actions from the command palette while `supervision.enabled` is false
/// and shows them while it is true. Call after `command_palette_hooks::init` and
/// `bongos_supervision::init`.
pub fn init_palette(cx: &mut App) {
    heal_command::init_palette(cx);
    settings_rows::register(cx);
}

/// Registers the supervision actions on a workspace.
pub fn register(workspace: &mut Workspace) {
    heal_command::register(workspace);
    supervision_commands::register(workspace);
}

#[cfg(test)]
mod heal_promote_command_tests;
#[cfg(test)]
mod palette_gate_tests;
#[cfg(test)]
mod roll_command_tests;
#[cfg(test)]
mod settings_rows_tests;
#[cfg(test)]
mod supervision_dump_tests;
#[cfg(test)]
mod supervision_view_tests;
