//! The `mcp:` commands: show the tools, restart the server, toggle the write tools and show the
//! manual setup. They are registered only while `mcp.enabled` is on.

use std::borrow::Cow;
use std::path::Path;

use bongos_mcp_model::{TOOLS, ToolSpec};
use gpui::{Context, actions};
use workspace::Workspace;

use crate::server::McpService;

actions!(
    mcp,
    [
        /// Lists the tools the MCP server offers.
        ShowTools,
        /// Stops the MCP server and starts it again on the same socket.
        RestartServer,
        /// Refuses or allows the MCP write tools for this session.
        ToggleWriteTools,
        /// Shows the command that connects a Claude CLI to the MCP server.
        ShowSetup
    ]
);

const TOOLS_TITLE: &str = "MCP Tools";
const SETUP_TITLE: &str = "MCP Setup";

/// One line per tool: its name, whether it reads or writes, and what it does.
pub fn tools_text(tools: &[ToolSpec]) -> String {
    tools
        .iter()
        .map(|tool| {
            format!(
                "{} ({}): {}\n",
                tool.name,
                if tool.write { "write" } else { "read" },
                tool.description
            )
        })
        .collect()
}

/// `text` quoted for a POSIX shell when it needs it.
fn shell_quote(text: &str) -> String {
    let plain = !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-+=:,@".contains(&b));
    if plain {
        text.to_string()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

/// The setup text: the command that registers the bridge with the Claude CLI, and where the token
/// is. The token itself is never printed; the bridge reads it from `token_file`.
pub fn setup_text(exe: &Path, token_file: &Path) -> String {
    format!(
        "Connect a Claude CLI to this IDE's MCP server:\n\n\
         claude mcp add bongos -- {} --mcp-bridge\n\n\
         The bridge finds the running IDE's socket and reads the manual token from\n\
         {}\n\
         (mode 0600). Keep that file private.\n",
        shell_quote(&exe.to_string_lossy()),
        token_file.display()
    )
}

/// The text of `mcp: show setup`. Mints the manual token on first use and reuses it after; says why
/// when the server is off.
pub fn setup_report(service: &mut McpService) -> String {
    match service.manual_token() {
        Ok(_) => setup_text(service.exe(), &service.manual_token_file()),
        Err(error) => format!("The MCP setup is not available: {error}\n"),
    }
}

/// Flips the read-only toggle and logs it. Returns the message that was logged.
pub fn toggle_write_tools(service: &mut McpService, cx: &mut Context<McpService>) -> String {
    let disabled = !service.writes_disabled();
    service.set_writes_disabled(disabled, cx);
    let message = if disabled {
        "mcp: write tools are refused (read-only)"
    } else {
        "mcp: write tools are allowed"
    };
    log::info!("{message}");
    message.to_string()
}

fn show_text(text: String, title: &'static str, cx: &mut Context<Workspace>) {
    cx.emit(workspace::Event::OpenBundledFile {
        text: Cow::Owned(text),
        title,
        language: "Plain Text",
    });
}

/// Registers the `mcp:` commands on `workspace`.
pub fn register(workspace: &mut Workspace) {
    workspace.register_action(|_, _: &ShowTools, _window, cx| {
        show_text(tools_text(&TOOLS), TOOLS_TITLE, cx);
    });
    workspace.register_action(|_, _: &RestartServer, _window, cx| {
        if let Some(service) = McpService::global(cx) {
            service.update(cx, |service, cx| service.restart(cx));
        }
    });
    workspace.register_action(|_, _: &ToggleWriteTools, _window, cx| {
        if let Some(service) = McpService::global(cx) {
            service.update(cx, |service, cx| {
                toggle_write_tools(service, cx);
            });
        }
    });
    workspace.register_action(|_, _: &ShowSetup, _window, cx| {
        let text = match McpService::global(cx) {
            Some(service) => service.update(cx, |service, _| setup_report(service)),
            None => format!(
                "The MCP setup is not available: {}\n",
                crate::server::SERVER_OFF
            ),
        };
        show_text(text, SETUP_TITLE, cx);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::McpSettings;
    use crate::status::tests::test_options;
    use gpui::{AppContext as _, Entity, TestAppContext, UpdateGlobal as _};
    use settings::{Settings as _, SettingsStore};
    use std::os::unix::fs::PermissionsExt as _;

    fn service(cx: &mut TestAppContext, enabled: bool) -> (tempfile::TempDir, Entity<McpService>) {
        let dir = tempfile::tempdir().unwrap();
        let options = test_options(dir.path().join("data"));
        let service = cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            McpSettings::register(cx);
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    content.mcp.get_or_insert_default().enabled = Some(enabled);
                });
            });
            McpService::create(options, None, cx)
        });
        (dir, service)
    }

    #[test]
    fn show_tools_lists_exactly_the_tools() {
        let text = tools_text(&TOOLS);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), TOOLS.len());
        for (line, tool) in lines.iter().zip(TOOLS.iter()) {
            assert!(line.starts_with(&format!("{} (", tool.name)), "{line}");
            assert!(line.ends_with(tool.description));
        }
    }

    #[gpui::test]
    fn toggle_refuses_writes_and_logs_it(cx: &mut TestAppContext) {
        let (_dir, service) = service(cx, true);
        let message = service.update(cx, |service, cx| toggle_write_tools(service, cx));
        assert!(service.read_with(cx, |service, _| service.writes_disabled()));
        assert!(message.contains("refused"));
        let message = service.update(cx, |service, cx| toggle_write_tools(service, cx));
        assert!(!service.read_with(cx, |service, _| service.writes_disabled()));
        assert!(message.contains("allowed"));
    }

    #[gpui::test]
    fn show_setup_reuses_the_token_file(cx: &mut TestAppContext) {
        let (_dir, service) = service(cx, true);
        let first = service.update(cx, |service, _| setup_report(service));
        let file = service.read_with(cx, |service, _| service.manual_token_file());
        let first_secret = std::fs::read_to_string(&file).unwrap();
        let second = service.update(cx, |service, _| setup_report(service));
        assert_eq!(first_secret, std::fs::read_to_string(&file).unwrap());
        assert_eq!(first, second);
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(first.contains("claude mcp add bongos -- /opt/bongos/bin/bongos --mcp-bridge"));
        assert!(!first.contains(first_secret.trim()));
    }

    #[gpui::test]
    fn show_setup_says_when_the_server_is_off(cx: &mut TestAppContext) {
        let (_dir, service) = service(cx, false);
        let text = service.update(cx, |service, _| setup_report(service));
        assert!(text.contains(crate::server::SERVER_OFF));
    }
}
