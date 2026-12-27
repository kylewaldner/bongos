//! Tests of the quick project search modes: the toggles in a session, the commands that set a
//! mode, the prefix argument and the open buffers scope.

use std::sync::Arc;

use bongos_minibuffer::SessionView;
use bongos_navigation_model::quick::QuickQuery;
use gpui::{BorrowAppContext as _, Entity, TestAppContext, VisualTestContext};
use settings::{QuickStyleContent, SettingsStore};
use workspace::Workspace;

use super::open_prefixed;
use crate::find::picker::tests::{dispatch, open_file, setup, type_text};
use crate::quick::engine::QuickRow;
use crate::quick::session::{HOST, QuickSession};
use crate::registry;

const FILES: [(&str, &str); 2] = [
    ("a.txt", "foo\nFoo\nfoobar\nf.o\n"),
    ("b.txt", "foo\nfoo bar\n"),
];

async fn setup_quick(cx: &mut TestAppContext) -> (Entity<Workspace>, VisualTestContext) {
    let (workspace, mut cx_visual) = setup(cx, &FILES).await;
    cx_visual.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.minibuffer.get_or_insert_default().enabled_for =
                    Some(vec![HOST.to_string()]);
                content.project_search.get_or_insert_default().quick_style =
                    Some(QuickStyleContent::Minibuffer);
            });
        });
    });
    open_file(&workspace, "a.txt", &mut cx_visual).await;
    (workspace, cx_visual)
}

fn session_of(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> QuerySnapshot {
    let handle = cx
        .read(|cx| registry::current(cx, workspace.entity_id()))
        .expect("a session is open");
    let session = handle
        .as_any()
        .downcast_ref::<QuickSession>()
        .expect("a quick session");
    QuerySnapshot {
        query: session.query(),
        rows: rows(session, cx),
    }
}

struct QuerySnapshot {
    query: QuickQuery,
    rows: Vec<String>,
}

fn rows(session: &QuickSession, cx: &mut VisualTestContext) -> Vec<String> {
    let handle = session.handle().expect("the session is open");
    let mut seen: Vec<bongos_minibuffer::Value> = Vec::new();
    let mut rows = Vec::new();
    while let Some(value) = cx.read(|cx| handle.selected(cx)) {
        if seen.iter().any(|old| Arc::ptr_eq(old, &value)) {
            break;
        }
        if let Some(QuickRow::Match { buffer, line, .. }) = value.downcast_ref::<QuickRow>() {
            let path = cx.read(|cx| {
                buffer
                    .read(cx)
                    .file()
                    .map(|file| file.path().as_unix_str().to_string())
                    .unwrap_or_default()
            });
            rows.push(format!("{path}:{line}"));
        }
        seen.push(value);
        assert!(seen.len() < 100, "the selection wraps");
        dispatch("menu::SelectNext", cx);
    }
    rows
}

fn prompt(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> String {
    let view = cx
        .read(|cx| workspace.read(cx).active_modal::<SessionView>(cx))
        .expect("the session is open");
    cx.read(|cx| view.read(cx).prompt_text().to_string())
}

fn close(cx: &mut VisualTestContext) {
    dispatch("menu::Cancel", cx);
}

fn open_prefixed_in(value: Option<i32>, workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
    workspace.update_in(cx, |workspace, window, cx| {
        open_prefixed(value, workspace, window, cx)
    });
    cx.run_until_parked();
}

#[gpui::test]
async fn each_toggle_searches_again_and_updates_the_prompt(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup_quick(cx).await;
    let cx = &mut cx;
    open_prefixed_in(None, &workspace, cx);
    type_text("f.o", cx);
    assert_eq!(prompt(&workspace, cx), "Project search: ");
    assert_eq!(session_of(&workspace, cx).rows, ["a.txt:4"]);

    dispatch("project_search::QuickToggleRegex", cx);
    assert_eq!(prompt(&workspace, cx), "Project search [.*]: ");
    let state = session_of(&workspace, cx);
    assert!(state.query.regex);
    assert_eq!(
        state.rows,
        [
            "a.txt:1", "a.txt:2", "a.txt:3", "a.txt:4", "b.txt:1", "b.txt:2"
        ]
    );
    dispatch("project_search::QuickToggleRegex", cx);
    assert_eq!(prompt(&workspace, cx), "Project search: ");
    assert_eq!(session_of(&workspace, cx).rows, ["a.txt:4"]);
    close(cx);

    open_prefixed_in(None, &workspace, cx);
    type_text("foo", cx);
    assert_eq!(
        session_of(&workspace, cx).rows,
        ["a.txt:1", "a.txt:2", "a.txt:3", "b.txt:1", "b.txt:2"]
    );
    dispatch("project_search::QuickToggleCaseSensitive", cx);
    assert_eq!(prompt(&workspace, cx), "Project search [Aa]: ");
    assert_eq!(
        session_of(&workspace, cx).rows,
        ["a.txt:1", "a.txt:3", "b.txt:1", "b.txt:2"]
    );
    dispatch("project_search::QuickToggleWholeWord", cx);
    assert_eq!(prompt(&workspace, cx), "Project search [Aa][w]: ");
    assert_eq!(
        session_of(&workspace, cx).rows,
        ["a.txt:1", "b.txt:1", "b.txt:2"]
    );
    dispatch("project_search::QuickToggleCaseSensitive", cx);
    dispatch("project_search::QuickToggleWholeWord", cx);
    assert_eq!(prompt(&workspace, cx), "Project search: ");
    assert_eq!(session_of(&workspace, cx).rows.len(), 5);
    close(cx);
}

#[gpui::test]
async fn a_prefix_argument_opens_with_regex_case_or_both_and_none_opens_plain(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx) = setup_quick(cx).await;
    let cx = &mut cx;
    let cases = [
        (None, false, false),
        (Some(4), true, false),
        (Some(16), false, true),
        (Some(64), true, true),
    ];
    for (value, regex, case) in cases {
        open_prefixed_in(value, &workspace, cx);
        let query = session_of(&workspace, cx).query;
        assert_eq!(
            (query.regex, query.case_sensitive),
            (regex, case),
            "{value:?}"
        );
        assert!(!query.whole_word);
        close(cx);
    }
}

#[gpui::test]
async fn a_mode_command_opens_a_session_with_its_mode_or_sets_it_on_the_open_one(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx) = setup_quick(cx).await;
    let cx = &mut cx;
    for (action, expect) in [
        ("project_search::QuickRegex", (true, false, false)),
        ("project_search::QuickCaseSensitive", (false, true, false)),
        ("project_search::QuickWholeWord", (false, false, true)),
    ] {
        dispatch(action, cx);
        let query = session_of(&workspace, cx).query;
        assert_eq!(
            (query.regex, query.case_sensitive, query.whole_word),
            expect,
            "{action}"
        );
        close(cx);
    }

    open_prefixed_in(None, &workspace, cx);
    type_text("foo", cx);
    dispatch("project_search::QuickWholeWord", cx);
    dispatch("project_search::QuickWholeWord", cx);
    let state = session_of(&workspace, cx);
    assert!(state.query.whole_word, "setting twice keeps it set");
    assert_eq!(state.query.text, "foo");
    assert_eq!(prompt(&workspace, cx), "Project search [w]: ");
    close(cx);
}

#[gpui::test]
async fn regex_then_case_by_commands_gives_both(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup_quick(cx).await;
    let cx = &mut cx;
    dispatch("project_search::QuickRegex", cx);
    type_text("Fo.", cx);
    dispatch("project_search::QuickCaseSensitive", cx);
    let state = session_of(&workspace, cx);
    assert!(state.query.regex && state.query.case_sensitive);
    assert_eq!(prompt(&workspace, cx), "Project search [.*][Aa]: ");
    assert_eq!(state.rows, ["a.txt:2"]);
    close(cx);
}

#[gpui::test]
async fn key_command_and_prefix_reach_the_same_query_and_rows(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup_quick(cx).await;
    let cx = &mut cx;

    // The toggle action, as its key runs it.
    open_prefixed_in(None, &workspace, cx);
    type_text("fo.", cx);
    dispatch("project_search::QuickToggleRegex", cx);
    let by_key = session_of(&workspace, cx);
    close(cx);

    // The command, then the text.
    dispatch("project_search::QuickRegex", cx);
    type_text("fo.", cx);
    let by_command = session_of(&workspace, cx);
    close(cx);

    // The prefix argument, then the text.
    open_prefixed_in(Some(4), &workspace, cx);
    type_text("fo.", cx);
    let by_prefix = session_of(&workspace, cx);
    close(cx);

    assert!(by_key.query.regex);
    assert!(!by_key.rows.is_empty());
    assert_eq!(by_key.query, by_command.query);
    assert_eq!(by_key.query, by_prefix.query);
    assert_eq!(by_key.rows, by_command.rows);
    assert_eq!(by_key.rows, by_prefix.rows);
}

#[gpui::test]
async fn scoping_to_open_buffers_limits_the_rows_to_them_and_lifts(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup_quick(cx).await;
    let cx = &mut cx;
    open_prefixed_in(None, &workspace, cx);
    type_text("foo", cx);
    assert!(
        session_of(&workspace, cx)
            .rows
            .iter()
            .any(|row| row.starts_with("b.txt"))
    );

    dispatch("project_search::QuickScopeOpenBuffers", cx);
    let state = session_of(&workspace, cx);
    assert!(state.query.open_buffers);
    assert_eq!(prompt(&workspace, cx), "Project search [buf]: ");
    assert_eq!(state.rows, ["a.txt:1", "a.txt:2", "a.txt:3"]);

    dispatch("project_search::QuickScopeOpenBuffers", cx);
    let state = session_of(&workspace, cx);
    assert!(!state.query.open_buffers);
    assert!(state.rows.iter().any(|row| row.starts_with("b.txt")));
    close(cx);
}

#[gpui::test]
async fn a_new_session_starts_plain_after_a_session_with_modes(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup_quick(cx).await;
    let cx = &mut cx;
    open_prefixed_in(Some(64), &workspace, cx);
    dispatch("project_search::QuickScopeOpenBuffers", cx);
    close(cx);
    open_prefixed_in(None, &workspace, cx);
    let query = session_of(&workspace, cx).query;
    assert!(!query.regex);
    assert!(!query.case_sensitive);
    assert!(!query.open_buffers);
    close(cx);
}
