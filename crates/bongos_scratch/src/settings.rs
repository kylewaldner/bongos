use settings::{RegisterSetting, Settings, SettingsContent};

/// The least `scratch.autosave_delay`, in milliseconds.
pub const MIN_AUTOSAVE_DELAY: u64 = 200;
/// The most `scratch.autosave_delay`, in milliseconds.
pub const MAX_AUTOSAVE_DELAY: u64 = 10_000;

/// The `scratch` settings (user level only).
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct ScratchSettings {
    /// Whether scratch notes are on (off by default). While false, every scratch command is
    /// hidden and only says "Scratch notes are off (scratch.enabled)".
    pub enabled: bool,
    /// Milliseconds after the last edit before a scratch note is saved, within
    /// [`MIN_AUTOSAVE_DELAY`] and [`MAX_AUTOSAVE_DELAY`].
    pub autosave_delay: u64,
}

/// `milliseconds` held within [`MIN_AUTOSAVE_DELAY`] and [`MAX_AUTOSAVE_DELAY`].
pub fn clamp_autosave_delay(milliseconds: u64) -> u64 {
    milliseconds.clamp(MIN_AUTOSAVE_DELAY, MAX_AUTOSAVE_DELAY)
}

const DEFINED: &str = "default.json defines every `scratch` setting";

impl Settings for ScratchSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let scratch = content.scratch.clone().expect(DEFINED);
        Self {
            enabled: scratch.enabled.expect(DEFINED),
            autosave_delay: clamp_autosave_delay(scratch.autosave_delay.expect(DEFINED)),
        }
    }
}
