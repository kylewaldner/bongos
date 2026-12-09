//! The IDE MCP server: lets agent sessions call back into the IDE.

#[cfg(unix)]
pub mod listener;
#[cfg(unix)]
pub mod log;
#[cfg(unix)]
pub mod log_view;
#[cfg(unix)]
pub mod sessions;
mod settings;
pub mod tools;

#[cfg(unix)]
pub use self::log::{McpLog, McpLogEvent, entry_is_truncated, is_truncated, refused_entry};
pub use bongos_mcp_model as model;
#[cfg(unix)]
pub use listener::{
    ConnectionContext, ConnectionEvent, ConnectionId, LineHandler, McpServer, PeerCheck, PeerInfo,
    Spawner, SystemPeerCheck,
};
#[cfg(unix)]
pub use sessions::{Registration, SessionRegistry, SessionToken};
pub use settings::McpSettings;
pub use tools::{ChatLiveness, DiagramSource, DiagramSourceGlobal};

use ::settings::Settings as _;
use gpui::App;

/// Registers the `mcp` settings.
pub fn init(cx: &mut App) {
    McpSettings::register(cx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::settings::SettingsStore;
    use gpui::TestAppContext;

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
