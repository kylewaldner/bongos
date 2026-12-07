//! Review mode: reviewing a pull request in the editor. This step holds the settings and the
//! actions; while `review.enabled` is false every action is hidden from the command palette and
//! only says that Review mode is off.

mod actions;
mod settings;

pub use actions::{ReviewToast, action_types, init_palette, register, review, task};
pub use settings::ReviewSettings;

/// Starts Review mode. Nothing needs starting yet.
pub fn init(_cx: &mut gpui::App) {}

#[cfg(test)]
mod actions_tests;
