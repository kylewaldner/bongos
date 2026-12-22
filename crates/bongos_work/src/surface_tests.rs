//! The Work view as a buffer: `work: show` opens it in a window on the left, it moves with
//! `C-x 2`, a killed one comes back with the same tree, `C-x b` finds it, filter commands reach it
//! while hidden, and with buffers off the panel is still added.

use bongos_buffers_core::live;
use bongos_buffers_core::surface::SurfaceItem;
use bongos_navigation::actions::SwitchBuffer;
use bongos_window::actions::SplitWindowBelow;
use fs::RealFs;
use gpui::{
    AppContext as _, Axis, Entity, Focusable as _, TestAppContext, UpdateGlobal as _,
    VisualTestContext,
};
use project::Project;
use settings::{Settings as _, SettingsStore};
use std::sync::Arc;
use tempfile::TempDir;
use workspace::{AppState, Member, MinibufferRouting, MultiWorkspace, Pane, Workspace};
use zed_actions::minibuffer;

use crate::command_tests::{dispatch, seed, wait_until};
use crate::commands::{init_palette, register};
use crate::panel::{WorkPanel, init_panel};
use crate::store_tests::{canonical, set_enabled};
use crate::{GlobalWorkStore, WorkDirs, WorkSettings, WorkStore};

const WIDTH: f32 = 280.;

/// A window on a seeded tree with the Work view set up the way the app does, and buffers on when
/// `buffers` is true.
struct Harness {
    workspace: Entity<Workspace>,
    _temp: TempDir,
}

async fn harness(buffers: bool, cx: &mut TestAppContext) -> (Harness, &mut VisualTestContext) {
    harness_with(Some(buffers), cx).await
}

/// [`harness`] with `buffers.enabled` left at its default when `buffers` is `None`.
async fn harness_with(
    buffers: Option<bool>,
    cx: &mut TestAppContext,
) -> (Harness, &mut VisualTestContext) {
    cx.executor().allow_parking();
    let temp = TempDir::new().unwrap();
    let root = canonical(&temp).join("work");
    seed(&root);
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        editor::init(cx);
        command_palette_hooks::init(cx);
        bongos_minibuffer::init(cx);
        bongos_emacs::init(cx);
        bongos_navigation::init(cx);
        bongos_buffers_core::init(cx);
        bongos_window::init(cx);
        bongos_buffers::init(cx);
        cx.default_global::<MinibufferRouting>();
        WorkSettings::register(cx);
        app_state
    });
    set_enabled(cx, true);
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                if buffers.is_some() {
                    content.buffers.get_or_insert_default().enabled = buffers;
                }
                content.work.get_or_insert_default().default_width = Some(WIDTH);
                let minibuffer = content.minibuffer.get_or_insert_default();
                minibuffer.enabled_for =
                    Some(vec!["switch_buffer".to_string(), "work".to_string()]);
                minibuffer.style = Some(settings::MinibufferStyleContent::Minibuffer);
            });
        });
    });
    let fs = Arc::new(RealFs::new(None, cx.executor()));
    let store = cx.new(|cx| WorkStore::new(fs, WorkDirs::for_test(root), cx));
    cx.update(|cx| {
        cx.set_global(GlobalWorkStore(store.clone()));
        init_palette(cx);
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
        let multi_workspace = MultiWorkspace::test_new(project.clone(), window, cx);
        multi_workspace.workspace().update(cx, |workspace, cx| {
            register(workspace);
            init_panel(workspace, window, cx);
        });
        multi_workspace
    });
    let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
    workspace.update_in(cx, |workspace, window, cx| {
        window.focus(&workspace.focus_handle(cx), cx)
    });
    wait_until(cx, "the first load", |cx| {
        store.read_with(cx, |store, _| store.snapshot().is_some())
    })
    .await;
    (
        Harness {
            workspace,
            _temp: temp,
        },
        cx,
    )
}

fn work_of(harness: &Harness, cx: &VisualTestContext) -> Option<Entity<WorkPanel>> {
    harness.workspace.read_with(cx, |workspace, cx| {
        workspace::buffers::surface::<WorkPanel>(workspace, cx)
    })
}

fn center_panes(harness: &Harness, cx: &VisualTestContext) -> Vec<Entity<Pane>> {
    harness
        .workspace
        .read_with(cx, |workspace, _| workspace.center_panes())
}

/// The panes of the center group's root when it splits.
fn root(harness: &Harness, cx: &VisualTestContext) -> (Axis, Vec<Option<Entity<Pane>>>) {
    harness.workspace.read_with(cx, |workspace: &Workspace, _| {
        match &workspace.center_group().root {
            Member::Axis(axis) => (
                axis.axis,
                axis.members
                    .iter()
                    .map(|member| match member {
                        Member::Pane(pane) => Some(pane.clone()),
                        Member::Axis(_) => None,
                    })
                    .collect(),
            ),
            Member::Pane(_) => panic!("the center group is a single pane"),
        }
    })
}

fn shown_in(pane: &Entity<Pane>, cx: &VisualTestContext) -> bool {
    pane.read_with(cx, |pane, _| {
        pane.items()
            .any(|item| item.downcast::<SurfaceItem<WorkPanel>>().is_some())
    })
}

fn work_panes(harness: &Harness, cx: &VisualTestContext) -> usize {
    center_panes(harness, cx)
        .iter()
        .filter(|pane| shown_in(pane, cx))
        .count()
}

fn surface_rows(cx: &mut VisualTestContext) -> usize {
    cx.update(|_, cx| {
        live::list(cx)
            .into_iter()
            .filter(|row| row.kind == "surface")
            .count()
    })
}

#[gpui::test]
async fn show_opens_the_work_view_in_a_window_on_the_left(cx: &mut TestAppContext) {
    let (harness, cx) = harness(true, cx).await;
    assert!(work_of(&harness, cx).is_some(), "made hidden");
    assert_eq!(center_panes(&harness, cx).len(), 1);
    let main = center_panes(&harness, cx)[0].clone();

    dispatch(cx, "work::Show");

    let (axis, panes) = root(&harness, cx);
    assert_eq!(axis, Axis::Horizontal);
    assert_eq!(panes.len(), 2);
    let side = panes[0].clone().expect("a pane");
    assert_eq!(panes[1].as_ref(), Some(&main), "the main window is right");
    assert!(side.read_with(cx, |pane, _| pane.is_dedicated()));
    assert!(shown_in(&side, cx));
    assert!(!shown_in(&main, cx));
    assert!(
        harness
            .workspace
            .read_with(cx, |workspace, cx| workspace.panel::<WorkPanel>(cx))
            .is_none(),
        "no panel while buffers are on"
    );
}

#[gpui::test]
async fn split_window_in_the_work_view_moves_it(cx: &mut TestAppContext) {
    let (harness, cx) = harness(true, cx).await;
    dispatch(cx, "work::Show");
    let view = work_of(&harness, cx).expect("the view");
    assert_eq!(work_panes(&harness, cx), 1);

    // What `C-x 2` runs.
    cx.dispatch_action(SplitWindowBelow);
    cx.run_until_parked();

    assert_eq!(work_panes(&harness, cx), 1, "one view, in one window");
    assert_eq!(
        work_of(&harness, cx).map(|view| view.entity_id()),
        Some(view.entity_id()),
        "the same view"
    );
}

#[gpui::test]
async fn kill_buffer_then_show_makes_the_work_view_again_with_the_same_tree(
    cx: &mut TestAppContext,
) {
    let (harness, cx) = harness(true, cx).await;
    dispatch(cx, "work::Show");
    let first = work_of(&harness, cx).expect("the view");
    wait_until(cx, "the view to show the tree", |cx| {
        first.read_with(cx, |view, _| !view.lines().is_empty())
    })
    .await;
    let lines = first.read_with(cx, |view, _| view.lines());

    // What `C-x k` runs.
    dispatch(cx, "buffer::KillBuffer");

    assert!(work_of(&harness, cx).is_none(), "killed");
    assert_eq!(surface_rows(cx), 0, "its buffer is gone");

    let main = center_panes(&harness, cx)
        .into_iter()
        .find(|pane| !pane.read_with(cx, |pane, _| pane.is_dedicated()))
        .expect("the main window");
    cx.update(|window, cx| window.focus(&main.focus_handle(cx), cx));
    dispatch(cx, "work::Show");

    let second = work_of(&harness, cx).expect("made again");
    assert_ne!(first.entity_id(), second.entity_id());
    wait_until(cx, "the new view to show the tree", |cx| {
        second.read_with(cx, |view, _| !view.lines().is_empty())
    })
    .await;
    assert_eq!(second.read_with(cx, |view, _| view.lines()), lines);
    assert_eq!(work_panes(&harness, cx), 1);
}

#[gpui::test]
async fn the_buffer_switcher_shows_the_work_view(cx: &mut TestAppContext) {
    let (harness, cx) = harness(true, cx).await;
    assert_eq!(work_panes(&harness, cx), 0, "hidden");

    // What `C-x b` runs.
    cx.dispatch_action(SwitchBuffer);
    cx.run_until_parked();
    cx.simulate_input("work");
    cx.run_until_parked();
    cx.dispatch_action(minibuffer::Confirm);
    cx.run_until_parked();

    assert_eq!(work_panes(&harness, cx), 1, "shown");
}

#[gpui::test]
async fn a_filter_command_reaches_the_hidden_work_view(cx: &mut TestAppContext) {
    let (harness, cx) = harness(true, cx).await;
    let view = work_of(&harness, cx).expect("hidden");
    assert_eq!(work_panes(&harness, cx), 0, "hidden");

    dispatch(cx, "work::FilterKind");
    cx.simulate_input("pr-ship");
    cx.run_until_parked();
    cx.dispatch_action(minibuffer::Confirm);
    cx.run_until_parked();

    assert!(view.read_with(cx, |view, _| view.filters().kind.is_some()));
}

#[gpui::test]
async fn with_buffers_off_the_panel_is_added(cx: &mut TestAppContext) {
    let (harness, cx) = harness(false, cx).await;

    assert!(
        harness
            .workspace
            .read_with(cx, |workspace, cx| workspace.panel::<WorkPanel>(cx))
            .is_some(),
        "the panel is added"
    );
    assert!(work_of(&harness, cx).is_some(), "found through the panel");
    assert_eq!(surface_rows(cx), 0, "no surface buffer");
    assert_eq!(center_panes(&harness, cx).len(), 1);
}

#[gpui::test]
async fn with_the_default_settings_the_panel_is_not_added(cx: &mut TestAppContext) {
    let (harness, cx) = harness_with(None, cx).await;

    cx.update(|_, cx| assert!(crate::panel::buffers_enabled(cx), "on by default"));
    assert!(
        harness
            .workspace
            .read_with(cx, |workspace, cx| workspace.panel::<WorkPanel>(cx))
            .is_none(),
        "no panel in any dock"
    );
}
