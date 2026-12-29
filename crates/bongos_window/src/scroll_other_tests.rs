use bongos_test_window::{Options, app_with_window};
use editor::Editor;
use gpui::{Entity, Focusable as _, TestAppContext, VisualTestContext, WindowHandle, point};
use project::{Fs as _, Project, ProjectPath};
use workspace::{AppState, MultiWorkspace, Pane, Workspace, WorkspaceHandle as _};

use crate::actions::{ScrollOtherWindow, ScrollOtherWindowDown};
use crate::test_support::{add_terminal, file_refs, layout_snapshot, numbered_files, split_center};

/// A workspace on a project of two 200-line files, `one.txt` and `two.txt`, none open yet.
async fn setup(
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, [ProjectPath; 2], VisualTestContext) {
    let files = numbered_files(&["one", "two"], 200);
    let files = file_refs(&files);
    let world = app_with_window(
        cx,
        Options::default().files(&files).before(|cx| {
            bongos_emacs::init(cx);
            bongos_minibuffer::init(cx);
            crate::init(cx);
        }),
    )
    .await;
    let paths = world.paths.try_into().expect("2 project paths");
    (world.workspace, paths, world.cx)
}

/// Opens `path` in `pane`, focused, and waits for it.
async fn open_in(
    workspace: &Entity<Workspace>,
    pane: &Entity<Pane>,
    path: &ProjectPath,
    cx: &mut VisualTestContext,
) -> Entity<Editor> {
    let item = workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.open_path_preview(
                path.clone(),
                Some(pane.downgrade()),
                true,
                false,
                true,
                window,
                cx,
            )
        })
        .await
        .unwrap();
    cx.run_until_parked();
    cx.update(|_, cx| item.act_as::<Editor>(cx)).unwrap()
}

fn scroll_top(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> f64 {
    editor.update(cx, |editor, cx| editor.scroll_position(cx).y)
}

fn focus_is_in(pane: &Entity<Pane>, cx: &mut VisualTestContext) -> bool {
    cx.update(|window, cx| pane.focus_handle(cx).contains_focused(window, cx))
}

/// Two panes showing `one.txt` and `two.txt`, with focus in the first, and both editors laid out.
async fn two_editors(
    cx: &mut TestAppContext,
) -> (
    Entity<Workspace>,
    Vec<Entity<Pane>>,
    [Entity<Editor>; 2],
    VisualTestContext,
) {
    let (workspace, paths, mut cx) = setup(cx).await;
    let panes = cx.update(|window, cx| split_center(&workspace, 2, window, cx));
    let second = open_in(&workspace, &panes[1], &paths[1], &mut cx).await;
    let first = open_in(&workspace, &panes[0], &paths[0], &mut cx).await;
    cx.update(|window, cx| window.focus(&first.focus_handle(cx), cx));
    cx.run_until_parked();
    (workspace, panes, [first, second], cx)
}

#[gpui::test]
async fn the_other_editor_scrolls_a_page_down_and_focus_stays(cx: &mut TestAppContext) {
    let (_workspace, panes, [first, second], mut cx) = two_editors(cx).await;
    let before = scroll_top(&first, &mut cx);
    assert_eq!(scroll_top(&second, &mut cx), 0.);

    cx.dispatch_action(ScrollOtherWindow);
    cx.run_until_parked();

    assert!(scroll_top(&second, &mut cx) > 0.);
    assert_eq!(scroll_top(&first, &mut cx), before);
    assert!(focus_is_in(&panes[0], &mut cx));
    assert!(!focus_is_in(&panes[1], &mut cx));
}

#[gpui::test]
async fn the_other_editor_scrolls_a_page_up_and_focus_stays(cx: &mut TestAppContext) {
    let (_workspace, panes, [first, second], mut cx) = two_editors(cx).await;
    second.update_in(&mut cx, |editor, window, cx| {
        editor.set_scroll_position(point(0., 100.), window, cx)
    });
    cx.run_until_parked();
    let before = scroll_top(&first, &mut cx);

    cx.dispatch_action(ScrollOtherWindowDown);
    cx.run_until_parked();

    let after = scroll_top(&second, &mut cx);
    assert!(after < 100. && after > 0.);
    assert_eq!(scroll_top(&first, &mut cx), before);
    assert!(focus_is_in(&panes[0], &mut cx));
    assert!(!focus_is_in(&panes[1], &mut cx));
}

#[gpui::test]
async fn one_pane_does_nothing(cx: &mut TestAppContext) {
    let (workspace, paths, mut cx) = setup(cx).await;
    let pane = cx.update(|_, cx| workspace.read(cx).center_panes()[0].clone());
    let editor = open_in(&workspace, &pane, &paths[0], &mut cx).await;
    let before = cx.update(|_, cx| layout_snapshot(&workspace, cx));

    cx.dispatch_action(ScrollOtherWindow);
    cx.dispatch_action(ScrollOtherWindowDown);
    cx.run_until_parked();

    assert_eq!(cx.update(|_, cx| layout_snapshot(&workspace, cx)), before);
    assert_eq!(scroll_top(&editor, &mut cx), 0.);
    assert!(focus_is_in(&pane, &mut cx));
}

#[gpui::test]
async fn a_terminal_in_the_other_pane_is_left_alone(cx: &mut TestAppContext) {
    let (workspace, paths, mut cx) = setup(cx).await;
    let panes = cx.update(|window, cx| split_center(&workspace, 2, window, cx));
    cx.update(|window, cx| add_terminal(&workspace, &panes[1], window, cx));
    let first = open_in(&workspace, &panes[0], &paths[0], &mut cx).await;
    cx.run_until_parked();
    let before = cx.update(|_, cx| layout_snapshot(&workspace, cx));

    cx.dispatch_action(ScrollOtherWindow);
    cx.dispatch_action(ScrollOtherWindowDown);
    cx.run_until_parked();

    assert_eq!(cx.update(|_, cx| layout_snapshot(&workspace, cx)), before);
    assert_eq!(scroll_top(&first, &mut cx), 0.);
    assert!(focus_is_in(&panes[0], &mut cx));
}
