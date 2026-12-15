//! The panels a new workspace gets: no terminal panel while buffers are enabled, since terminals
//! are buffers then; the terminal panel while they are off.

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

#[gpui::test]
async fn a_new_workspace_has_no_terminal_panel_while_buffers_are_enabled(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    cx.update(bongos_buffers_core::init);

    set_buffers_enabled(false, cx);
    let off = new_workspace(&app_state, cx).await;
    off.read_with(cx, |workspace, cx| {
        assert!(
            terminals::panel(workspace, cx).is_some(),
            "while buffers are off a workspace gets the terminal panel"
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
            terminals::panel(workspace, cx).is_none(),
            "while buffers are enabled a workspace gets no terminal panel"
        );
    });
}
