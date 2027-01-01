//! The IDE MCP server: lets agent sessions call back into the IDE.

#[cfg(unix)]
pub mod listener;
#[cfg(unix)]
pub mod log;
#[cfg(unix)]
pub mod server;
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
pub use server::{
    ChatSeam, LogChoice, McpDirs, McpService, NodeSeam, ServerEvent, ServerOptions, ServerStatus,
};
#[cfg(unix)]
pub use sessions::{Registration, SessionRegistry, SessionToken};
pub use settings::McpSettings;
pub use tools::{
    ChatLiveness, DiagramSource, DiagramSourceGlobal, ProposalSink, ProposalSinkGlobal,
};

use ::settings::Settings as _;
use gpui::App;

/// Where the process keeps its data, for platforms without the server.
#[cfg(not(unix))]
#[derive(Clone, Debug)]
pub struct McpDirs {
    pub data_dir: std::path::PathBuf,
    pub custom_data_dir: bool,
}

/// Registers the `mcp` settings and the server, which listens while `mcp.enabled` is true and
/// fills the chat and node launch seams.
pub fn init(dirs: McpDirs, cx: &mut App) {
    start(dirs, false, cx);
}

/// The engine host's server: the same server, registry and node seam, with a memory-only log,
/// no chat seam and no UI. Its socket is `mcp-host-<host pid>.sock`, so the nodes it launches report
/// to its own workflow engine.
pub fn init_headless(dirs: McpDirs, cx: &mut App) {
    start(dirs, true, cx);
}

/// What [`init`] and [`init_headless`] share, and what the engine's MCP part calls: registers the
/// settings and installs the server built from [`ServerOptions::from_env`].
pub fn start(dirs: McpDirs, headless: bool, cx: &mut App) {
    McpSettings::register(cx);
    #[cfg(unix)]
    {
        let wiring = bongos_workflow::extensions::EngineExtensions::update(cx, |extensions| {
            extensions.wiring.clone()
        });
        McpService::install(ServerOptions::from_env(dirs, headless, wiring), cx);
    }
    #[cfg(not(unix))]
    let _ = (dirs, headless);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::settings::SettingsStore;
    use gpui::TestAppContext;

    #[gpui::test]
    fn mcp_is_on_by_default(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            McpSettings::register(cx);
            assert!(McpSettings::get_global(cx).enabled);
        });
    }
}
