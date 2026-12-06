use gpui::App;
use settings::{RegisterSetting, Settings, SettingsContent};

/// The `notion` settings (user level only: the Notion token and sync belong to the machine).
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct NotionSettings {
    /// Whether the Notion sync is on (off by default). While false, bongos makes no request to
    /// Notion and every Notion command is hidden and only says "Notion sync is off
    /// (notion.enabled)".
    pub enabled: bool,
}

impl Settings for NotionSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let notion = content
            .notion
            .clone()
            .expect("default.json defines `notion`");
        Self {
            enabled: notion
                .enabled
                .expect("default.json defines `notion.enabled`"),
        }
    }
}

/// Whether the Notion sync is on.
pub fn notion_enabled(cx: &App) -> bool {
    NotionSettings::get_global(cx).enabled
}
