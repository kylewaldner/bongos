//! The Runs view as a buffer: `workflow: show runs` opens it in a window at the bottom, a second
//! one selects it, it shows in two windows at once, a run view is in `run-mode`, and with buffers
//! off the panel is still added. A child of the lifecycle tests, for the run view's world.

use bongos_buffers_core::live;
use bongos_buffers_core::surface::SurfaceItem;
use gpui::{
    AppContext as _, Axis, Entity, Focusable as _, TestAppContext, UpdateGlobal as _,
    VisualTestContext,
};
use project::Project;
use settings::{Settings as _, SettingsStore};
use workspace::{AppState, Member, MinibufferRouting, MultiWorkspace, Pane, Workspace};

use super::run_view_tests::{engine_of, world};
use crate::run_view::RunView;
use crate::runs_panel::{RunsPanel, init_panel};

struct Harness {
    workspace: Entity<Workspace>,
}

async fn harness(buffers: bool, cx: &mut TestAppContext) -> (Harness, &mut VisualTestContext) {
    cx.executor().allow_parking();
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        editor::init(cx);
        bongos_minibuffer::init(cx);
        bongos_emacs::init(cx);
        bongos_navigation::init(cx);
        bongos_buffers_core::init(cx);
        bongos_window::init(cx);
        bongos_buffers::init(cx);
        cx.default_global::<MinibufferRouting>();
        crate::WorkflowsSettings::register(cx);
        app_state
    });
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.buffers.get_or_insert_default().enabled = Some(buffers);
                content.workflows.get_or_insert_default().enabled = Some(true);
            });
        });
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
        let multi_workspace = MultiWorkspace::test_new(project.clone(), window, cx);
        multi_workspace.workspace().update(cx, |workspace, cx| {
            crate::actions::register(workspace);
            init_panel(workspace, window, cx);
        });
        multi_workspace
    });
    let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
    workspace.update_in(cx, |workspace, window, cx| {
        window.focus(&workspace.focus_handle(cx), cx)
    });
    cx.run_until_parked();
    (Harness { workspace }, cx)
}

fn dispatch(cx: &mut VisualTestContext, name: &str) {
    let action = cx.update(|_, cx| {
        cx.build_action(name, None)
            .unwrap_or_else(|_| panic!("{name} is registered"))
    });
    cx.update(|window, cx| window.dispatch_action(action, cx));
    cx.run_until_parked();
}

fn runs_of(harness: &Harness, cx: &VisualTestContext) -> Option<Entity<RunsPanel>> {
    harness.workspace.read_with(cx, |workspace, cx| {
        workspace::buffers::surface::<RunsPanel>(workspace, cx)
    })
}

fn center_panes(harness: &Harness, cx: &VisualTestContext) -> Vec<Entity<Pane>> {
    harness
        .workspace
        .read_with(cx, |workspace, _| workspace.center_panes())
}

fn shown_in(pane: &Entity<Pane>, cx: &VisualTestContext) -> bool {
    pane.read_with(cx, |pane, _| {
        pane.items()
            .any(|item| item.downcast::<SurfaceItem<RunsPanel>>().is_some())
    })
}

fn runs_panes(harness: &Harness, cx: &VisualTestContext) -> usize {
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
async fn show_runs_opens_the_runs_view_in_a_window_at_the_bottom(cx: &mut TestAppContext) {
    let (harness, cx) = harness(true, cx).await;
    assert!(runs_of(&harness, cx).is_some(), "made hidden");
    let main = center_panes(&harness, cx)[0].clone();

    dispatch(cx, "workflow::ShowRuns");

    let (axis, panes) =
        harness
            .workspace
            .read_with(cx, |workspace, _| match &workspace.center_group().root {
                Member::Axis(axis) => (
                    axis.axis,
                    axis.members
                        .iter()
                        .map(|member| match member {
                            Member::Pane(pane) => Some(pane.clone()),
                            Member::Axis(_) => None,
                        })
                        .collect::<Vec<_>>(),
                ),
                Member::Pane(_) => panic!("the center group is a single pane"),
            });
    assert_eq!(axis, Axis::Vertical);
    assert_eq!(panes.len(), 2);
    assert_eq!(panes[0].as_ref(), Some(&main), "the main window is on top");
    let side = panes[1].clone().expect("a pane");
    assert!(side.read_with(cx, |pane, _| pane.is_dedicated()));
    assert!(shown_in(&side, cx));
    assert!(!shown_in(&main, cx));
    assert!(
        harness
            .workspace
            .read_with(cx, |workspace, cx| workspace.panel::<RunsPanel>(cx))
            .is_none(),
        "no panel while buffers are on"
    );
}

#[gpui::test]
async fn a_second_show_runs_selects_the_open_runs_view(cx: &mut TestAppContext) {
    let (harness, cx) = harness(true, cx).await;
    dispatch(cx, "workflow::ShowRuns");
    let view = runs_of(&harness, cx).expect("the view");
    let main = center_panes(&harness, cx)
        .into_iter()
        .find(|pane| !pane.read_with(cx, |pane, _| pane.is_dedicated()))
        .expect("the main window");
    cx.update(|window, cx| window.focus(&main.focus_handle(cx), cx));

    dispatch(cx, "workflow::ShowRuns");

    assert_eq!(center_panes(&harness, cx).len(), 2, "no new window");
    assert_eq!(runs_panes(&harness, cx), 1);
    assert_eq!(
        runs_of(&harness, cx).map(|view| view.entity_id()),
        Some(view.entity_id()),
        "the same view"
    );
    let focused = cx.update(|window, cx| view.focus_handle(cx).contains_focused(window, cx));
    assert!(focused, "selected");
}

#[gpui::test]
async fn the_runs_view_shows_in_two_windows_at_once(cx: &mut TestAppContext) {
    let (harness, cx) = harness(true, cx).await;
    let id = cx.update(|_, cx| {
        live::list(cx)
            .into_iter()
            .find(|row| row.kind == "surface")
            .map(|row| row.id)
            .expect("the runs buffer")
    });
    let first = center_panes(&harness, cx)[0].clone();
    let second = harness.workspace.update_in(cx, |workspace, window, cx| {
        workspace.split_pane(first.clone(), workspace::SplitDirection::Right, window, cx)
    });
    for pane in [&first, &second] {
        let workspace = harness.workspace.clone();
        let pane = pane.clone();
        cx.update(|window, cx| live::show(id, &workspace, &pane, window, cx));
    }
    cx.run_until_parked();

    assert_eq!(runs_panes(&harness, cx), 2, "a view in each window");
    let views: Vec<_> = [&first, &second]
        .iter()
        .map(|pane| {
            pane.read_with(cx, |pane, cx| {
                pane.items()
                    .find_map(|item| item.act_as::<SurfaceItem<RunsPanel>>(cx))
                    .map(|item| item.read(cx).view().clone())
            })
        })
        .collect();
    assert!(views.iter().all(Option::is_some));
    assert_ne!(views[0], views[1]);
}

#[gpui::test]
fn a_run_view_is_in_run_mode(cx: &mut TestAppContext) {
    let world = world();
    let engine = engine_of(&world, cx);
    let view = cx.new(|cx| RunView::new(engine, "run-1".to_string(), cx));

    let mode = view.read_with(cx, |view, cx| workspace::item::Item::major_mode(view, cx));

    assert_eq!(
        mode.map(|mode| mode.to_string()),
        Some("run-mode".to_string())
    );
}

#[gpui::test]
async fn with_buffers_off_the_runs_panel_is_added(cx: &mut TestAppContext) {
    let (harness, cx) = harness(false, cx).await;

    assert!(
        harness
            .workspace
            .read_with(cx, |workspace, cx| workspace.panel::<RunsPanel>(cx))
            .is_some(),
        "the panel is added"
    );
    assert!(runs_of(&harness, cx).is_some(), "found through the panel");
    assert_eq!(surface_rows(cx), 0, "no surface buffer");
    assert_eq!(center_panes(&harness, cx).len(), 1);
}
