use settings::{RegisterSetting, Settings, SettingsContent};

const DEFINED: &str = "default.json defines every `unattended_runs` setting";

/// The `unattended_runs` settings (user level). No path, drive, model, price, slot count or
/// threshold of any one machine or project is a default.
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct UnattendedRunsSettings {
    /// Whether unattended runs are on.
    pub enabled: bool,
}

impl Settings for UnattendedRunsSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let unattended = content.unattended_runs.clone().expect(DEFINED);
        Self {
            enabled: unattended.enabled.expect(DEFINED),
        }
    }
}
