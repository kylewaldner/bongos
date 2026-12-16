//! The status bar item of the MCP server: how many clients are connected, whether writes are
//! refused, or that the server is down. It shows nothing while the server is off, and clicking it
//! opens the call log.

use gpui::{App, Context, Entity, IntoElement, Render, Subscription, Window, div};
use ui::{ButtonCommon as _, Clickable as _, Tooltip, prelude::*};
use workspace::{ItemHandle, StatusItemView, StatusText, StatusTone, status_button};

use crate::log_view::ShowLog;
use bongos_mcp::{McpService, ServerStatus};

/// What the item shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemText {
    pub text: String,
    /// The reason the server is down, shown as the tooltip.
    pub tooltip: Option<String>,
    /// Whether the text takes the error color.
    pub is_error: bool,
}

/// The item's text for a server `status`, or `None` while the server is off.
pub fn item_text(status: &ServerStatus, writes_disabled: bool) -> Option<ItemText> {
    match status {
        ServerStatus::Off => None,
        ServerStatus::Up { clients } => Some(ItemText {
            text: if writes_disabled {
                format!("MCP {clients} \u{b7} read-only")
            } else {
                format!("MCP {clients}")
            },
            tooltip: None,
            is_error: false,
        }),
        ServerStatus::Down { reason } => Some(ItemText {
            text: "MCP down".to_string(),
            tooltip: Some(reason.clone()),
            is_error: true,
        }),
    }
}

/// The status bar item. It follows the service entity's notifications, with no polling.
pub struct McpStatus {
    service: Option<Entity<McpService>>,
    _subscription: Option<Subscription>,
}

impl McpStatus {
    /// An item over the app's service, if there is one.
    pub fn new(cx: &mut Context<Self>) -> Self {
        let service = McpService::global(cx);
        Self::for_service(service, cx)
    }

    pub fn for_service(service: Option<Entity<McpService>>, cx: &mut Context<Self>) -> Self {
        let subscription = service
            .as_ref()
            .map(|service| cx.observe(service, |_, _, cx| cx.notify()));
        Self {
            service,
            _subscription: subscription,
        }
    }

    /// What the item shows now, or `None` while it is hidden.
    pub fn text(&self, cx: &App) -> Option<ItemText> {
        let service = self.service.as_ref()?.read(cx);
        item_text(service.status(), service.writes_disabled())
    }
}

impl Render for McpStatus {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(shown) = self.text(cx) else {
            return div().hidden().into_any_element();
        };
        let tone = if shown.is_error {
            StatusTone::Error
        } else {
            StatusTone::Muted
        };
        let tooltip = shown
            .tooltip
            .unwrap_or_else(|| "Show the MCP call log".to_string());
        let button = status_button("mcp-status", StatusText::new(shown.text, tone))
            .on_click(|_, window, cx| window.dispatch_action(Box::new(ShowLog), cx))
            .tooltip(Tooltip::text(tooltip));
        div().child(button).into_any_element()
    }
}

impl StatusItemView for McpStatus {
    fn set_active_pane_item(
        &mut self,
        _active_pane_item: Option<&dyn ItemHandle>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }

    fn is_shown(&self, cx: &App) -> bool {
        self.text(cx).is_some()
    }

    fn hide_setting(&self, _: &App) -> Option<workspace::HideStatusItem> {
        None
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use bongos_mcp::McpSettings;
    use bongos_mcp::listener::current_uid;
    use bongos_mcp::SystemPeerCheck;
    use bongos_mcp::{LogChoice, ServerOptions};
    use bongos_mcp_model::{SocketDirInputs, SystemClock};
    use gpui::{TestAppContext, UpdateGlobal as _};
    use settings::{Settings as _, SettingsStore};
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn up_shows_the_client_count() {
        let shown = item_text(&ServerStatus::Up { clients: 3 }, false).unwrap();
        assert_eq!(shown.text, "MCP 3");
        assert!(!shown.is_error && shown.tooltip.is_none());
        assert_eq!(item_text(&ServerStatus::Off, false), None);
    }

    #[test]
    fn read_only_is_named() {
        let shown = item_text(&ServerStatus::Up { clients: 1 }, true).unwrap();
        assert_eq!(shown.text, "MCP 1 \u{b7} read-only");
    }

    #[test]
    fn down_is_an_error_with_the_reason() {
        let down = ServerStatus::Down {
            reason: "cannot listen".to_string(),
        };
        let shown = item_text(&down, false).unwrap();
        assert_eq!(shown.text, "MCP down");
        assert!(shown.is_error);
        assert_eq!(shown.tooltip.as_deref(), Some("cannot listen"));
    }

    pub(crate) fn test_options(data_dir: PathBuf) -> ServerOptions {
        ServerOptions {
            socket: SocketDirInputs {
                xdg_runtime_dir: None,
                data_dir: data_dir.clone(),
                custom_data_dir: true,
                uid: current_uid(),
                pid: std::process::id(),
                host: false,
            },
            data_dir,
            exe: PathBuf::from("/opt/bongos/bin/bongos"),
            clock: Arc::new(SystemClock),
            peer_check: Arc::new(SystemPeerCheck),
            server: bongos_mcp::listener::ServerConfig::new(current_uid()),
            node_seam: Arc::new(|_| {}),
            chat_seam: false,
            log: LogChoice::Memory,
        }
    }

    #[gpui::test]
    fn item_updates_on_a_status_event_without_polling(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let service = cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            McpSettings::register(cx);
            // The server starts off here, whatever the shipped default is.
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    content.mcp.get_or_insert_default().enabled = Some(false);
                });
            });
            McpService::create(test_options(dir.path().join("data")), None, cx)
        });
        let item = cx.new(|cx| McpStatus::for_service(Some(service.clone()), cx));
        let notified = Arc::new(AtomicUsize::new(0));
        let counter = notified.clone();
        let _observed = cx.update(|cx| {
            cx.observe(&item, move |_, _| {
                counter.fetch_add(1, Ordering::SeqCst);
            })
        });
        assert_eq!(item.read_with(cx, |item, cx| item.text(cx)), None);
        assert!(!item.read_with(cx, |item, cx| item.is_shown(cx)));

        // No store, so enabling the server leaves it down with a reason.
        cx.update(|cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    content.mcp.get_or_insert_default().enabled = Some(true);
                });
            });
        });
        cx.run_until_parked();
        assert!(notified.load(Ordering::SeqCst) > 0);
        assert!(item.read_with(cx, |item, cx| item.is_shown(cx)));
        let shown = item.read_with(cx, |item, cx| item.text(cx)).unwrap();
        assert_eq!(shown.text, "MCP down");
        assert!(shown.is_error && shown.tooltip.is_some());

        let before = notified.load(Ordering::SeqCst);
        service.update(cx, |service, cx| service.set_writes_disabled(true, cx));
        cx.run_until_parked();
        assert!(notified.load(Ordering::SeqCst) > before);
    }
}
