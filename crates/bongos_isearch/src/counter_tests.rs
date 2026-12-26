//! Tests of the strip line of an isearch session: its only count is the status of the search.

use gpui::{Entity, TestAppContext, VisualTestContext};
use workspace::Workspace;

use crate::actions::Forward;
use crate::session_tests::{cursor, set_selections, start, status, type_slowly, workspace_text};
use bongos_minibuffer::SessionView;

/// Seventeen lines with an `x` each, at 2, 6, 10 and so on.
fn seventeen() -> String {
    "a x\n".repeat(17)
}

fn strip_count(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<String> {
    let view = workspace
        .read_with(cx, |workspace, cx| {
            workspace.active_modal::<SessionView>(cx)
        })
        .expect("a session is open");
    view.update_in(cx, |view, window, cx| {
        view.strip_count(window, cx).map(|count| count.to_string())
    })
}

#[gpui::test]
async fn an_isearch_line_shows_the_status_and_no_other_count(cx: &mut TestAppContext) {
    let (workspace, editor, mut cx) = workspace_text(&seventeen(), true, cx).await;
    let cx = &mut cx;
    // At the start of the third line, so the search lands on its `x`, the third match.
    set_selections(&editor, vec![8..8], cx);
    cx.run_until_parked();
    assert_eq!(cursor(&editor, cx), 8);
    start(Forward, &workspace, cx);
    type_slowly("x", cx);
    assert_eq!(status(&workspace, cx), "3/17");
    assert_eq!(strip_count(&workspace, cx), None, "no stray 0/0");
}
