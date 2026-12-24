//! The views of the MCP server: the `mcp:` commands, `mcp: show log` and the status bar item.
//! The engine, `bongos_mcp`, knows none of them. Callers outside the engine name the views here.

#[cfg(unix)]
pub mod actions;
#[cfg(unix)]
pub mod log_view;
#[cfg(unix)]
pub mod status;

#[cfg(unix)]
use bongos_mcp::{McpService, McpSettings};
#[cfg(unix)]
use gpui::App;
#[cfg(unix)]
use settings::Settings as _;

/// Registers the `mcp:` commands and `mcp: show log` on `workspace`, while `mcp.enabled` is on.
#[cfg(unix)]
pub fn register_workspace(workspace: &mut workspace::Workspace, cx: &App) {
    if !McpSettings::get_global(cx).enabled {
        return;
    }
    actions::register(workspace);
    let Some(service) = McpService::global(cx) else {
        return;
    };
    let service = service.read(cx);
    if let (Some(log), Some(events)) = (service.log(), service.log_events()) {
        log_view::register_show_log(workspace, log.clone(), events);
    }
}
