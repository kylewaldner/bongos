//! Unattended runs for bongos: runs that wait out usage limits and environment problems and carry
//! on without a person.

#[cfg(test)]
mod settings_tests;

use gpui::App;
use settings::Settings as _;

pub mod unattended_settings;

pub use unattended_settings::UnattendedRunsSettings;

/// Registers the unattended runs settings. Nothing else starts while `unattended_runs.enabled` is
/// false.
pub fn init(cx: &mut App) {
    UnattendedRunsSettings::register(cx);
}
