//! Tests of the include and exclude patterns and the directory scope of quick project search:
//! the prompt each one asks, and the session it opens again.

use std::{rc::Rc, sync::Arc};

use bongos_minibuffer::{SessionHandle, SessionView};
use bongos_navigation_model::quick::QuickQuery;
use gpui::{BorrowAppContext as _, Entity, TestAppContext, VisualTestContext};
use settings::{QuickStyleContent, SettingsStore};
use workspace::Workspace;

use super::{DIRECTORY_HOST, PATTERN_HOST};
use crate::find::picker::tests::{dispatch, setup, type_text};
use crate::quick::actions::{
    QuickExclude, QuickInclude, QuickScopeDirectory, QuickSetExclude, QuickSetInclude,
};
use crate::quick::engine::QuickRow;
use crate::quick::session::{HOST, QuickSession, open_with};
use crate::registry;

async fn setup_patterns(
    cx: &mut TestAppContext,
    files: &[(&str, &str)],
) -> (Entity<Workspace>, VisualTestContext) {
    let (workspace, cx_visual) = setup(cx, files).await;
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.minibuffer.get_or_insert_default().enabled_for = Some(vec![
                    HOST.to_string(),
                    PATTERN_HOST.to_string(),
                    DIRECTORY_HOST.to_string(),
                ]);
                content.project_search.get_or_insert_default().quick_style =
                    Some(QuickStyleContent::Minibuffer);
            });
        });
    });
    (workspace, cx_visual)
}

fn quick(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Rc<QuickSession> {
    let session = workspace.update_in(cx, |workspace, window, cx| {
        open_with(Vec::new(), workspace, window, cx)
    });
    cx.run_until_parked();
    session
}

/// The state and the open session of the quick session the workspace has open.
fn current(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> (QuickQuery, SessionHandle) {
    let session = cx
        .read(|cx| registry::current(cx, workspace.entity_id()))
        .expect("a session is open");
    let quick = session
        .as_any()
        .downcast_ref::<QuickSession>()
        .expect("a quick session");
    (quick.query(), quick.handle().expect("the session is open"))
}

fn prompt(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> String {
    let view = cx
        .read(|cx| workspace.read(cx).active_modal::<SessionView>(cx))
        .expect("a session is open");
    cx.read(|cx| view.read(cx).prompt_text().to_string())
}

fn is_closed(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> bool {
    cx.read(|cx| registry::current(cx, workspace.entity_id()).is_none())
}

fn input(handle: &SessionHandle, cx: &mut VisualTestContext) -> Option<String> {
    cx.read(|cx| handle.input(cx))
}

/// The paths of the rows the session shows, walked with the selection.
fn rows(handle: &SessionHandle, cx: &mut VisualTestContext) -> Vec<String> {
    let mut seen: Vec<bongos_minibuffer::Value> = Vec::new();
    let mut rows = Vec::new();
    while let Some(value) = cx.read(|cx| handle.selected(cx)) {
        if seen.iter().any(|old| Arc::ptr_eq(old, &value)) {
            break;
        }
        if let Some(QuickRow::Match { buffer, .. }) = value.downcast_ref::<QuickRow>() {
            rows.push(cx.read(|cx| {
                buffer
                    .read(cx)
                    .file()
                    .map(|file| file.path().as_unix_str().to_string())
                    .unwrap_or_default()
            }));
        }
        seen.push(value);
        assert!(seen.len() < 100, "the selection wraps");
        dispatch("menu::SelectNext", cx);
    }
    rows.sort();
    rows
}

const FILES: [(&str, &str); 3] = [
    ("a.rs", "needle\n"),
    ("b.rs", "needle\n"),
    ("c.txt", "needle\n"),
];

#[gpui::test]
async fn set_include_asks_with_the_pattern_and_reopens_with_the_input(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup_patterns(cx, &FILES).await;
    let cx = &mut cx;
    let first = quick(&workspace, cx);
    type_text("needle", cx);

    cx.dispatch_action(QuickSetInclude);
    cx.run_until_parked();
    assert!(first.handle().is_none(), "the session closed");
    assert!(is_closed(&workspace, cx));
    assert_eq!(prompt(&workspace, cx), "Include files: ");
    type_text("*.rs", cx);
    dispatch("menu::Confirm", cx);

    let (query, handle) = current(&workspace, cx);
    assert_eq!(query.include, "*.rs");
    assert_eq!(query.text, "needle");
    assert_eq!(input(&handle, cx).as_deref(), Some("needle"));
    assert_eq!(prompt(&workspace, cx), "Project search include: *.rs: ");
    assert_eq!(rows(&handle, cx), ["a.rs", "b.rs"]);

    cx.dispatch_action(QuickSetInclude);
    cx.run_until_parked();
    let view = cx
        .read(|cx| workspace.read(cx).active_modal::<SessionView>(cx))
        .expect("the prompt is open");
    assert_eq!(cx.read(|cx| view.read(cx).input(cx)), "*.rs");
    dispatch("menu::Cancel", cx);
    dispatch("menu::Cancel", cx);
}

#[gpui::test]
async fn set_exclude_asks_with_the_pattern_and_reopens_with_the_input(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup_patterns(cx, &FILES).await;
    let cx = &mut cx;
    quick(&workspace, cx);
    type_text("needle", cx);

    cx.dispatch_action(QuickSetExclude);
    cx.run_until_parked();
    assert_eq!(prompt(&workspace, cx), "Exclude files: ");
    type_text("*.rs", cx);
    dispatch("menu::Confirm", cx);

    let (query, handle) = current(&workspace, cx);
    assert_eq!(query.exclude, "*.rs");
    assert_eq!(input(&handle, cx).as_deref(), Some("needle"));
    assert_eq!(prompt(&workspace, cx), "Project search exclude: *.rs: ");
    assert_eq!(rows(&handle, cx), ["c.txt"]);
    dispatch("menu::Cancel", cx);
}

#[gpui::test]
async fn include_and_exclude_together_drop_a_file_that_matches_both(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup_patterns(cx, &FILES).await;
    let cx = &mut cx;
    quick(&workspace, cx);
    type_text("needle", cx);

    cx.dispatch_action(QuickSetInclude);
    cx.run_until_parked();
    type_text("*.rs", cx);
    dispatch("menu::Confirm", cx);
    cx.dispatch_action(QuickSetExclude);
    cx.run_until_parked();
    type_text("a*", cx);
    dispatch("menu::Confirm", cx);

    let (query, handle) = current(&workspace, cx);
    assert_eq!(
        (query.include.as_str(), query.exclude.as_str()),
        ("*.rs", "a*")
    );
    assert_eq!(
        prompt(&workspace, cx),
        "Project search include: *.rs exclude: a*: "
    );
    assert_eq!(rows(&handle, cx), ["b.rs"]);
    dispatch("menu::Cancel", cx);
}

#[gpui::test]
async fn an_empty_answer_clears_the_pattern(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup_patterns(cx, &FILES).await;
    let cx = &mut cx;
    quick(&workspace, cx);
    type_text("needle", cx);
    cx.dispatch_action(QuickSetInclude);
    cx.run_until_parked();
    type_text("*.rs", cx);
    dispatch("menu::Confirm", cx);
    assert_eq!(current(&workspace, cx).0.include, "*.rs");

    cx.dispatch_action(QuickSetInclude);
    cx.run_until_parked();
    dispatch("editor::Backspace", cx);
    dispatch("menu::Confirm", cx);

    let (query, handle) = current(&workspace, cx);
    assert_eq!(query.include, "");
    assert_eq!(prompt(&workspace, cx), "Project search: ");
    assert_eq!(input(&handle, cx).as_deref(), Some("needle"));
    assert_eq!(rows(&handle, cx), ["a.rs", "b.rs", "c.txt"]);
    dispatch("menu::Cancel", cx);
}

#[gpui::test]
async fn cancelling_the_pattern_prompt_reopens_unchanged_with_the_input(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup_patterns(cx, &FILES).await;
    let cx = &mut cx;
    quick(&workspace, cx);
    type_text("needle", cx);
    cx.dispatch_action(QuickSetExclude);
    cx.run_until_parked();
    type_text("*.rs", cx);
    dispatch("menu::Cancel", cx);

    let (query, handle) = current(&workspace, cx);
    assert_eq!(query.exclude, "");
    assert_eq!(query.text, "needle");
    assert_eq!(input(&handle, cx).as_deref(), Some("needle"));
    assert_eq!(prompt(&workspace, cx), "Project search: ");
    assert_eq!(rows(&handle, cx), ["a.rs", "b.rs", "c.txt"]);
    dispatch("menu::Cancel", cx);
    assert!(is_closed(&workspace, cx));
}

#[gpui::test]
async fn quick_include_asks_first_and_then_opens_with_the_pattern(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup_patterns(cx, &FILES).await;
    let cx = &mut cx;
    cx.dispatch_action(QuickInclude);
    cx.run_until_parked();
    assert!(
        is_closed(&workspace, cx),
        "no session opens before the answer"
    );
    assert_eq!(prompt(&workspace, cx), "Include files: ");
    type_text("*.txt", cx);
    dispatch("menu::Confirm", cx);

    let (query, handle) = current(&workspace, cx);
    assert_eq!(query.include, "*.txt");
    type_text("needle", cx);
    assert_eq!(rows(&handle, cx), ["c.txt"]);
    dispatch("menu::Cancel", cx);

    cx.dispatch_action(QuickExclude);
    cx.run_until_parked();
    assert_eq!(prompt(&workspace, cx), "Exclude files: ");
    type_text("*.txt", cx);
    dispatch("menu::Confirm", cx);
    assert_eq!(current(&workspace, cx).0.exclude, "*.txt");
    dispatch("menu::Cancel", cx);
}

#[gpui::test]
async fn scope_directory_limits_the_session_to_the_directory(cx: &mut TestAppContext) {
    let (workspace, mut cx) =
        setup_patterns(cx, &[("src/a.rs", "needle\n"), ("b.rs", "needle\n")]).await;
    let cx = &mut cx;
    quick(&workspace, cx);
    type_text("needle", cx);

    cx.dispatch_action(QuickScopeDirectory);
    cx.run_until_parked();
    assert_eq!(prompt(&workspace, cx), "Directory: ");
    type_text("src", cx);
    dispatch("menu::Confirm", cx);

    let (query, handle) = current(&workspace, cx);
    assert_eq!(query.dir.as_deref(), Some("src"));
    assert_eq!(input(&handle, cx).as_deref(), Some("needle"));
    assert_eq!(prompt(&workspace, cx), "Project search in: src: ");
    assert_eq!(rows(&handle, cx), ["src/a.rs"]);
    dispatch("menu::Cancel", cx);
}
