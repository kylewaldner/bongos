//! The `buffers` settings.

use bongos_buffers_model::settings::{BuffersSettings, clamp_max_hidden_live_processes};
use settings::{RegisterSetting, Settings, SettingsContent};

/// The `buffers` settings, read from the settings store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, RegisterSetting)]
pub struct LiveBuffersSettings {
    /// Whether the buffer list is on. While it is on, closing a tab of a listed buffer only hides
    /// it. False until every kind of buffer is listed.
    pub enabled: bool,
    /// How many hidden buffers may keep a live process, between 1 and 64.
    pub max_hidden_live_processes: usize,
    /// How many hidden clean file buffers keep their parsed state.
    pub keep_parsed_hidden_files: usize,
}

impl LiveBuffersSettings {
    /// The same values as the pure model's settings.
    pub fn model(&self) -> BuffersSettings {
        BuffersSettings {
            enabled: self.enabled,
            max_hidden_live_processes: self.max_hidden_live_processes,
            keep_parsed_hidden_files: self.keep_parsed_hidden_files,
        }
    }
}

impl Settings for LiveBuffersSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let buffers = content
            .buffers
            .clone()
            .expect("default.json defines `buffers`");
        Self {
            enabled: buffers
                .enabled
                .expect("default.json defines `buffers.enabled`"),
            max_hidden_live_processes: clamp_max_hidden_live_processes(
                buffers
                    .max_hidden_live_processes
                    .expect("default.json defines `buffers.max_hidden_live_processes`"),
            ),
            keep_parsed_hidden_files: buffers
                .keep_parsed_hidden_files
                .expect("default.json defines `buffers.keep_parsed_hidden_files`"),
        }
    }
}
