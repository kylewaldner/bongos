use settings::{RegisterSetting, Settings, SettingsContent};

/// The `mcp` settings (user level only).
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct McpSettings {
    /// Whether the IDE MCP server is on (off by default).
    pub enabled: bool,
}

const DEFINED: &str = "default.json defines every `mcp` setting";

impl Settings for McpSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let mcp = content.mcp.clone().expect(DEFINED);
        Self {
            enabled: mcp.enabled.expect(DEFINED),
        }
    }
}
