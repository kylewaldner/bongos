//! Tests of side windows.

use std::rc::Rc;

use bongos_buffers_core::{
    live::LiveBuffers,
    surface::{self, Side, SurfaceSize, SurfaceSpec, surface_buffer},
};
use bongos_buffers_model::{BufferId, ModeName};
use gpui::{
    AnyWindowHandle, App, AppContext as _, Axis, BorrowAppContext as _, Context, Entity,
    FocusHandle, Focusable, InteractiveElement as _, IntoElement, Render, Styled as _,
    TestAppContext, Window,
};
use project::{FakeFs, Project};
use settings::SettingsStore;
use theme::LoadThemes;
use workspace::{Member, Pane, Workspace};

use super::show;

struct Panel {
    focus_handle: FocusHandle,
}

impl Focusable for Panel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Panel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui::div().size_full().track_focus(&self.focus_handle)
    }
}

fn init_test(cx: &mut TestAppContext, side: Side, size: SurfaceSize) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(LoadThemes::JustBase, cx);
        bongos_buffers_core::init(cx);
        super::init(cx);
        surface::register_surface(
            SurfaceSpec::<Panel> {
                title: "Panel".into(),
                mode: ModeName::new("panel-mode"),
                side,
                size,
                constructor: Rc::new(|_, _, cx| {
                    Some(cx.new(|cx| Panel {
                        focus_handle: cx.focus_handle(),
                    }))
                }),
                on_active: None,
                show_rule: bongos_buffers_model::ShowRule::Moves,
            },
            cx,
        );
    });
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.buffers.get_or_insert_default().enabled = Some(true);
            });
        });
    });
    cx.run_until_parked();
}

async fn open_window(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<Workspace>) {
    let fs = FakeFs::new(cx.executor());
    let project = Project::test(fs, None, cx).await;
    let window = cx.add_window(|window, cx| Workspace::test_new(project, window, cx));
    let workspace = window.root(cx).expect("the window holds a workspace");
    (window.into(), workspace)
}

fn in_window<R>(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    f: impl FnOnce(&mut Window, &mut App) -> R,
) -> R {
    let result = cx
        .update_window(window, |_, window, cx| f(window, cx))
        .expect("the window is open");
    cx.run_until_parked();
    result
}

/// The id of the workspace's hidden panel surface.
fn panel_id(
    workspace: &Entity<Workspace>,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) -> BufferId {
    in_window(cx, window, |window, cx| {
        surface::create_hidden(workspace, window, cx)
    });
    cx.update(|cx| surface_buffer::<Panel>(workspace, cx))
        .expect("the panel surface exists")
}

fn show_in(
    id: BufferId,
    side: Side,
    size: SurfaceSize,
    workspace: &Entity<Workspace>,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) {
    in_window(cx, window, |window, cx| {
        show(id, side, size, workspace, window, cx)
    });
}

/// The axis of the center group's root, its panes in order (`None` for a nested group) and its
/// flexes.
fn root(
    workspace: &Entity<Workspace>,
    cx: &mut TestAppContext,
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

fn center_pane_count(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> usize {
    workspace.read_with(cx, |workspace, _| workspace.center_panes().len())
}

fn item_count(pane: &Entity<Pane>, cx: &mut TestAppContext) -> usize {
    pane.read_with(cx, |pane, _| pane.items_len())
}

fn assert_flexes(actual: &[f32], expected: &[f32]) {
    assert_eq!(actual.len(), expected.len(), "{actual:?} vs {expected:?}");
    for (actual, expected) in actual.iter().zip(expected) {
        assert!(
            (actual - expected).abs() < 0.001,
            "{actual:?} vs {expected:?}"
        );
    }
}

#[gpui::test]
async fn side_window_left_is_a_dedicated_pane_at_the_left_edge(cx: &mut TestAppContext) {
    init_test(cx, Side::Left, SurfaceSize::Pixels(250.));
    let (window, workspace) = open_window(cx).await;
    let original = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
    let id = panel_id(&workspace, window, cx);
    let width = cx
        .update_window(window, |_, window, _| {
            f32::from(window.viewport_size().width)
        })
        .expect("the window is open");

    show_in(
        id,
        Side::Left,
        SurfaceSize::Pixels(250.),
        &workspace,
        window,
        cx,
    );

    let (axis, panes, flexes) = root(&workspace, cx);
    assert_eq!(axis, Axis::Horizontal);
    assert_eq!(panes.len(), 2);
    assert_eq!(panes[1].as_ref(), Some(&original));
    let side = panes[0].clone().expect("a pane");
    assert!(side.read_with(cx, |pane, _| pane.is_dedicated()));
    assert_eq!(item_count(&side, cx), 1);
    assert_eq!(item_count(&original, cx), 0);
    let share = 250. / width;
    assert_flexes(&flexes, &[share * 2., (1. - share) * 2.]);
}

#[gpui::test]
async fn side_window_shown_again_is_selected_not_duplicated(cx: &mut TestAppContext) {
    init_test(cx, Side::Left, SurfaceSize::Fraction(0.25));
    let (window, workspace) = open_window(cx).await;
    let id = panel_id(&workspace, window, cx);
    show_in(
        id,
        Side::Left,
        SurfaceSize::Fraction(0.25),
        &workspace,
        window,
        cx,
    );
    let (_, before, _) = root(&workspace, cx);
    let side = before[0].clone().expect("a pane");
    let other = before[1].clone().expect("a pane");
    in_window(cx, window, |window, cx| {
        window.focus(&other.focus_handle(cx), cx)
    });

    show_in(
        id,
        Side::Left,
        SurfaceSize::Fraction(0.25),
        &workspace,
        window,
        cx,
    );

    let (_, after, flexes) = root(&workspace, cx);
    assert_eq!(after.len(), 2);
    assert_eq!(after[0], Some(side.clone()));
    assert_eq!(center_pane_count(&workspace, cx), 2);
    assert_eq!(item_count(&side, cx), 1);
    assert_flexes(&flexes, &[0.5, 1.5]);
}

#[gpui::test]
async fn side_window_right_and_bottom_sit_at_those_edges(cx: &mut TestAppContext) {
    init_test(cx, Side::Right, SurfaceSize::Fraction(0.25));
    let (window, workspace) = open_window(cx).await;
    let original = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
    let id = panel_id(&workspace, window, cx);

    show_in(
        id,
        Side::Right,
        SurfaceSize::Fraction(0.25),
        &workspace,
        window,
        cx,
    );
    let (axis, panes, flexes) = root(&workspace, cx);
    assert_eq!(axis, Axis::Horizontal);
    assert_eq!(panes[0].as_ref(), Some(&original));
    let right = panes[1].clone().expect("a pane");
    assert!(right.read_with(cx, |pane, _| pane.is_dedicated()));
    assert_flexes(&flexes, &[1.5, 0.5]);

    let (window, workspace) = open_window(cx).await;
    let id = panel_id(&workspace, window, cx);
    show_in(
        id,
        Side::Bottom,
        SurfaceSize::Fraction(0.25),
        &workspace,
        window,
        cx,
    );
    let (axis, members, flexes) = root(&workspace, cx);
    assert_eq!(axis, Axis::Vertical);
    assert_eq!(members.len(), 2);
    assert!(members[0].is_some());
    let bottom = members[1].clone().expect("a pane");
    assert!(bottom.read_with(cx, |pane, _| pane.is_dedicated()));
    assert_eq!(item_count(&bottom, cx), 1);
    assert_flexes(&flexes, &[1.5, 0.5]);
}

#[gpui::test]
async fn side_window_is_skipped_by_opens_that_pick_a_pane(cx: &mut TestAppContext) {
    init_test(cx, Side::Left, SurfaceSize::Fraction(0.25));
    let (window, workspace) = open_window(cx).await;
    let original = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
    let id = panel_id(&workspace, window, cx);
    show_in(
        id,
        Side::Left,
        SurfaceSize::Fraction(0.25),
        &workspace,
        window,
        cx,
    );
    let side = workspace
        .read_with(cx, |workspace, _| workspace.center_panes())
        .into_iter()
        .find(|pane| *pane != original)
        .expect("the side pane");

    // The routing the project tree and the pickers use, asked with the side pane as the
    // preferred one.
    let target = in_window(cx, window, |window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.pane_for_open(side.clone(), window, cx)
        })
    });

    assert_eq!(target, original);
    assert_eq!(center_pane_count(&workspace, cx), 2);
}

#[gpui::test]
async fn side_window_receives_a_shown_surface(cx: &mut TestAppContext) {
    init_test(cx, Side::Right, SurfaceSize::Fraction(0.25));
    let (window, workspace) = open_window(cx).await;
    let original = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());

    let panel = in_window(cx, window, |window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace::buffers::show_surface::<Panel>(workspace, false, window, cx)
        })
    });

    assert!(panel.is_some());
    let (axis, panes, flexes) = root(&workspace, cx);
    assert_eq!(axis, Axis::Horizontal);
    assert_eq!(panes[0].as_ref(), Some(&original));
    let side = panes[1].clone().expect("a pane");
    assert!(side.read_with(cx, |pane, _| pane.is_dedicated()));
    assert_eq!(item_count(&side, cx), 1);
    assert_eq!(item_count(&original, cx), 0);
    assert_flexes(&flexes, &[1.5, 0.5]);
    let id = cx
        .update(|cx| surface_buffer::<Panel>(&workspace, cx))
        .expect("alive");
    let held = cx.update(|cx| {
        LiveBuffers::global(cx)
            .expect("the registry")
            .read(cx)
            .held_views(id)
            .len()
    });
    assert_eq!(held, 1);
}
