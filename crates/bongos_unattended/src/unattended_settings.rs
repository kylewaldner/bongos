use std::time::Duration;

use settings::{RegisterSetting, Settings, SettingsContent};

const DEFINED: &str = "default.json defines every `unattended_runs` setting";

/// The `unattended_runs` settings (user level). No path, drive, model, price, slot count or
/// threshold of any one machine or project is a default.
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct UnattendedRunsSettings {
    /// Whether unattended runs are on.
    pub enabled: bool,
    /// How long between checks of whether a wait has cleared (`wait.recheck_seconds`).
    pub recheck: Duration,
}

impl Settings for UnattendedRunsSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let unattended = content.unattended_runs.clone().expect(DEFINED);
        let wait = unattended.wait.expect(DEFINED);
        Self {
            enabled: unattended.enabled.expect(DEFINED),
            recheck: Duration::from_secs(wait.recheck_seconds.expect(DEFINED)),
        }
    }
}
