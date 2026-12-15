use settings::{RegisterSetting, Settings, SettingsContent};

/// The `settings_editor` settings.
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct SettingsEditorSettings {
    /// Whether the settings editor can be opened.
    pub enabled: bool,
}

impl Settings for SettingsEditorSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let editor = content
            .settings_editor
            .clone()
            .expect("default.json defines `settings_editor`");
        Self {
            enabled: editor
                .enabled
                .expect("default.json defines `settings_editor.enabled`"),
        }
    }
}
