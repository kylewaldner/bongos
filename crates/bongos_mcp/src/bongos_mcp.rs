//! The IDE MCP server: lets agent sessions call back into the IDE.

mod settings;

pub use bongos_mcp_model as model;
pub use settings::McpSettings;

use gpui::App;
use ::settings::Settings as _;

/// Registers the `mcp` settings.
pub fn init(cx: &mut App) {
    McpSettings::register(cx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use ::settings::SettingsStore;

    #[gpui::test]
    fn mcp_is_off_by_default(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            init(cx);
            assert!(!McpSettings::get_global(cx).enabled);
        });
    }
}
