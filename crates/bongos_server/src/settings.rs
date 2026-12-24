use settings::{RegisterSetting, Settings, SettingsContent};

/// The `server` settings.
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct ServerSettings {
    /// Whether bongos keeps running after its last window closes, with one session shared by
    /// every window.
    pub enabled: bool,
    /// Whether a tray icon shows while the server runs without a window.
    pub tray: bool,
}

const DEFINED: &str = "default.json defines every `server` setting";

impl Settings for ServerSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let server = content.server.clone().expect(DEFINED);
        Self {
            enabled: server.enabled.expect(DEFINED),
            tray: server.tray.expect(DEFINED),
        }
    }
}
