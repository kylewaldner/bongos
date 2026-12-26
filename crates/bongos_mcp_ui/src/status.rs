//! The status bar item of the MCP server: how many clients are connected, whether writes are
//! refused, or that the server is down. It shows nothing while the server is off, and clicking it
//! opens the call log. Another server can put a companion text in the same slot
//! ([`McpSlotCompanion`]), shown after the MCP text or alone while the MCP server is off.

use gpui::{
    App, Context, Entity, Global, IntoElement, Render, SharedString, Subscription, Window, div,
};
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
    /// Whether the text is the companion's alone, so a click opens the companion's log.
    pub companion_only: bool,
}

/// The tooltip of the companion text when it is shown alone.
pub const COMPANION_TOOLTIP: &str = "attach: show log";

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
            companion_only: false,
        }),
        ServerStatus::Down { reason } => Some(ItemText {
            text: "MCP down".to_string(),
            tooltip: Some(reason.clone()),
            is_error: true,
            companion_only: false,
        }),
    }
}

/// A text another server shows in the MCP slot: after the MCP server's own text, separated by
/// ` \u{b7} `, or alone while the MCP server is off. `None` shows nothing extra.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpSlotCompanion(pub Option<SharedString>);

impl Global for McpSlotCompanion {}

impl McpSlotCompanion {
    /// Sets the companion text; every [`McpStatus`] redraws.
    pub fn set(text: Option<SharedString>, cx: &mut App) {
        cx.set_global(McpSlotCompanion(text));
    }

    /// The companion text now, if any.
    pub fn text(cx: &App) -> Option<SharedString> {
        cx.try_global::<McpSlotCompanion>()
            .and_then(|companion| companion.0.clone())
    }
}

/// What the slot shows: the MCP server's text `own` followed by the `companion` text, either one
/// alone, or `None` when there is neither.
pub fn slot_text(own: Option<ItemText>, companion: Option<&str>) -> Option<ItemText> {
    match (own, companion) {
        (Some(mut own), Some(companion)) => {
            own.text = format!("{} \u{b7} {companion}", own.text);
            Some(own)
        }
        (Some(own), None) => Some(own),
        (None, Some(companion)) => Some(ItemText {
            text: companion.to_string(),
            tooltip: Some(COMPANION_TOOLTIP.to_string()),
            is_error: false,
            companion_only: true,
        }),
        (None, None) => None,
    }
}

/// The action a click on the item runs: the attach log when the companion text is shown alone,
/// the MCP log otherwise.
pub fn click_action(companion_only: bool) -> Box<dyn gpui::Action> {
    if companion_only {
        Box::new(crate::log_view::attach::ShowLog)
    } else {
        Box::new(ShowLog)
    }
}

/// The status bar item. It follows the service entity's notifications, with no polling.
pub struct McpStatus {
    service: Option<Entity<McpService>>,
    _subscription: Option<Subscription>,
    _companion: Subscription,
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
        let companion = cx.observe_global::<McpSlotCompanion>(|_, cx| cx.notify());
        Self {
            service,
            _subscription: subscription,
            _companion: companion,
        }
    }

    /// What the item shows now, or `None` while it is hidden.
    pub fn text(&self, cx: &App) -> Option<ItemText> {
        let own = self.service.as_ref().and_then(|service| {
            let service = service.read(cx);
            item_text(service.status(), service.writes_disabled())
        });
        slot_text(own, McpSlotCompanion::text(cx).as_deref())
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
        let companion_only = shown.companion_only;
        let button = status_button("mcp-status", StatusText::new(shown.text, tone))
            .on_click(move |_, window, cx| {
                window.dispatch_action(click_action(companion_only), cx)
            })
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

    fn agent_text(&self, cx: &App) -> Option<String> {
        self.text(cx).map(|shown| shown.text)
    }

    fn hide_setting(&self, _: &App) -> Option<workspace::HideStatusItem> {
        None
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use bongos_mcp::McpSettings;
    use bongos_mcp::SystemPeerCheck;
    use bongos_mcp::listener::current_uid;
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

    #[gpui::test]
    fn agent_text_is_the_shown_text_or_none(cx: &mut TestAppContext) {
        let status = cx.new(|cx| McpStatus::for_service(None, cx));
        assert_eq!(cx.read(|cx| status.read(cx).agent_text(cx)), None);
        cx.update(|cx| McpSlotCompanion::set(Some("attach ready".into()), cx));
        assert_eq!(
            cx.read(|cx| status.read(cx).agent_text(cx)).as_deref(),
            Some("attach ready")
        );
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

    #[test]
    fn companion_text_follows_the_mcp_text() {
        let up = item_text(&ServerStatus::Up { clients: 2 }, false);
        let shown = slot_text(up.clone(), Some("attach ready")).unwrap();
        assert_eq!(shown.text, "MCP 2 \u{b7} attach ready");
        assert!(!shown.is_error && shown.tooltip.is_none());
        assert_eq!(slot_text(up.clone(), None), up);
        let read_only = item_text(&ServerStatus::Up { clients: 1 }, true);
        assert_eq!(
            slot_text(read_only, Some("agent attached (1)"))
                .unwrap()
                .text,
            "MCP 1 \u{b7} read-only \u{b7} agent attached (1)"
        );
        // A down server keeps its error color and reason.
        let down = item_text(
            &ServerStatus::Down {
                reason: "cannot listen".to_string(),
            },
            false,
        );
        let shown = slot_text(down, Some("attach ready")).unwrap();
        assert_eq!(shown.text, "MCP down \u{b7} attach ready");
        assert!(shown.is_error);
        assert_eq!(shown.tooltip.as_deref(), Some("cannot listen"));
    }

    #[test]
    fn companion_text_shows_alone_while_the_mcp_server_is_off() {
        let off = item_text(&ServerStatus::Off, false);
        let shown = slot_text(off.clone(), Some("attach ready")).unwrap();
        assert_eq!(
            shown,
            ItemText {
                text: "attach ready".to_string(),
                tooltip: Some(COMPANION_TOOLTIP.to_string()),
                is_error: false,
                companion_only: true,
            }
        );
        assert_eq!(slot_text(off, None), None);
    }

    #[test]
    fn companion_alone_says_attach_show_log_and_opens_the_attach_log() {
        let alone = slot_text(None, Some("attach ready")).unwrap();
        assert_eq!(alone.tooltip.as_deref(), Some("attach: show log"));
        assert!(alone.companion_only);
        assert_eq!(
            click_action(alone.companion_only).name(),
            "attach::ShowLog"
        );
        // Appended after the MCP text, the click still opens the MCP log.
        let up = item_text(&ServerStatus::Up { clients: 1 }, false);
        let appended = slot_text(up, Some("attach ready")).unwrap();
        assert_eq!(appended.tooltip, None);
        assert!(!appended.companion_only);
        assert_eq!(click_action(false).name(), "mcp::ShowLog");
    }

    #[gpui::test]
    fn item_shows_the_companion_alone_and_follows_it(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let service = cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            McpSettings::register(cx);
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    content.mcp.get_or_insert_default().enabled = Some(false);
                });
            });
            McpService::create(test_options(dir.path().join("data")), None, cx)
        });
        let item = cx.new(|cx| McpStatus::for_service(Some(service), cx));
        let without_service = cx.new(|cx| McpStatus::for_service(None, cx));
        let notified = Arc::new(AtomicUsize::new(0));
        let counter = notified.clone();
        let _observed = cx.update(|cx| {
            cx.observe(&item, move |_, _| {
                counter.fetch_add(1, Ordering::SeqCst);
            })
        });
        assert!(!item.read_with(cx, |item, cx| item.is_shown(cx)));

        cx.update(|cx| McpSlotCompanion::set(Some("attach ready".into()), cx));
        cx.run_until_parked();
        assert!(notified.load(Ordering::SeqCst) > 0);
        for status in [&item, &without_service] {
            let shown = status.read_with(cx, |item, cx| item.text(cx)).unwrap();
            assert_eq!(shown.text, "attach ready");
            assert!(!shown.is_error);
        }

        let before = notified.load(Ordering::SeqCst);
        cx.update(|cx| McpSlotCompanion::set(None, cx));
        cx.run_until_parked();
        assert!(notified.load(Ordering::SeqCst) > before);
        assert!(!item.read_with(cx, |item, cx| item.is_shown(cx)));
        assert!(!without_service.read_with(cx, |item, cx| item.is_shown(cx)));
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
