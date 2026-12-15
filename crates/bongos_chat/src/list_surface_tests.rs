//! The Chats list as a buffer: `chat: show list` shows it in a window on the right, each OS window
//! has its own list, a chosen chat opens in the main window, a killed list comes back, and with
//! buffers off the panel is still there.

use bongos_buffers_core::surface::SurfaceItem;
use gpui::{AppContext as _, Axis, Entity, TestAppContext, VisualTestContext};
use workspace::{Member, MultiWorkspace, Pane, Workspace};

use super::*;
use crate::actions::chat;

/// The panes of the center group's root with their flexes, when the root splits.
fn root(world: &mut World) -> (Axis, Vec<Option<Entity<Pane>>>, Vec<f32>) {
    root_of(&world.workspace, &world.cx)
}

fn root_of(
    workspace: &Entity<Workspace>,
    cx: &VisualTestContext,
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

fn list_of(workspace: &Entity<Workspace>, cx: &VisualTestContext) -> Option<Entity<ChatListView>> {
    workspace.read_with(cx, |workspace, cx| {
        workspace::buffers::surface::<ChatListView>(workspace, cx)
    })
}

fn list_item(
    pane: &Entity<Pane>,
    cx: &VisualTestContext,
) -> Option<Entity<SurfaceItem<ChatListView>>> {
    pane.read_with(cx, |pane, _| {
        pane.items()
            .find_map(|item| item.downcast::<SurfaceItem<ChatListView>>())
    })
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

fn viewport_width(cx: &mut VisualTestContext) -> f32 {
    cx.update(|window, _| f32::from(window.viewport_size().width))
}

#[gpui::test]
async fn show_list_opens_the_list_in_a_right_side_window_at_the_set_width(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let original = world.active_pane();
    assert!(
        list_of(&world.workspace, &world.cx).is_some(),
        "made hidden"
    );

    world.dispatch("chat::ShowList");

    let width = viewport_width(&mut world.cx);
    let (axis, panes, flexes) = root(&mut world);
    assert_eq!(axis, Axis::Horizontal);
    assert_eq!(panes.len(), 2);
    assert_eq!(
        panes[0].as_ref(),
        Some(&original),
        "the main window is left"
    );
    let side = panes[1].clone().expect("a pane");
    assert!(side.read_with(&world.cx, |pane, _| pane.is_dedicated()));
    assert!(list_item(&side, &world.cx).is_some(), "the list is in it");
    assert!(list_item(&original, &world.cx).is_none());
    let share = LIST_WIDTH / width;
    assert_flexes(&flexes, &[(1. - share) * 2., share * 2.]);
    assert!(
        world
            .workspace
            .read_with(&world.cx, |workspace, cx| workspace.panel::<ChatPanel>(cx))
            .is_none(),
        "no panel while buffers are on"
    );
}

#[gpui::test]
async fn a_second_window_gets_its_own_list_view(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    world.dispatch("chat::ShowList");
    let first = list_of(&world.workspace, &world.cx).expect("the first list");

    let fs = fs::FakeFs::new(cx.executor());
    let project = project::Project::test(fs, [], cx).await;
    let window = cx.add_window(|window, cx| {
        let multi_workspace = MultiWorkspace::test_new(project, window, cx);
        multi_workspace.workspace().update(cx, |workspace, cx| {
            crate::register(workspace);
            init_panel(workspace, window, cx);
        });
        multi_workspace
    });
    let second_workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .unwrap();
    let mut second_cx = VisualTestContext::from_window(window.into(), cx);
    second_cx.run_until_parked();
    let second_pane =
        second_workspace.read_with(&second_cx, |workspace, _| workspace.active_pane().clone());
    second_cx.update(|window, cx| window.focus(&second_pane.focus_handle(cx), cx));
    second_cx.run_until_parked();

    let second = list_of(&second_workspace, &second_cx).expect("the second list is made hidden");
    assert_ne!(first.entity_id(), second.entity_id());
    let panes = second_workspace.read_with(&second_cx, |workspace, _| workspace.center_panes());
    assert_eq!(panes.len(), 1, "the second window shows no list yet");

    second_cx.dispatch_action(chat::ShowList);
    second_cx.run_until_parked();

    let (_, panes, _) = root_of(&second_workspace, &second_cx);
    let side = panes[1].clone().expect("a pane");
    let item = list_item(&side, &second_cx).expect("the second window shows its list");
    assert_eq!(
        item.read_with(&second_cx, |item, _| item.view().entity_id()),
        second.entity_id()
    );
    assert_ne!(
        list_of(&second_workspace, &second_cx).unwrap().entity_id(),
        first.entity_id()
    );
    let (_, first_panes, _) = root(&mut world);
    assert_eq!(first_panes.len(), 2, "the first window is unchanged");
}

#[gpui::test]
async fn selecting_a_chat_shows_the_chat_buffer_in_the_main_window(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let record = world.record("Listed chat").await;
    world.run(&record, false);
    let main = world.active_pane();
    world.dispatch("chat::ShowList");
    let list = list_of(&world.workspace, &world.cx).expect("the list");
    list.update(&mut world.cx, |list, cx| list.select(&record.id, cx));

    world.dispatch("menu::Confirm");

    let view = world
        .chat_view_in(&main)
        .expect("the chat is shown in the main window");
    assert_eq!(
        view.read_with(&world.cx, |view, _| view.chat_id().to_string()),
        record.id
    );
    let (_, panes, _) = root(&mut world);
    assert_eq!(panes.len(), 2, "no window was added");
    let side = panes[1].clone().expect("a pane");
    assert!(
        world.chat_view_in(&side).is_none(),
        "not in the side window"
    );
    assert!(list_item(&side, &world.cx).is_some(), "the list stays");
}

#[gpui::test]
async fn ctrl_x_k_kills_the_list_and_show_list_makes_it_again(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    world.dispatch("chat::ShowList");
    let first = list_of(&world.workspace, &world.cx).expect("the list");

    // What `C-x k` runs.
    world.dispatch("buffer::KillBuffer");

    assert!(
        list_of(&world.workspace, &world.cx).is_none(),
        "the list is killed"
    );
    let surfaces = world.cx.update(|_, cx| {
        live::list(cx)
            .into_iter()
            .filter(|row| row.kind == "surface")
            .count()
    });
    assert_eq!(surfaces, 0, "its buffer is gone");

    let main = world.active_pane();
    world
        .cx
        .update(|window, cx| window.focus(&main.focus_handle(cx), cx));
    world.dispatch("chat::ShowList");

    let second = list_of(&world.workspace, &world.cx).expect("the list is made again");
    assert_ne!(first.entity_id(), second.entity_id());
    let (_, panes, _) = root(&mut world);
    let side = panes.last().cloned().flatten().expect("a pane");
    assert!(
        list_item(&side, &world.cx).is_some(),
        "shown in a side window"
    );
}

#[gpui::test]
async fn with_buffers_off_the_panel_is_added_and_show_list_toggles_it(cx: &mut TestAppContext) {
    let mut world = setup(false, cx).await;
    let _panel = world.panel();
    assert!(
        list_of(&world.workspace, &world.cx).is_none(),
        "no list surface"
    );
    assert_eq!(world.cx.update(|_, cx| live::list(cx).len()), 0);
    let open = |world: &mut World| {
        world.workspace.read_with(&world.cx, |workspace, cx| {
            workspace.right_dock().read(cx).is_open()
        })
    };
    assert!(!open(&mut world));

    world.dispatch("chat::ShowList");

    assert!(open(&mut world), "chat::TogglePanel opened the dock");
    assert_eq!(world.center_panes().len(), 1, "no side window");
}
