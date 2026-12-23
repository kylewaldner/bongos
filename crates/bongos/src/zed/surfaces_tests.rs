//! The project tree, the outline, the debugger and the git panel as surface buffers: shown in their
//! side windows while buffers are enabled; the tree, outline and git panel have no docked form.

use std::{path::Path, sync::Arc, time::Duration};

use bongos_buffers_core::{
    live::{self, LiveBuffers},
    surface::{SurfaceItem, surface_buffer},
};
use dap::adapters::DebugTaskDefinition;
use debugger_ui::debugger_panel::DebugPanel;
use editor::Editor;
use git_ui::{git_panel::GitPanel, project_diff::ProjectDiffToolbar};
use gpui::{
    AppContext as _, Axis, BorrowAppContext as _, Entity, Focusable as _, TestAppContext,
    VisualTestContext, WindowHandle,
};
use outline_panel::OutlinePanel;
use project::{Project, ProjectPath, WorktreeId};
use project_panel::ProjectPanel;
use serde_json::json;
use settings::{DockPosition, SettingsStore};
use settings_ui::SettingsWindow;
use task::SharedTaskContext;
use util::rel_path::rel_path;
use workspace::{AppState, Member, ModeName, MultiWorkspace, Pane, Workspace};

use super::{
    surfaces::{Show, ShowDebugger, ShowOutline, ShowPanel},
    tests::init_test,
};

const TREE_WIDTH: f32 = 320.;
const DEBUGGER_SIZE: f32 = 300.;

fn init(enabled: bool, cx: &mut TestAppContext) -> Arc<AppState> {
    let app_state = init_test(cx);
    cx.update(|cx| {
        bongos_buffers_core::init(cx);
        bongos_buffers::init(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.buffers.get_or_insert_default().enabled = Some(enabled);
                let tree = content.project_panel.get_or_insert_default();
                tree.default_width = Some(TREE_WIDTH);
                content.debugger.get_or_insert_default().dock = Some(DockPosition::Right);
            });
        });
        dap_adapters::init(cx);
    });
    app_state
}

/// Opens a window on a small project and waits for its panels or surfaces to be made.
async fn open_window(
    app_state: &AppState,
    cx: &mut TestAppContext,
) -> (WindowHandle<MultiWorkspace>, Entity<Workspace>, WorktreeId) {
    app_state
        .fs
        .as_fake()
        .insert_tree(
            "/root",
            json!({
                "a": { "b": { "c.txt": "c" } },
                "d": { "e.txt": "e" },
                "main.rs": "fn main() {}\n",
                "lib.rs": "pub fn lib() {}\n",
            }),
        )
        .await;
    let project = Project::test(app_state.fs.clone(), ["/root".as_ref()], cx).await;
    let worktree_id = project.read_with(cx, |project, cx| {
        project
            .worktrees(cx)
            .next()
            .expect("the project has a worktree")
            .read(cx)
            .id()
    });
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    cx.run_until_parked();
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window holds a workspace");
    (window, workspace, worktree_id)
}

fn focus_main_pane(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
    workspace.update_in(cx, |workspace, window, cx| {
        let pane = workspace
            .center_panes()
            .into_iter()
            .find(|pane| !pane.read(cx).is_dedicated())
            .expect("a main pane");
        window.focus(&pane.focus_handle(cx), cx);
    });
    cx.run_until_parked();
}

fn dispatch(action: impl gpui::Action, cx: &mut VisualTestContext) {
    cx.dispatch_action(action);
    cx.run_until_parked();
}

fn project_tree(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Option<Entity<ProjectPanel>> {
    workspace.read_with(cx, |workspace, cx| {
        workspace::buffers::surface::<ProjectPanel>(workspace, cx)
    })
}

fn outline(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<OutlinePanel> {
    workspace
        .read_with(cx, |workspace, cx| {
            workspace::buffers::surface::<OutlinePanel>(workspace, cx)
        })
        .expect("the outline surface exists")
}

/// The center group's root axis, its panes (`None` for a nested group) and its flexes.
fn root(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> (Axis, Vec<Option<Entity<Pane>>>, Vec<f32>) {
    workspace.read_with(cx, |workspace, _| match &workspace.center_group().root {
        Member::Axis(axis) => (
            axis.axis,
            axis.members
                .iter()
                .map(|member| match member {
                    Member::Pane(pane) => Some(pane.clone()),
                    Member::Axis(_) => None,
                })
                .collect(),
            axis.flexes.lock().clone(),
        ),
        Member::Pane(_) => panic!("the center group is a single pane"),
    })
}

fn docked<V: 'static>(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> bool {
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .all_docks()
            .iter()
            .any(|dock| dock.read(cx).panel_view::<V>().is_some())
    })
}

fn path(worktree_id: WorktreeId, path: &str) -> ProjectPath {
    ProjectPath {
        worktree_id,
        path: rel_path(path).into(),
    }
}

async fn open_file(
    workspace: &Entity<Workspace>,
    path: ProjectPath,
    cx: &mut VisualTestContext,
) -> Entity<Editor> {
    let task = workspace.update_in(cx, |workspace, window, cx| {
        workspace.open_path(path, None, true, window, cx)
    });
    let item = task.await.expect("the file opens");
    cx.run_until_parked();
    item.downcast::<Editor>().expect("an editor")
}

fn entry_id(
    workspace: &Entity<Workspace>,
    path: &ProjectPath,
    cx: &mut VisualTestContext,
) -> project::ProjectEntryId {
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .project()
            .read(cx)
            .entry_for_path(path, cx)
            .expect("the entry exists")
            .id
    })
}

#[gpui::test]
async fn project_tree_opens_at_its_side_and_width(cx: &mut TestAppContext) {
    let app_state = init(true, cx);
    let (window, workspace, _) = open_window(&app_state, cx).await;
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    assert!(!docked::<ProjectPanel>(&workspace, cx));
    assert!(!docked::<OutlinePanel>(&workspace, cx));
    let hidden = project_tree(&workspace, cx).expect("the tree is made hidden at setup");
    assert!(
        cx.update(|_, cx| surface_buffer::<ProjectPanel>(&workspace, cx))
            .is_some()
    );
    let main = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());

    focus_main_pane(&workspace, cx);
    dispatch(Show, cx);

    let (axis, panes, flexes) = root(&workspace, cx);
    assert_eq!(axis, Axis::Horizontal);
    assert_eq!(panes.len(), 2);
    assert_eq!(panes[0].as_ref(), Some(&main));
    let side = panes[1].clone().expect("the side pane");
    let shown = side.read_with(cx, |pane, cx| {
        assert!(pane.is_dedicated());
        assert_eq!(pane.items_len(), 1);
        pane.active_item()
            .and_then(|item| item.downcast::<SurfaceItem<ProjectPanel>>())
            .map(|item| item.read(cx).view().clone())
    });
    assert_eq!(shown, Some(hidden.clone()));
    let width = cx.update(|window, _| f32::from(window.viewport_size().width));
    let share = TREE_WIDTH / width;
    assert_eq!(flexes.len(), 2);
    assert!((flexes[0] - (1. - share) * 2.).abs() < 0.001, "{flexes:?}");
    assert!((flexes[1] - share * 2.).abs() < 0.001, "{flexes:?}");
    let focused = cx.update(|window, cx| {
        hidden
            .read(cx)
            .focus_handle(cx)
            .contains_focused(window, cx)
    });
    assert!(focused, "the tree is focused once shown");
}

#[gpui::test]
async fn opening_a_file_from_the_tree_lands_in_the_main_window(cx: &mut TestAppContext) {
    let app_state = init(true, cx);
    let (window, workspace, worktree_id) = open_window(&app_state, cx).await;
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    let main = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
    focus_main_pane(&workspace, cx);
    dispatch(Show, cx);
    let tree = project_tree(&workspace, cx).expect("the tree is shown");
    let side = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
    assert_ne!(side, main, "showing the tree selects its side window");

    let main_rs = entry_id(&workspace, &path(worktree_id, "main.rs"), cx);
    tree.update(cx, |_, cx| {
        cx.emit(project_panel::Event::OpenedEntry {
            entry_id: main_rs,
            focus_opened_item: true,
            allow_preview: false,
        })
    });
    cx.run_until_parked();

    let opened = main.read_with(cx, |pane, cx| {
        pane.active_item()
            .filter(|item| item.downcast::<Editor>().is_some())
            .and_then(|item| item.project_path(cx))
    });
    assert_eq!(opened, Some(path(worktree_id, "main.rs")));
    side.read_with(cx, |pane, _| {
        assert_eq!(pane.items_len(), 1, "the side window holds only the tree");
    });
    assert_eq!(
        workspace.read_with(cx, |workspace, _| workspace.center_panes().len()),
        2
    );
}

#[gpui::test]
async fn project_tree_shown_twice_is_selected_not_duplicated(cx: &mut TestAppContext) {
    let app_state = init(true, cx);
    let (window, workspace, _) = open_window(&app_state, cx).await;
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    focus_main_pane(&workspace, cx);
    dispatch(Show, cx);
    let tree = project_tree(&workspace, cx).expect("the tree is shown");
    let side = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());

    focus_main_pane(&workspace, cx);
    dispatch(Show, cx);

    assert_eq!(project_tree(&workspace, cx), Some(tree));
    assert_eq!(
        workspace.read_with(cx, |workspace, _| workspace.center_panes().len()),
        2
    );
    assert_eq!(
        workspace.read_with(cx, |workspace, _| workspace.active_pane().clone()),
        side,
        "the second show selects the side window"
    );
    side.read_with(cx, |pane, _| assert_eq!(pane.items_len(), 1));
    let id = cx
        .update(|_, cx| surface_buffer::<ProjectPanel>(&workspace, cx))
        .expect("the tree buffer");
    let held = cx.update(|_, cx| {
        LiveBuffers::global(cx)
            .expect("the registry")
            .read(cx)
            .held_views(id)
            .len()
    });
    assert_eq!(held, 1);
}

#[gpui::test]
async fn kill_and_show_restore_the_tree_expanded_state(cx: &mut TestAppContext) {
    let app_state = init(true, cx);
    let (window, workspace, worktree_id) = open_window(&app_state, cx).await;
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    focus_main_pane(&workspace, cx);
    dispatch(Show, cx);
    let tree = project_tree(&workspace, cx).expect("the tree is shown");
    let a = entry_id(&workspace, &path(worktree_id, "a"), cx);
    let d = entry_id(&workspace, &path(worktree_id, "d"), cx);
    tree.update(cx, |tree, cx| {
        tree.select_path_for_test(path(worktree_id, "a"), cx)
    });
    dispatch(project_panel::ExpandSelectedEntry, cx);
    let expanded = tree.read_with(cx, |tree, _| tree.expanded_dir_ids());
    let in_worktree = expanded.get(&worktree_id).cloned().unwrap_or_default();
    assert!(in_worktree.contains(&a), "{in_worktree:?}");
    assert!(!in_worktree.contains(&d), "{in_worktree:?}");

    // `C-x k` with the tree focused.
    dispatch(bongos_buffers::actions::KillBuffer, cx);
    assert_eq!(project_tree(&workspace, cx), None, "the tree is killed");
    drop(tree);
    cx.run_until_parked();

    focus_main_pane(&workspace, cx);
    dispatch(Show, cx);
    let again = project_tree(&workspace, cx).expect("showing makes the tree again");
    let restored = again.read_with(cx, |tree, _| tree.expanded_dir_ids());
    assert_eq!(restored.get(&worktree_id), Some(&in_worktree));
}

#[gpui::test]
async fn outline_follows_the_active_editor_of_the_main_window(cx: &mut TestAppContext) {
    let app_state = init(true, cx);
    let (window, workspace, worktree_id) = open_window(&app_state, cx).await;
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    let main_rs = open_file(&workspace, path(worktree_id, "main.rs"), cx).await;

    dispatch(ShowOutline, cx);
    let outline = outline(&workspace, cx);
    let side = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
    assert!(side.read_with(cx, |pane, _| pane.is_dedicated()));
    assert_eq!(
        outline.read_with(cx, |outline, _| outline.active_editor()),
        Some(main_rs),
        "focused in its side window, the outline shows the main window's editor"
    );

    focus_main_pane(&workspace, cx);
    let lib_rs = open_file(&workspace, path(worktree_id, "lib.rs"), cx).await;
    assert_eq!(
        outline.read_with(cx, |outline, _| outline.active_editor()),
        Some(lib_rs.clone())
    );

    cx.update(|window, cx| window.focus(&outline.read(cx).focus_handle(cx), cx));
    cx.run_until_parked();
    assert_eq!(
        outline.read_with(cx, |outline, _| outline.active_editor()),
        Some(lib_rs)
    );
}

fn debugger(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Option<Entity<DebugPanel>> {
    workspace.read_with(cx, |workspace, cx| {
        workspace::buffers::surface::<DebugPanel>(workspace, cx)
    })
}

/// Starts a debug session on the fake adapter, through the workspace's debugger provider, and
/// waits for it to be registered in the debugger panel.
fn start_session(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
    let scenario = DebugTaskDefinition {
        adapter: "fake-adapter".into(),
        label: "test".into(),
        config: json!({ "request": "launch" }),
        tcp_connection: None,
    }
    .to_scenario();
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.start_debug_session(
            scenario,
            SharedTaskContext::default(),
            None,
            None,
            window,
            cx,
        )
    });
    cx.run_until_parked();
}

/// The id of the debugger panel's active session.
fn active_session(
    panel: &Entity<DebugPanel>,
    cx: &mut VisualTestContext,
) -> Option<gpui::EntityId> {
    panel.read_with(cx, |panel, _| {
        panel.active_session().map(|session| session.entity_id())
    })
}

/// The panes of the workspace that show the debugger buffer, one per held view.
fn debugger_shown_in(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Vec<Option<Entity<Pane>>> {
    let id = cx
        .update(|_, cx| surface_buffer::<DebugPanel>(workspace, cx))
        .expect("the debugger buffer");
    cx.update(|_, cx| {
        LiveBuffers::global(cx)
            .expect("the registry")
            .read(cx)
            .held_views(id)
            .iter()
            .map(|view| view.pane.as_ref().and_then(|pane| pane.upgrade()))
            .collect()
    })
}

/// Hides the debugger buffer's view, keeping the buffer.
fn hide_debugger(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
    let id = cx
        .update(|_, cx| surface_buffer::<DebugPanel>(workspace, cx))
        .expect("the debugger buffer");
    let item = cx.update(|_, cx| {
        LiveBuffers::global(cx)
            .expect("the registry")
            .read(cx)
            .held_views(id)
            .first()
            .expect("a held view")
            .item
            .boxed_clone()
    });
    cx.update(|window, cx| live::hide(item.as_ref(), window, cx));
    cx.run_until_parked();
    assert_eq!(debugger_shown_in(workspace, cx), vec![None]);
}

#[gpui::test]
async fn debugger_opens_at_its_side(cx: &mut TestAppContext) {
    let app_state = init(true, cx);
    let (window, workspace, _) = open_window(&app_state, cx).await;
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    assert!(!docked::<DebugPanel>(&workspace, cx));
    let hidden = debugger(&workspace, cx).expect("the debugger is made hidden at setup");
    let main = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());

    focus_main_pane(&workspace, cx);
    dispatch(ShowDebugger, cx);

    let (axis, panes, flexes) = root(&workspace, cx);
    assert_eq!(axis, Axis::Horizontal);
    assert_eq!(panes.len(), 2);
    assert_eq!(panes[0].as_ref(), Some(&main));
    let side = panes[1].clone().expect("the side pane");
    let shown = side.read_with(cx, |pane, cx| {
        assert!(pane.is_dedicated());
        assert_eq!(pane.items_len(), 1);
        pane.active_item()
            .and_then(|item| item.downcast::<SurfaceItem<DebugPanel>>())
            .map(|item| item.read(cx).view().clone())
    });
    assert_eq!(shown, Some(hidden));
    let width = cx.update(|window, _| f32::from(window.viewport_size().width));
    let share = DEBUGGER_SIZE / width;
    assert_eq!(flexes.len(), 2);
    assert!((flexes[0] - (1. - share) * 2.).abs() < 0.001, "{flexes:?}");
    assert!((flexes[1] - share * 2.).abs() < 0.001, "{flexes:?}");
}

#[gpui::test]
async fn session_started_while_hidden_shows_in_the_debugger_on_show(cx: &mut TestAppContext) {
    let app_state = init(true, cx);
    let (window, workspace, _) = open_window(&app_state, cx).await;
    let _sessions = project::debugger::test::intercept_debug_sessions(cx, |_| {});
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    let panel = debugger(&workspace, cx).expect("the debugger is made hidden at setup");
    assert_eq!(active_session(&panel, cx), None);

    start_session(&workspace, cx);
    let session = active_session(&panel, cx).expect("the session lands in the hidden panel");
    assert_eq!(debugger(&workspace, cx), Some(panel.clone()));

    hide_debugger(&workspace, cx);
    focus_main_pane(&workspace, cx);
    dispatch(ShowDebugger, cx);

    assert_eq!(debugger(&workspace, cx), Some(panel.clone()));
    assert_eq!(active_session(&panel, cx), Some(session));
    let side = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
    assert!(side.read_with(cx, |pane, _| pane.is_dedicated()));
    assert_eq!(debugger_shown_in(&workspace, cx), vec![Some(side.clone())]);
    side.read_with(cx, |pane, _| assert_eq!(pane.items_len(), 1));

    // Shown again, the show command selects the side window and makes no second view.
    focus_main_pane(&workspace, cx);
    dispatch(ShowDebugger, cx);
    assert_eq!(
        workspace.read_with(cx, |workspace, _| workspace.active_pane().clone()),
        side
    );
    assert_eq!(debugger_shown_in(&workspace, cx), vec![Some(side)]);
}

#[gpui::test]
async fn rerun_reaches_the_hidden_debugger(cx: &mut TestAppContext) {
    let app_state = init(true, cx);
    let (window, workspace, _) = open_window(&app_state, cx).await;
    let _sessions = project::debugger::test::intercept_debug_sessions(cx, |_| {});
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    let panel = debugger(&workspace, cx).expect("the debugger is made hidden at setup");
    start_session(&workspace, cx);
    let first = active_session(&panel, cx).expect("the first session");

    hide_debugger(&workspace, cx);
    focus_main_pane(&workspace, cx);
    dispatch(debugger_ui::Rerun, cx);

    let second = active_session(&panel, cx).expect("the rerun session");
    assert_ne!(
        second, first,
        "the rerun started a session in the hidden panel"
    );
}

#[gpui::test]
async fn debugger_is_listed_in_the_buffer_list(cx: &mut TestAppContext) {
    let app_state = init(true, cx);
    let (window, workspace, _) = open_window(&app_state, cx).await;
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    let id = cx
        .update(|_, cx| surface_buffer::<DebugPanel>(&workspace, cx))
        .expect("the debugger buffer");
    let row = cx
        .update(|_, cx| live::list(cx))
        .into_iter()
        .find(|row| row.id == id)
        .expect("the debugger is in the buffer list while hidden");
    assert_eq!(row.name.as_ref(), "Debugger");
    assert_eq!(row.mode, ModeName::new("debugger-mode"));
    assert_eq!(row.kind, "surface");
    assert!(row.shown_in.is_empty());
}

fn settings_view(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Option<Entity<SettingsWindow>> {
    workspace.read_with(cx, |workspace, cx| {
        workspace::buffers::surface::<SettingsWindow>(workspace, cx)
    })
}

/// The panes of the workspace that show the settings buffer, one per held view.
fn settings_shown_in(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Vec<Option<Entity<Pane>>> {
    let id = cx
        .update(|_, cx| surface_buffer::<SettingsWindow>(workspace, cx))
        .expect("the settings buffer");
    cx.update(|_, cx| {
        LiveBuffers::global(cx)
            .expect("the registry")
            .read(cx)
            .held_views(id)
            .iter()
            .map(|view| view.pane.as_ref().and_then(|pane| pane.upgrade()))
            .collect()
    })
}

fn settings_windows(cx: &mut VisualTestContext) -> usize {
    cx.update(|_, cx| {
        cx.windows()
            .into_iter()
            .filter(|window| window.downcast::<SettingsWindow>().is_some())
            .count()
    })
}

#[gpui::test]
async fn opening_settings_shows_a_settings_mode_buffer(cx: &mut TestAppContext) {
    let app_state = init(true, cx);
    cx.update(|cx| settings_ui::init(cx));
    let (window, workspace, _) = open_window(&app_state, cx).await;
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    assert_eq!(
        settings_view(&workspace, cx),
        None,
        "none is made before the command"
    );

    focus_main_pane(&workspace, cx);
    dispatch(zed_actions::OpenSettings, cx);

    let view = settings_view(&workspace, cx).expect("the settings are shown as a buffer");
    assert_eq!(settings_windows(cx), 0, "no window of their own opens");
    let id = cx
        .update(|_, cx| surface_buffer::<SettingsWindow>(&workspace, cx))
        .expect("the settings buffer");
    let row = cx
        .update(|_, cx| live::list(cx))
        .into_iter()
        .find(|row| row.id == id)
        .expect("the settings are in the buffer list");
    assert_eq!(row.mode, ModeName::new("settings-mode"));
    assert_eq!(row.kind, "surface");
    let shown = settings_shown_in(&workspace, cx);
    assert_eq!(shown.len(), 1);
    let side = shown[0].clone().expect("a pane shows the settings");
    assert!(side.read_with(cx, |pane, _| pane.is_dedicated()));
    let focused =
        cx.update(|window, cx| view.read(cx).focus_handle(cx).contains_focused(window, cx));
    assert!(focused || side == workspace.read_with(cx, |w, _| w.active_pane().clone()));

    // A second command selects the one buffer.
    focus_main_pane(&workspace, cx);
    dispatch(zed_actions::OpenSettings, cx);
    assert_eq!(settings_view(&workspace, cx), Some(view));
    assert_eq!(settings_shown_in(&workspace, cx).len(), 1);
}

#[gpui::test]
async fn splitting_right_moves_the_settings(cx: &mut TestAppContext) {
    let app_state = init(true, cx);
    cx.update(|cx| {
        settings_ui::init(cx);
        bongos_window::init(cx);
    });
    let (window, workspace, _) = open_window(&app_state, cx).await;
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    focus_main_pane(&workspace, cx);
    dispatch(zed_actions::OpenSettings, cx);
    let before = settings_shown_in(&workspace, cx);
    assert_eq!(before.len(), 1);

    // `C-x 3` with the settings focused.
    dispatch(bongos_window::actions::SplitWindowRight, cx);

    let after = settings_shown_in(&workspace, cx);
    assert_eq!(after.len(), 1, "the one view moves, none is added");
    assert_ne!(after, before, "the settings are in the new window");
    assert!(after[0].is_some());
}

#[gpui::test]
async fn killing_the_settings_and_opening_them_again_works(cx: &mut TestAppContext) {
    let app_state = init(true, cx);
    cx.update(|cx| settings_ui::init(cx));
    let (window, workspace, _) = open_window(&app_state, cx).await;
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    focus_main_pane(&workspace, cx);
    dispatch(zed_actions::OpenSettings, cx);
    let first = settings_view(&workspace, cx).expect("the settings are shown");

    // `C-x k` with the settings focused.
    dispatch(bongos_buffers::actions::KillBuffer, cx);
    assert_eq!(
        settings_view(&workspace, cx),
        None,
        "the settings are killed"
    );
    drop(first);
    cx.run_until_parked();

    focus_main_pane(&workspace, cx);
    dispatch(zed_actions::OpenSettings, cx);
    assert!(
        settings_view(&workspace, cx).is_some(),
        "opening makes them again"
    );
    assert_eq!(settings_shown_in(&workspace, cx).len(), 1);
    assert_eq!(settings_windows(cx), 0);
}

#[gpui::test]
async fn off_the_settings_open_in_a_window(cx: &mut TestAppContext) {
    let app_state = init(false, cx);
    cx.update(|cx| settings_ui::init(cx));
    let (window, workspace, _) = open_window(&app_state, cx).await;
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    focus_main_pane(&workspace, cx);
    dispatch(zed_actions::OpenSettings, cx);

    assert_eq!(
        settings_windows(cx),
        1,
        "the settings open in a window of their own"
    );
    assert!(
        cx.update(|_, cx| surface_buffer::<SettingsWindow>(&workspace, cx))
            .is_none()
    );
    assert_eq!(
        workspace.read_with(cx, |workspace, _| workspace.center_panes().len()),
        1
    );
}

const GIT_WIDTH: f32 = 280.;

/// Like [`init`], with the git panel at [`GIT_WIDTH`].
fn init_git(enabled: bool, cx: &mut TestAppContext) -> Arc<AppState> {
    let app_state = init(enabled, cx);
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let git = content.git_panel.get_or_insert_default();
                git.default_width = Some(GIT_WIDTH);
            });
        });
    });
    app_state
}

/// Opens a window on a repository with one changed and one new file, and waits for its scan.
async fn open_repo_window(
    app_state: &AppState,
    cx: &mut TestAppContext,
) -> (WindowHandle<MultiWorkspace>, Entity<Workspace>) {
    let fs = app_state.fs.as_fake();
    fs.insert_tree(
        "/repo",
        json!({
            ".git": {},
            "changed.txt": "new text\n",
            "added.txt": "added\n",
        }),
    )
    .await;
    fs.set_head_and_index_for_repo(
        Path::new("/repo/.git"),
        &[("changed.txt", "old text\n".into())],
    );
    let project = Project::test(app_state.fs.clone(), ["/repo".as_ref()], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    cx.run_until_parked();
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window holds a workspace");
    (window, workspace)
}

fn git_surface(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Option<Entity<GitPanel>> {
    workspace.read_with(cx, |workspace, cx| {
        workspace::buffers::surface::<GitPanel>(workspace, cx)
    })
}

/// Lets the git panel's debounced refresh run.
fn settle(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
}

fn staged_count(panel: &Entity<GitPanel>, cx: &mut VisualTestContext) -> usize {
    panel.read_with(cx, |panel, _| panel.total_staged_count())
}

/// The pane showing the git surface, if one does.
fn git_pane(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<Entity<Pane>> {
    workspace.read_with(cx, |workspace, cx| {
        workspace.center_panes().into_iter().find(|pane| {
            pane.read(cx)
                .items()
                .any(|item| item.downcast::<SurfaceItem<GitPanel>>().is_some())
        })
    })
}

#[gpui::test]
async fn git_surface_opens_at_its_side_and_width(cx: &mut TestAppContext) {
    let app_state = init_git(true, cx);
    let (window, workspace) = open_repo_window(&app_state, cx).await;
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    assert!(!docked::<GitPanel>(&workspace, cx));
    let hidden = git_surface(&workspace, cx).expect("the git surface is made hidden at setup");
    let main = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());

    focus_main_pane(&workspace, cx);
    dispatch(ShowPanel, cx);

    let (axis, panes, flexes) = root(&workspace, cx);
    assert_eq!(axis, Axis::Horizontal);
    assert_eq!(panes.len(), 2);
    assert_eq!(
        panes[0].as_ref(),
        Some(&main),
        "the git surface is on the right"
    );
    let side = panes[1].clone().expect("the side pane");
    let shown = side.read_with(cx, |pane, cx| {
        assert!(pane.is_dedicated());
        assert_eq!(pane.items_len(), 1);
        pane.active_item()
            .and_then(|item| item.downcast::<SurfaceItem<GitPanel>>())
            .map(|item| item.read(cx).view().clone())
    });
    assert_eq!(shown, Some(hidden.clone()));
    let width = cx.update(|window, _| f32::from(window.viewport_size().width));
    let share = GIT_WIDTH / width;
    assert!((flexes[0] - (1. - share) * 2.).abs() < 0.001, "{flexes:?}");
    assert!((flexes[1] - share * 2.).abs() < 0.001, "{flexes:?}");
    let focused = cx.update(|window, cx| {
        hidden
            .read(cx)
            .focus_handle(cx)
            .contains_focused(window, cx)
    });
    assert!(focused, "the git surface is focused once shown");
}

#[gpui::test]
async fn git_surface_keeps_its_staged_state_across_a_hide_and_show(cx: &mut TestAppContext) {
    let app_state = init_git(true, cx);
    let (window, workspace) = open_repo_window(&app_state, cx).await;
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    focus_main_pane(&workspace, cx);
    dispatch(ShowPanel, cx);
    let panel = git_surface(&workspace, cx).expect("the git surface is shown");
    settle(cx);
    assert_eq!(staged_count(&panel, cx), 0);

    panel.update_in(cx, |panel, window, cx| {
        panel.stage_all(&git::StageAll, window, cx)
    });
    settle(cx);
    let staged = staged_count(&panel, cx);
    assert_eq!(staged, 2, "both changes are staged");

    workspace.update_in(cx, |workspace, window, cx| {
        workspace::buffers::close_surface::<GitPanel>(workspace, window, cx)
    });
    cx.run_until_parked();
    assert_eq!(git_pane(&workspace, cx), None, "the git surface is hidden");
    assert_eq!(git_surface(&workspace, cx), Some(panel.clone()));

    focus_main_pane(&workspace, cx);
    dispatch(ShowPanel, cx);
    assert!(
        git_pane(&workspace, cx).is_some(),
        "the git surface is shown again"
    );
    assert_eq!(git_surface(&workspace, cx), Some(panel.clone()));
    assert_eq!(staged_count(&panel, cx), staged);
}

#[gpui::test]
async fn project_diff_stage_all_reaches_the_hidden_git_surface(cx: &mut TestAppContext) {
    let app_state = init_git(true, cx);
    let (window, workspace) = open_repo_window(&app_state, cx).await;
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    settle(cx);
    let panel = git_surface(&workspace, cx).expect("the git surface is made hidden at setup");
    assert_eq!(git_pane(&workspace, cx), None);
    assert_eq!(staged_count(&panel, cx), 0);

    let toolbar = workspace.update(cx, |workspace, cx| {
        cx.new(|cx| ProjectDiffToolbar::new(workspace, cx))
    });
    cx.update(|window, cx| toolbar.update(cx, |toolbar, cx| toolbar.stage_all(window, cx)));
    settle(cx);

    assert_eq!(staged_count(&panel, cx), 2);
    assert_eq!(
        git_pane(&workspace, cx),
        None,
        "staging does not show the surface"
    );
}

#[gpui::test]
async fn git_surface_is_listed_in_the_buffer_switcher(cx: &mut TestAppContext) {
    let app_state = init_git(true, cx);
    let (window, workspace) = open_repo_window(&app_state, cx).await;
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    let id = cx
        .update(|_, cx| surface_buffer::<GitPanel>(&workspace, cx))
        .expect("the git buffer");
    // `C-x b` lists every row of the live registry while buffers are enabled.
    let row = cx
        .update(|_, cx| live::list(cx))
        .into_iter()
        .find(|row| row.id == id)
        .expect("the git buffer is listed");
    assert_eq!(row.name.as_ref(), "Git");
    assert_eq!(row.mode, ModeName::new("git-mode"));
    assert!(row.shown_in.is_empty(), "listed while hidden");
}

#[gpui::test]
async fn git_surface_without_a_repository_holds_focus(cx: &mut TestAppContext) {
    let app_state = init_git(true, cx);
    let (window, workspace, _) = open_window(&app_state, cx).await;
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    focus_main_pane(&workspace, cx);
    dispatch(ShowPanel, cx);

    let panel = git_surface(&workspace, cx).expect("the git surface is shown");
    assert!(git_pane(&workspace, cx).is_some());
    let focused =
        cx.update(|window, cx| panel.read(cx).focus_handle(cx).contains_focused(window, cx));
    assert!(focused, "with no repository the panel itself takes focus");
}

/// The expand-commit-editor command run from the git panel's side window opens the commit modal
/// over the panel shown there; no dock is involved.
#[gpui::test]
async fn commit_modal_opens_from_the_git_side_window(cx: &mut TestAppContext) {
    let app_state = init_git(true, cx);
    let (window, workspace) = open_repo_window(&app_state, cx).await;
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    focus_main_pane(&workspace, cx);
    dispatch(ShowPanel, cx);
    let panel = git_surface(&workspace, cx).expect("the git surface is shown");
    let side = git_pane(&workspace, cx).expect("the git side window");
    assert!(side.read_with(cx, |pane, _| pane.is_dedicated()));
    let in_side = cx.update(|window, cx| side.focus_handle(cx).contains_focused(window, cx));
    assert!(in_side, "focus is in the side window");
    let has_modal = |cx: &mut VisualTestContext| {
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.has_active_modal(window, cx)
        })
    };
    assert!(!has_modal(cx));

    dispatch(git::ExpandCommitEditor, cx);

    assert!(has_modal(cx), "the commit modal is open");
    assert_eq!(git_surface(&workspace, cx), Some(panel));
    assert_eq!(
        git_pane(&workspace, cx),
        Some(side),
        "the panel stays in its side window"
    );
    assert!(!docked::<GitPanel>(&workspace, cx));
}

/// The show commands open the project tree, the outline and the git panel as buffers in their own
/// side windows, each focused as it is shown, and nothing is docked.
#[gpui::test]
async fn the_show_commands_open_each_buffer(cx: &mut TestAppContext) {
    let app_state = init_git(true, cx);
    let (window, workspace) = open_repo_window(&app_state, cx).await;
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    assert!(!docked::<ProjectPanel>(&workspace, cx));
    assert!(!docked::<OutlinePanel>(&workspace, cx));
    assert!(!docked::<GitPanel>(&workspace, cx));

    let tree = project_tree(&workspace, cx).expect("the tree is made hidden at setup");
    let outline = outline(&workspace, cx);
    let git = git_surface(&workspace, cx).expect("the git surface is made hidden at setup");

    focus_main_pane(&workspace, cx);
    dispatch(Show, cx);
    let focused =
        cx.update(|window, cx| tree.read(cx).focus_handle(cx).contains_focused(window, cx));
    assert!(focused, "the tree is focused once shown");

    focus_main_pane(&workspace, cx);
    dispatch(ShowOutline, cx);
    let focused = cx.update(|window, cx| {
        outline
            .read(cx)
            .focus_handle(cx)
            .contains_focused(window, cx)
    });
    assert!(focused, "the outline is focused once shown");

    focus_main_pane(&workspace, cx);
    dispatch(ShowPanel, cx);
    let focused =
        cx.update(|window, cx| git.read(cx).focus_handle(cx).contains_focused(window, cx));
    assert!(focused, "the git surface is focused once shown");

    assert_eq!(project_tree(&workspace, cx), Some(tree));
    assert!(!docked::<ProjectPanel>(&workspace, cx));
    assert!(!docked::<OutlinePanel>(&workspace, cx));
    assert!(!docked::<GitPanel>(&workspace, cx));
}

/// Settings written while the panels were docked still hold `dock` and `button` keys: they load,
/// are ignored, and the width the side windows read is kept.
#[gpui::test]
async fn old_settings_with_a_dock_and_a_button_still_load(cx: &mut TestAppContext) {
    init_test(cx);
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store
                .set_user_settings(
                    r#"{
                        "project_panel": { "dock": "left", "button": false, "default_width": 411 },
                        "outline_panel": { "dock": "left", "button": false, "default_width": 412 },
                        "git_panel": { "dock": "left", "button": false, "default_width": 413 }
                    }"#,
                    cx,
                )
                .expect("settings with the removed keys load");
        });
        use settings::Settings as _;
        assert_eq!(
            project_panel::project_panel_settings::ProjectPanelSettings::get_global(cx)
                .default_width,
            gpui::px(411.)
        );
        assert_eq!(
            outline_panel::outline_panel_settings::OutlinePanelSettings::get_global(cx)
                .default_width,
            gpui::px(412.)
        );
        assert_eq!(
            git_ui::git_panel_settings::GitPanelSettings::get_global(cx).default_width,
            gpui::px(413.)
        );
    });
}
