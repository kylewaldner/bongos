//! The Notes menu: its entries in order, that each one has a handler and none is removed, and that
//! its New Scratch Buffer entry opens a scratch buffer.

use bongos_buffers::ScratchBuffers;
use bongos_minibuffer::SessionView;
use gpui::{BorrowAppContext as _, Menu, MenuItem, TestAppContext, VisualTestContext};
use project::Project;
use settings::SettingsStore;
use workspace::MultiWorkspace;
use zed_actions::minibuffer;

use super::MenuPlatform;
use super::build;
use super::checks::{available_action_names, removed, unhandled};
use crate::zed::tests::init_test;

const NOTES: [&str; 9] = [
    "New Note=notes::New",
    "Find Note…=notes::List",
    "Open Default Note=notes::OpenDefault",
    "-",
    "New Scratch Buffer=buffer::NewScratch",
    "Scratch Buffers=buffer::Scratch",
    "-",
    "New Scratch Note=scratch::New",
    "Scratch Notes=scratch::List",
];

fn notes_menu(cx: &mut TestAppContext) -> Menu {
    cx.update(|cx| build(MenuPlatform::Linux, cx))
        .into_iter()
        .find(|menu| menu.name == "Notes")
        .expect("the bar has a Notes menu")
}

/// Starts the app state and the handlers of the whole app, with scratch buffers on.
fn start(cx: &mut TestAppContext) -> std::sync::Arc<workspace::AppState> {
    let app_state = init_test(cx);
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        crate::zed::init(cx);
        bongos_minibuffer::init(cx);
        bongos_emacs::init(cx);
        bongos_buffers_core::init(cx);
        bongos_buffers::init(cx);
        bongos_notes::init(cx);
        bongos_scratch::init(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.scratch_buffers.get_or_insert_default().enabled = Some(true);
                let minibuffer = content.minibuffer.get_or_insert_default();
                minibuffer.enabled_for = Some(vec!["scratch_buffer_name".to_string()]);
                minibuffer.style = Some(settings::MinibufferStyleContent::Minibuffer);
            });
        });
    });
    app_state
}

#[gpui::test]
fn the_notes_menu_is_in_order(cx: &mut TestAppContext) {
    let menu = notes_menu(cx);
    let lines: Vec<String> = menu
        .items
        .iter()
        .map(|item| match item {
            MenuItem::Action { name, action, .. } => format!("{name}={}", action.name()),
            MenuItem::Separator => "-".to_string(),
            MenuItem::Submenu(_) | MenuItem::SystemMenu(_) => panic!("unexpected menu entry"),
        })
        .collect();
    assert_eq!(lines, NOTES);
}

#[gpui::test]
async fn every_entry_of_the_notes_menu_has_a_handler_and_none_is_removed(cx: &mut TestAppContext) {
    let app_state = start(cx);
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let vcx = &mut VisualTestContext::from_window(*window, cx);
    let available = vcx.update(|window, cx| {
        window.draw(cx).clear();
        available_action_names(window, cx)
    });
    let menus = vec![notes_menu(cx)];
    assert_eq!(unhandled(&menus, &available), Vec::<String>::new());
    assert_eq!(removed(&menus), Vec::<String>::new());
}

#[gpui::test]
async fn the_new_scratch_buffer_entry_opens_a_scratch_buffer(cx: &mut TestAppContext) {
    let app_state = start(cx);
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let entry = notes_menu(cx)
        .items
        .into_iter()
        .find_map(|item| match item {
            MenuItem::Action { name, action, .. } if name == "New Scratch Buffer" => Some(action),
            _ => None,
        })
        .expect("the Notes menu has a New Scratch Buffer entry");
    let vcx = &mut VisualTestContext::from_window(*window, cx);
    let scratch_names = |vcx: &mut VisualTestContext| -> Vec<String> {
        vcx.read(|cx| {
            ScratchBuffers::global(cx)
                .map(|registry| registry.read(cx).names().map(str::to_string).collect())
                .unwrap_or_default()
        })
    };
    assert!(scratch_names(vcx).is_empty());
    vcx.update(|window, cx| {
        window.draw(cx).clear();
        window.dispatch_action(entry, cx)
    });
    vcx.run_until_parked();
    let prompt_open = vcx.read(|cx| workspace.read(cx).active_modal::<SessionView>(cx).is_some());
    assert!(prompt_open, "the entry asks for a name first");
    vcx.dispatch_action(minibuffer::Confirm);
    vcx.run_until_parked();
    assert_eq!(scratch_names(vcx).len(), 1);
}
