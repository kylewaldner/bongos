//! The panels a new workspace gets: no terminal panel, since terminals are buffers.

use gpui::{BorrowAppContext as _, Entity, TestAppContext};
use project::Project;
use project_panel::ProjectPanel;
use settings::SettingsStore;
use terminal_view::terminals;
use workspace::{AppState, MultiWorkspace, Workspace};

use super::tests::init_test;

fn set_buffers_enabled(enabled: bool, cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.buffers.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
}

/// Opens a window on an empty project and waits for its panels to load.
async fn new_workspace(app_state: &AppState, cx: &mut TestAppContext) -> Entity<Workspace> {
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    cx.run_until_parked();
    window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window holds a workspace")
}

/// Whether a dock of `workspace` holds the terminal panel, by its persistent name.
fn holds_terminal_panel(workspace: &Workspace, cx: &gpui::App) -> bool {
    workspace.all_docks().iter().any(|dock| {
        dock.read(cx)
            .panels()
            .any(|panel| panel.persistent_name() == "TerminalPanel")
    })
}

/// A fresh profile has no terminal until one is opened, whatever `buffers.enabled` says: the
/// terminal panel is gone, so a new workspace has neither it nor a terminal buffer.
#[gpui::test]
async fn a_new_workspace_has_no_terminal_panel_or_terminal(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    cx.update(bongos_buffers_core::init);

    set_buffers_enabled(false, cx);
    let off = new_workspace(&app_state, cx).await;
    off.read_with(cx, |workspace, cx| {
        assert!(
            !holds_terminal_panel(workspace, cx),
            "with buffers off a workspace gets no terminal panel"
        );
    });

    set_buffers_enabled(true, cx);
    let enabled = new_workspace(&app_state, cx).await;
    enabled.read_with(cx, |workspace, cx| {
        assert!(
            workspace::buffers::surface::<ProjectPanel>(workspace, cx).is_some(),
            "the other panels load"
        );
        assert!(
            !holds_terminal_panel(workspace, cx),
            "with buffers enabled a workspace gets no terminal panel"
        );
        assert!(
            terminals::terminal_views(workspace, cx).is_empty(),
            "a new workspace has no terminal"
        );
    });
    let terminal_buffers = cx.update(|cx| {
        bongos_buffers_core::live::list(cx)
            .into_iter()
            .filter(|row| row.kind == "terminal")
            .count()
    });
    assert_eq!(
        terminal_buffers, 0,
        "no terminal buffer exists until one is opened"
    );
}

/// The names of every action item of `menu` and its submenus, with the item's label.
fn menu_actions(menu: &gpui::Menu, out: &mut Vec<(String, String)>) {
    for item in &menu.items {
        match item {
            gpui::MenuItem::Action { name, action, .. } => {
                out.push((name.to_string(), action.name().to_string()));
            }
            gpui::MenuItem::Submenu(submenu) => menu_actions(submenu, out),
            gpui::MenuItem::Separator | gpui::MenuItem::SystemMenu(_) => {}
        }
    }
}

/// The app menu has no entry for the terminal panel: no label and no action of its namespace.
#[gpui::test]
fn the_app_menu_has_no_terminal_panel_entry(cx: &mut TestAppContext) {
    let menus = cx.update(super::app_menus::app_menus);
    let mut actions = Vec::new();
    for menu in &menus {
        menu_actions(menu, &mut actions);
    }
    assert!(!actions.is_empty(), "the app menu has action items");
    for (label, action) in &actions {
        assert!(
            !label.contains("Terminal Panel"),
            "the menu item {label:?} names the terminal panel"
        );
        assert!(
            !action.starts_with("terminal_panel::"),
            "the menu item {label:?} runs the terminal panel action {action}"
        );
    }
}
