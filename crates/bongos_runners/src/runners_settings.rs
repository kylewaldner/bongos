//! The user's `runners` settings.

use bongos_runners_model::UserRunners;
use settings::{RegisterSetting, Settings, SettingsContent};

/// The `runners` settings (user level). A project's `project.toml` may override the chart values
/// in its `[runners]` table; `enabled` is the user's alone.
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct RunnersSettings {
    /// Whether the active runners chart is on. While false every `runners` command is hidden and
    /// only says [`crate::OFF_MESSAGE`].
    pub enabled: bool,
    /// The chart values as the user set them.
    pub user: UserRunners,
}

impl Settings for RunnersSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let runners = content.runners.clone().unwrap_or_default();
        Self {
            enabled: runners.enabled.unwrap_or(false),
            user: UserRunners {
                window_minutes: runners.window_minutes,
                keep_finished_minutes: runners.keep_finished_minutes,
                skew_tolerance_seconds: runners.skew_tolerance_seconds,
                fold_finished_groups: runners.fold_finished_groups,
            },
        }
    }
}

impl RunnersSettings {
    /// Whether the chart is on; false while the settings are not registered.
    pub fn enabled(cx: &gpui::App) -> bool {
        Self::try_get(cx).is_some_and(|settings| settings.enabled)
    }
}
