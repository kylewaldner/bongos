//! Guards over the whole bar, both platforms: every entry of all ten menus has a handler once the
//! app's features are started, the main features each have an entry, and no entry is a
//! debugging one.

use std::sync::Arc;

use bongos_inbox::InboxDirs;
use gpui::{BorrowAppContext as _, Menu, MenuItem, TestAppContext};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use super::checks::{removed, unhandled};
use super::parity_tests::{available_in_windows, init_handlers};
use super::{MenuPlatform, build};
use crate::zed::tests::init_test;

const PLATFORMS: [MenuPlatform; 2] = [MenuPlatform::Linux, MenuPlatform::MacOs];

fn bar(platform: MenuPlatform, cx: &mut TestAppContext) -> Vec<Menu> {
    cx.update(|cx| build(platform, cx))
}

/// The action names of every entry of `menus`, submenus included.
fn action_names(items: &[MenuItem], out: &mut Vec<String>) {
    for item in items {
        match item {
            MenuItem::Action { action, .. } => out.push(action.name().to_string()),
            MenuItem::Submenu(menu) => action_names(&menu.items, out),
            MenuItem::SystemMenu(_) | MenuItem::Separator => {}
        }
    }
}

fn bar_action_names(menus: &[Menu]) -> Vec<String> {
    let mut out = Vec::new();
    for menu in menus {
        action_names(&menu.items, &mut out);
    }
    out
}

/// Starts what `main` starts and a test app can: the handlers of `init_handlers` plus the
/// features of the Chat, Notes and Work menus (the inbox in a temporary folder).
///
/// Not started here, because each needs more than a test app has: the extension host
/// (`bongos_extensions`, `extension_host`), a network client or credentials (`bongos_linear`,
/// `bongos_slack`, `bongos_notion`, `bongos_mcp`, `bongos_attach`), real processes or watchers
/// (`bongos_lanes`, `bongos_pools`, `bongos_engine_host`, `bongos_supervision`,
/// `bongos_unattended`), a language registry or node runtime (the language crates), or the
/// release channel and window chrome (`title_bar`, `audio`, `etw_tracing`). None of them
/// registers an action the bar uses that the started ones leave unhandled, which the first test
/// checks.
fn start(cx: &mut TestAppContext) -> (Arc<workspace::AppState>, TempDir) {
    let app_state = init_test(cx);
    init_handlers(cx);
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.inbox.get_or_insert_default().enabled = Some(true);
            });
        });
    });
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("inbox");
    cx.executor().allow_parking();
    cx.update(|cx| {
        bongos_emacs::init(cx);
        bongos_buffers_core::init(cx);
        bongos_modes::init(cx);
        bongos_project_view::init(cx);
        bongos_save_flow::init(cx);
        bongos_avy::init(cx);
        bongos_undo_tree::init(cx);
        bongos_isearch::init(cx);
        bongos_query_replace::init(cx);
        bongos_search_face::init(cx);
        bongos_prompts::init(cx);
        bongos_chat::ChatsSettings::register(cx);
        bongos_notes::init(cx);
        bongos_scratch::init(cx);
        let fs: Arc<dyn fs::Fs> = Arc::new(fs::RealFs::new(None, cx.background_executor().clone()));
        bongos_inbox::init(InboxDirs::at(root), fs, cx);
    });
    (app_state, temp)
}

#[gpui::test]
async fn every_entry_of_the_whole_bar_has_a_handler_and_none_is_removed(cx: &mut TestAppContext) {
    let (app_state, _temp) = start(cx);
    let available = available_in_windows(&app_state, cx).await;
    for platform in PLATFORMS {
        let menus = bar(platform, cx);
        assert_eq!(menus.len(), 10, "{platform:?}");
        let mut missing = unhandled(&menus, &available);
        // Not fixtured: the Extensions page registers its action only once an extension store
        // exists, which needs the extension host, a node runtime and a network client.
        missing.retain(|entry| entry != "Extensions (bongos::Extensions)");
        // Not handled on Linux: the macOS-only entries of the application menu.
        if platform == MenuPlatform::MacOs {
            missing.retain(|entry| {
                !["Hide bongos", "Hide Others", "Show All"]
                    .iter()
                    .any(|label| entry.starts_with(label))
            });
        }
        assert!(
            missing.is_empty(),
            "{platform:?}: no handler for {missing:?}"
        );
        assert_eq!(removed(&menus), Vec::<String>::new(), "{platform:?}");
    }
}

#[gpui::test]
fn the_main_features_each_have_an_entry(cx: &mut TestAppContext) {
    let groups: [(&str, &[&str]); 7] = [
        ("work", &["work::"]),
        ("chats", &["chat::"]),
        ("inbox", &["inbox::"]),
        ("prompts", &["prompts::"]),
        ("notes", &["notes::"]),
        (
            "scratch buffers",
            &["buffer::NewScratch", "buffer::Scratch", "scratch::"],
        ),
        ("lanes", &["lanes::"]),
    ];
    for platform in PLATFORMS {
        let names = bar_action_names(&bar(platform, cx));
        for (group, prefixes) in groups {
            assert!(
                names
                    .iter()
                    .any(|name| prefixes.iter().any(|prefix| name.starts_with(prefix))),
                "{platform:?}: the bar has no entry for {group}"
            );
        }
    }
}

#[gpui::test]
fn no_entry_is_a_debugging_action(cx: &mut TestAppContext) {
    for platform in PLATFORMS {
        for name in bar_action_names(&bar(platform, cx)) {
            assert!(
                name != "dev::ToggleInspector" && !name.ends_with("::DumpView"),
                "{platform:?}: the bar has the debugging action {name}"
            );
        }
    }
}
