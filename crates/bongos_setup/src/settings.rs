use settings::{RegisterSetting, Settings, SettingsContent};

/// The `setup` settings.
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct SetupSettings {
    /// Whether the first-run setup screen can show.
    pub enabled: bool,
}

impl Settings for SetupSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let setup = content.setup.clone().expect("default.json defines `setup`");
        Self {
            enabled: setup.enabled.expect("default.json defines `setup.enabled`"),
        }
    }
}
