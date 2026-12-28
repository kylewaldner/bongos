//! The Chat menu: its entries in order, that every one has a handler and none is removed, and
//! that its New Chat entry runs the command `chat: new` runs.

use std::sync::Arc;

use gpui::{
    Action, BorrowAppContext as _, Entity, MenuItem, TestAppContext, VisualTestContext,
    WindowHandle,
};
use project::Project;
use settings::{Settings as _, SettingsStore};
use workspace::notifications::NotificationId;
use workspace::{AppState, MultiWorkspace, Workspace};

use super::{MenuPlatform, build, build_specs, chat, checks};

/// Every action entry of the Chat menu, in order, as `label=action`.
const CHAT_ENTRIES: [&str; 11] = [
    "New Chat=chat::New",
    "New Chat with Options…=chat::NewWithOptions",
    "Chats=chat::ShowList",
    "Switch Chat…=chat::OpenAny",
    "Next Chat=chat::Next",
    "Previous Chat=chat::Previous",
    "Close Chat=chat::Close",
    "Send Prompt=prompts::Send",
    "New Prompt=prompts::New",
    "Open Prompts=prompts::Open",
    "Use Prompt File…=prompts::UseFile",
];

fn flatten(items: &[MenuItem]) -> Vec<String> {
    items
        .iter()
        .filter_map(|item| match item {
            MenuItem::Action { name, action, .. } => Some(format!("{name}={}", action.name())),
            MenuItem::Submenu(_) | MenuItem::SystemMenu(_) | MenuItem::Separator => None,
        })
        .collect()
}

/// The built Chat menu.
fn chat_menu(cx: &mut gpui::App) -> gpui::Menu {
    build(MenuPlatform::Linux, cx)
        .into_iter()
        .find(|menu| menu.name.as_ref() == "Chat")
        .expect("the bar has a Chat menu")
}

/// The action of the entry labeled `label`, cloned from the built menu.
fn entry_action(menu: &gpui::Menu, label: &str) -> Box<dyn Action> {
    menu.items
        .iter()
        .find_map(|item| match item {
            MenuItem::Action { name, action, .. } if name.as_ref() == label => {
                Some(action.boxed_clone())
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("no entry {label}"))
}

/// The chat settings with chats off and no chat runtime (so no CLI is probed), the prompts
/// settings, and the app state.
fn init(cx: &mut TestAppContext) -> Arc<AppState> {
    cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette::init(cx);
        editor::init(cx);
        bongos_chat::ChatsSettings::register(cx);
        bongos_prompts::init(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.chats.get_or_insert_default().enabled = Some(false);
            });
        });
        app_state
    })
}

/// A window whose workspace has the chat and prompts commands, as the app's workspaces do.
async fn window(
    app_state: &Arc<AppState>,
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, VisualTestContext) {
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        bongos_chat::register(workspace);
        bongos_prompts::register(workspace);
        window.focus(&gpui::Focusable::focus_handle(workspace, cx), cx);
    });
    cx.run_until_parked();
    (workspace, cx)
}

#[gpui::test]
fn chat_lists_its_entries_in_order(cx: &mut TestAppContext) {
    let menu = cx.update(chat_menu);
    assert_eq!(flatten(&menu.items), CHAT_ENTRIES);
}

#[gpui::test]
async fn every_chat_entry_has_a_handler_and_none_is_removed(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let (_workspace, mut cx) = window(&app_state, cx).await;
    let (available, menus) = cx.update(|window, cx| {
        (
            checks::available_action_names(window, cx),
            build_specs(vec![chat::menu(MenuPlatform::Linux, cx)]),
        )
    });
    assert!(available.len() > 50, "only {} actions", available.len());
    assert_eq!(checks::unhandled(&menus, &available), Vec::<String>::new());
    assert_eq!(checks::removed(&menus), Vec::<String>::new());
}

/// The real `chat: new` handler answers: with no chat runtime it says so in a chat toast, which a
/// missing or other handler would not. (A started chat needs a real CLI process.)
#[gpui::test]
async fn new_chat_runs_the_command_chat_new_runs(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let (workspace, mut cx) = window(&app_state, cx).await;
    let toast = NotificationId::unique::<bongos_chat::ChatToast>();
    assert!(!workspace.read_with(&cx, |workspace, _| {
        workspace.notification_ids().contains(&toast)
    }));

    let action = cx.update(|_, cx| entry_action(&chat_menu(cx), "New Chat"));
    cx.update(|window, cx| window.dispatch_action(action, cx));
    cx.run_until_parked();

    assert!(
        workspace.read_with(&cx, |workspace, _| workspace
            .notification_ids()
            .contains(&toast)),
        "the chat command did not answer"
    );
}
