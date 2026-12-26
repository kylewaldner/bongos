//! Tests of the buffer list view: live updates, window numbers and laid out lines.

use std::rc::Rc;

use bongos_buffer_list_model::Line;
use bongos_buffers_core::live;
use bongos_buffers_model::{Activity, BufferId};
use gpui::{AnyWindowHandle, AppContext as _, Entity, TestAppContext, WindowHandle};
use project::{FakeFs, Project};
use ui::DotState;
use workspace::{MultiWorkspace, Workspace};

use crate::open_tests::{PlainKind, init_test};
use crate::{BufferListView, buffer_list_view_of, open};

pub(crate) async fn open_window(
    cx: &mut TestAppContext,
) -> (WindowHandle<MultiWorkspace>, Entity<Workspace>) {
    let fs = FakeFs::new(cx.executor());
    let project = Project::test(fs, None, cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .expect("the window is open");
    (window, workspace)
}

pub(crate) fn register(activity: Activity, cx: &mut TestAppContext) -> BufferId {
    cx.update(|cx| {
        live::register(Rc::new(PlainKind { activity }), None, cx).expect("the registry exists")
    })
}

fn show(
    id: BufferId,
    workspace: &Entity<Workspace>,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) {
    cx.update_window(window, |_, window, cx| {
        let pane = workspace.read(cx).active_pane().clone();
        live::show(id, workspace, &pane, window, cx);
    })
    .expect("the window is open");
    cx.run_until_parked();
}

pub(crate) fn open_list(
    workspace: &Entity<Workspace>,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) -> Entity<BufferListView> {
    cx.update_window(window, |_, window, cx| open(workspace, None, window, cx))
        .expect("the window is open");
    cx.run_until_parked();
    cx.update(|cx| {
        let item = workspace
            .read(cx)
            .active_pane()
            .read(cx)
            .active_item()
            .expect("an active item");
        buffer_list_view_of(item.as_ref(), cx).expect("the list view")
    })
}

fn row_ids(view: &Entity<BufferListView>, cx: &mut TestAppContext) -> Vec<BufferId> {
    cx.update(|cx| {
        view.read(cx)
            .listing()
            .lines
            .iter()
            .filter_map(|line| match line {
                Line::Row { row, .. } => Some(row.id),
                Line::Group { .. } => None,
            })
            .collect()
    })
}

#[gpui::test]
async fn two_hundred_events_in_one_turn_rebuild_once(cx: &mut TestAppContext) {
    init_test(cx);
    let (window, workspace) = open_window(cx).await;
    let view = open_list(&workspace, window.into(), cx);
    let before = cx.update(|cx| view.read(cx).rebuild_count());
    cx.update(|cx| {
        for _ in 0..200 {
            live::register(Rc::new(PlainKind::default()), None, cx).expect("the registry exists");
        }
    });
    cx.run_until_parked();
    let after = cx.update(|cx| view.read(cx).rebuild_count());
    assert_eq!(after - before, 1);
    assert_eq!(row_ids(&view, cx).len(), 201);
}

#[gpui::test]
async fn a_registered_or_killed_buffer_appears_or_disappears(cx: &mut TestAppContext) {
    init_test(cx);
    let (window, workspace) = open_window(cx).await;
    let view = open_list(&workspace, window.into(), cx);
    let id = register(Activity::None, cx);
    cx.run_until_parked();
    assert!(row_ids(&view, cx).contains(&id));
    cx.update(|cx| assert!(live::remove(id, cx)));
    cx.run_until_parked();
    assert!(!row_ids(&view, cx).contains(&id));
}

#[gpui::test]
async fn a_buffer_shown_in_the_second_window_says_so(cx: &mut TestAppContext) {
    init_test(cx);
    let (first, first_workspace) = open_window(cx).await;
    let (second, second_workspace) = open_window(cx).await;
    let view = open_list(&first_workspace, first.into(), cx);
    let id = register(Activity::None, cx);
    show(id, &second_workspace, second.into(), cx);
    let state = cx.update(|cx| {
        let text = view.read(cx).text(cx);
        text.lines()
            .find(|line| line.contains("plain"))
            .map(str::to_string)
            .expect("the plain buffer has a line")
    });
    assert!(state.contains("shown in window 2"), "{state}");
}

#[gpui::test]
async fn only_the_visible_lines_are_laid_out(cx: &mut TestAppContext) {
    init_test(cx);
    let (window, workspace) = open_window(cx).await;
    for _ in 0..500 {
        register(Activity::None, cx);
    }
    let view = open_list(&workspace, window.into(), cx);
    cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear())
        .expect("the window is open");
    let (laid_out, range) = cx.update(|cx| view.read(cx).layout_stats());
    assert!(laid_out > 0, "the list was drawn");
    // Every draw lays out only the lines in view, never the whole list.
    assert!(range.len() < 100, "{range:?}");
    assert!(range.end < 100, "{range:?}");
    assert!(laid_out < 500, "laid out {laid_out} lines of 500");
}

#[gpui::test]
async fn a_running_terminal_row_draws_the_in_progress_dot(cx: &mut TestAppContext) {
    init_test(cx);
    let (window, workspace) = open_window(cx).await;
    let running = register(Activity::Running, cx);
    let waiting = register(Activity::Waiting, cx);
    let quiet = register(Activity::None, cx);
    let view = open_list(&workspace, window.into(), cx);
    cx.update(|cx| {
        let view = view.read(cx);
        assert_eq!(view.dot_of(running), Some(DotState::InProgress));
        assert_eq!(view.dot_of(waiting), Some(DotState::NeedsYou));
        assert_eq!(view.dot_of(quiet), None);
    });
}

#[gpui::test]
async fn the_current_projects_group_is_listed_first(cx: &mut TestAppContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    for root in ["/work/alpha", "/work/zeta"] {
        fs.create_dir(std::path::Path::new(root))
            .await
            .expect("the directory is made");
    }
    let alpha = Project::test(fs.clone(), ["/work/alpha".as_ref()], cx).await;
    let zeta = Project::test(fs, ["/work/zeta".as_ref()], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(zeta.clone(), window, cx));
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .expect("the window is open");
    cx.update(|cx| {
        for project in [&alpha, &zeta] {
            live::register(
                Rc::new(PlainKind::default()),
                Some(project.downgrade()),
                cx,
            )
            .expect("the registry exists");
        }
    });
    let view = open_list(&workspace, window.into(), cx);
    let groups: Vec<String> = cx.update(|cx| {
        view.read(cx)
            .listing()
            .lines
            .iter()
            .filter_map(|line| match line {
                Line::Group { title, depth: 0, .. } => Some(title.clone()),
                _ => None,
            })
            .collect()
    });
    assert_eq!(groups.first().map(String::as_str), Some("zeta"));
    assert!(groups.iter().any(|title| title == "alpha"));
}
