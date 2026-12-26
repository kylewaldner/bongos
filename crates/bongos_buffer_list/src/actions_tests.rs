//! Tests of the keys of the buffer list: visit, move, fold, sort and filter.

use bongos_buffer_list_model::Line;
use bongos_buffers_core::live;
use bongos_buffers_model::{Activity, BufferId, ModeName};
use gpui::{Action, AnyWindowHandle, AppContext as _, Entity, Focusable as _, TestAppContext};
use workspace::Workspace;

use crate::open_tests::init_test;
use crate::view_tests::{open_list, open_window, register};
use crate::*;

fn dispatch(action: impl Action, window: AnyWindowHandle, cx: &mut TestAppContext) {
    cx.update_window(window, |_, window, cx| {
        window.draw(cx).clear();
        window.dispatch_action(action.boxed_clone(), cx);
    })
    .expect("the window is open");
    cx.run_until_parked();
}

fn focus(view: &Entity<BufferListView>, window: AnyWindowHandle, cx: &mut TestAppContext) {
    cx.update_window(window, |_, window, cx| {
        let handle = view.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    })
    .expect("the window is open");
}

fn cursor(view: &Entity<BufferListView>, cx: &mut TestAppContext) -> usize {
    cx.update(|cx| view.read(cx).listing().cursor)
}

fn header(view: &Entity<BufferListView>, cx: &mut TestAppContext) -> String {
    cx.update(|cx| view.read(cx).listing().header.clone())
}

fn rows(view: &Entity<BufferListView>, cx: &mut TestAppContext) -> Vec<BufferId> {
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

fn folded_groups(view: &Entity<BufferListView>, cx: &mut TestAppContext) -> usize {
    cx.update(|cx| {
        view.read(cx)
            .listing()
            .lines
            .iter()
            .filter(|line| matches!(line, Line::Group { folded: true, .. }))
            .count()
    })
}

/// Moves the cursor down until it is on the row of `id`.
fn go_to(
    id: BufferId,
    view: &Entity<BufferListView>,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) {
    for _ in 0..20 {
        if cx.update(|cx| view.read(cx).cursor_row()) == Some(id) {
            return;
        }
        dispatch(Next, window, cx);
    }
    panic!("the cursor never reached the row");
}

fn active_buffer(
    workspace: &Entity<Workspace>,
    pane: Option<usize>,
    cx: &mut TestAppContext,
) -> Option<BufferId> {
    cx.update(|cx| {
        let workspace = workspace.read(cx);
        let pane = match pane {
            None => workspace.active_pane().clone(),
            Some(ix) => workspace.center_panes()[ix].clone(),
        };
        let item = pane.read(cx).active_item()?;
        live::id_for_item(item.as_ref(), cx)
    })
}

#[gpui::test]
async fn next_and_previous_move_over_group_lines_and_clamp(cx: &mut TestAppContext) {
    init_test(cx);
    let (window, workspace) = open_window(cx).await;
    register(Activity::None, cx);
    let view = open_list(&workspace, window.into(), cx);
    focus(&view, window.into(), cx);
    let last = cx.update(|cx| view.read(cx).listing().lines.len()) - 1;
    assert_eq!(cursor(&view, cx), 0);
    dispatch(Previous, window.into(), cx);
    assert_eq!(cursor(&view, cx), 0);
    dispatch(Next, window.into(), cx);
    // Line 1 is the task group, a group line.
    assert_eq!(cursor(&view, cx), 1);
    assert_eq!(cx.update(|cx| view.read(cx).cursor_row()), None);
    for _ in 0..last + 3 {
        dispatch(Next, window.into(), cx);
    }
    assert_eq!(cursor(&view, cx), last);
    dispatch(Previous, window.into(), cx);
    assert_eq!(cursor(&view, cx), last - 1);
}

#[gpui::test]
async fn visit_shows_the_row_here_and_does_nothing_on_a_group(cx: &mut TestAppContext) {
    init_test(cx);
    let (window, workspace) = open_window(cx).await;
    let id = register(Activity::None, cx);
    let view = open_list(&workspace, window.into(), cx);
    focus(&view, window.into(), cx);
    dispatch(Visit, window.into(), cx);
    assert_ne!(active_buffer(&workspace, None, cx), Some(id));
    go_to(id, &view, window.into(), cx);
    dispatch(Visit, window.into(), cx);
    assert_eq!(active_buffer(&workspace, None, cx), Some(id));
}

#[gpui::test]
async fn visit_other_window_shows_the_row_in_the_other_pane(cx: &mut TestAppContext) {
    init_test(cx);
    let (window, workspace) = open_window(cx).await;
    let id = register(Activity::None, cx);
    let view = open_list(&workspace, window.into(), cx);
    focus(&view, window.into(), cx);
    go_to(id, &view, window.into(), cx);
    dispatch(VisitOtherWindow, window.into(), cx);
    let panes = cx.update(|cx| workspace.read(cx).center_panes().len());
    assert_eq!(panes, 2);
    let shown: Vec<_> = (0..2)
        .map(|ix| active_buffer(&workspace, Some(ix), cx))
        .collect();
    assert!(shown.contains(&Some(id)), "{shown:?}");
    // The list stays in the pane it was in.
    assert!(shown.contains(&list_id(cx)), "{shown:?}");
}

fn list_id(cx: &mut TestAppContext) -> Option<BufferId> {
    cx.update(|cx| list_buffer_id(cx))
}

#[gpui::test]
async fn tab_folds_a_group_and_the_fold_survives_a_registry_change(cx: &mut TestAppContext) {
    init_test(cx);
    let (window, workspace) = open_window(cx).await;
    let id = register(Activity::None, cx);
    let view = open_list(&workspace, window.into(), cx);
    focus(&view, window.into(), cx);
    go_to(id, &view, window.into(), cx);
    dispatch(ToggleFold, window.into(), cx);
    assert!(rows(&view, cx).is_empty());
    assert_eq!(folded_groups(&view, cx), 1);
    // The cursor is on the folded group.
    assert_eq!(cx.update(|cx| view.read(cx).cursor_row()), None);
    register(Activity::None, cx);
    cx.run_until_parked();
    assert!(rows(&view, cx).is_empty());
    assert_eq!(folded_groups(&view, cx), 1);
    dispatch(ToggleFold, window.into(), cx);
    assert_eq!(folded_groups(&view, cx), 0);
    assert!(rows(&view, cx).contains(&id));
}

#[gpui::test]
async fn comma_cycles_the_sort_and_the_header_says_so(cx: &mut TestAppContext) {
    init_test(cx);
    let (window, workspace) = open_window(cx).await;
    let view = open_list(&workspace, window.into(), cx);
    focus(&view, window.into(), cx);
    assert!(header(&view, cx).contains("sort: recent"));
    dispatch(CycleSort, window.into(), cx);
    assert!(header(&view, cx).contains("sort: name"));
    dispatch(CycleSort, window.into(), cx);
    assert!(header(&view, cx).contains("sort: mode"));
    dispatch(CycleSort, window.into(), cx);
    assert!(header(&view, cx).contains("sort: recent"));
}

#[gpui::test]
async fn the_filters_change_the_rows_and_the_header(cx: &mut TestAppContext) {
    init_test(cx);
    let (window, workspace) = open_window(cx).await;
    let id = register(Activity::None, cx);
    let view = open_list(&workspace, window.into(), cx);
    focus(&view, window.into(), cx);
    let list = list_id(cx).expect("the list is live");
    assert!(rows(&view, cx).contains(&id));

    // Only the list is shown in a pane.
    dispatch(CycleShown, window.into(), cx);
    assert_eq!(rows(&view, cx), vec![list]);
    assert!(header(&view, cx).contains("filters: shown"));
    dispatch(CycleShown, window.into(), cx);
    assert_eq!(rows(&view, cx), vec![id]);
    assert!(header(&view, cx).contains("filters: hidden"));
    dispatch(CycleShown, window.into(), cx);
    assert!(!header(&view, cx).contains("filters"));

    view.update(cx, |view, cx| {
        view.update_model(
            |model, cx| model.set_mode_filter(Some(ModeName::new("fundamental-mode")), cx),
            cx,
        )
    });
    assert_eq!(rows(&view, cx), vec![id]);
    assert!(header(&view, cx).contains("mode fundamental-mode"));
}

#[gpui::test]
async fn capital_f_clears_every_filter(cx: &mut TestAppContext) {
    init_test(cx);
    let (window, workspace) = open_window(cx).await;
    let id = register(Activity::None, cx);
    let view = open_list(&workspace, window.into(), cx);
    focus(&view, window.into(), cx);
    dispatch(CycleShown, window.into(), cx);
    view.update(cx, |view, cx| {
        view.update_model(
            |model, cx| {
                model.set_mode_filter(Some(ModeName::new("fundamental-mode")), cx);
                model.set_name_filter("plain".into(), cx);
            },
            cx,
        )
    });
    let filtered = header(&view, cx);
    for part in ["shown", "mode fundamental-mode", "name \"plain\""] {
        assert!(filtered.contains(part), "{filtered}");
    }
    assert!(rows(&view, cx).is_empty());
    dispatch(ClearFilters, window.into(), cx);
    assert!(
        !header(&view, cx).contains("filters"),
        "{}",
        header(&view, cx)
    );
    assert!(rows(&view, cx).contains(&id));
}

#[gpui::test]
async fn refresh_rebuilds_the_rows(cx: &mut TestAppContext) {
    init_test(cx);
    let (window, workspace) = open_window(cx).await;
    let view = open_list(&workspace, window.into(), cx);
    focus(&view, window.into(), cx);
    let before = cx.update(|cx| view.read(cx).rebuild_count());
    dispatch(Refresh, window.into(), cx);
    assert!(cx.update(|cx| view.read(cx).rebuild_count()) > before);
}
