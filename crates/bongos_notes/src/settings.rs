use settings::{RegisterSetting, Settings, SettingsContent};

/// The `notes` settings (user level only).
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct NotesSettings {
    /// Whether task notes are on (on by default). While false, every notes command is hidden
    /// and only says "Notes are off (notes.enabled)".
    pub enabled: bool,
    /// Whether opening a chat also opens the task's or project's default note beside it.
    pub open_default_with_chat: bool,
}

const DEFINED: &str = "default.json defines every `notes` setting";

impl Settings for NotesSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let notes = content.notes.clone().expect(DEFINED);
        Self {
            enabled: notes.enabled.expect(DEFINED),
            open_default_with_chat: notes.open_default_with_chat.expect(DEFINED),
        }
    }
}
