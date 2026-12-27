//! Tests of the quick project search history: what a confirm records, what M-p restores, and what
//! the ring's pruning drops.

use std::rc::Rc;

use bongos_minibuffer::HistoryStore;
use bongos_minibuffer_model::HISTORY_CAPACITY;
use bongos_navigation_model::quick::{Mode, QuickQuery};
use db::kvp::KeyValueStore;
use gpui::{BorrowAppContext as _, Entity, TestAppContext, VisualTestContext};
use settings::SettingsStore;
use workspace::Workspace;
use zed_actions::minibuffer;

use super::{NAMESPACE, read, record, write_in};
use crate::find::picker::tests::{dispatch, setup, type_text};
use crate::quick::engine::QuickRow;
use crate::quick::session::{HISTORY, HOST, QuickSession, open_with};

async fn setup_history(
    cx: &mut TestAppContext,
    db_name: &'static str,
) -> (KeyValueStore, Entity<Workspace>, VisualTestContext) {
    let kvp = KeyValueStore::open_test_db(db_name).await;
    cx.update(|cx| HistoryStore::new(kvp.clone()).install(cx));
    let (workspace, cx_visual) =
        setup(cx, &[("a.txt", "needle\nNEEDLE\n"), ("b.txt", "needle\n")]).await;
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.minibuffer.get_or_insert_default().enabled_for =
                    Some(vec![HOST.to_string()]);
            });
        });
    });
    (kvp, workspace, cx_visual)
}

fn quick(
    workspace: &Entity<Workspace>,
    modes: Vec<Mode>,
    cx: &mut VisualTestContext,
) -> Rc<QuickSession> {
    let session = workspace.update_in(cx, |workspace, window, cx| {
        open_with(modes, workspace, window, cx)
    });
    cx.run_until_parked();
    session
}

fn full_modes() -> Vec<Mode> {
    vec![
        Mode::Regex,
        Mode::CaseSensitive,
        Mode::Include("a.txt".to_string()),
        Mode::Exclude("c.txt".to_string()),
    ]
}

/// Opens a session with every mode, types `text` and confirms it.
fn confirm_full_query(text: &str, workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
    let session = quick(workspace, full_modes(), cx);
    type_text(text, cx);
    assert_eq!(session.query().text, text);
    dispatch("menu::Confirm", cx);
}

fn full_query(text: &str) -> QuickQuery {
    let mut query = QuickQuery::plain();
    for mode in full_modes() {
        query.set(mode);
    }
    query.text = text.to_string();
    query
}

#[gpui::test]
async fn confirming_records_the_input_and_its_state(cx: &mut TestAppContext) {
    let (kvp, workspace, mut cx) = setup_history(cx, "quick_history_records").await;
    let cx = &mut cx;
    confirm_full_query("need.e", &workspace, cx);
    cx.run_until_parked();

    assert_eq!(read(&kvp, "need.e"), Some(full_query("need.e")));
    assert_eq!(read(&kvp, "other"), None);
    let ring = cx.update(|_, cx| HistoryStore::global(cx).ring(HISTORY));
    assert_eq!(ring.entries(), ["need.e"]);
}

#[gpui::test]
async fn history_prev_restores_the_text_modes_and_patterns_and_searches_again(
    cx: &mut TestAppContext,
) {
    let (_kvp, workspace, mut cx) = setup_history(cx, "quick_history_restores").await;
    let cx = &mut cx;
    confirm_full_query("need.e", &workspace, cx);
    cx.run_until_parked();

    let session = quick(&workspace, Vec::new(), cx);
    let plain = QuickQuery {
        text: session.seed().to_string(),
        ..QuickQuery::plain()
    };
    assert_eq!(session.query(), plain, "a new session is plain");
    cx.dispatch_action(minibuffer::HistoryPrev);
    cx.run_until_parked();

    assert_eq!(session.query(), full_query("need.e"));
    let handle = session.handle().expect("the session is open");
    assert_eq!(cx.read(|cx| handle.input(cx)).as_deref(), Some("need.e"));
    // Only a.txt is included, and the case-sensitive regex skips its NEEDLE line.
    let selected = cx
        .read(|cx| handle.selected(cx))
        .expect("the search found a row");
    let Some(QuickRow::Match { buffer, line, .. }) = selected.downcast_ref::<QuickRow>() else {
        panic!("the selected row is a match");
    };
    assert_eq!(*line, 1);
    let path = cx.read(|cx| {
        buffer
            .read(cx)
            .file()
            .map(|file| file.path().as_unix_str().to_string())
    });
    assert_eq!(path.as_deref(), Some("a.txt"));
    dispatch("menu::Cancel", cx);
}

#[gpui::test]
async fn a_recorded_query_survives_a_new_store_over_the_same_db(cx: &mut TestAppContext) {
    let (kvp, workspace, mut cx) = setup_history(cx, "quick_history_survives").await;
    let cx = &mut cx;
    confirm_full_query("need.e", &workspace, cx);
    cx.run_until_parked();

    let later = HistoryStore::new(kvp.clone());
    assert_eq!(later.ring(HISTORY).entries(), ["need.e"]);
    assert_eq!(read(later.kvp(), "need.e"), Some(full_query("need.e")));
}

#[gpui::test]
async fn the_rings_pruning_drops_the_state_of_the_dropped_input(cx: &mut TestAppContext) {
    let kvp = KeyValueStore::open_test_db("quick_history_pruning").await;
    for number in 0..=HISTORY_CAPACITY {
        let mut query = QuickQuery::plain();
        query.text = format!("input {number}");
        let task = cx
            .update(|cx| write_in(&kvp, NAMESPACE, &query.text, &query, cx))
            .expect("a non-empty input is written");
        task.await;
    }

    assert_eq!(read(&kvp, "input 0"), None, "the oldest input is dropped");
    assert!(read(&kvp, "input 1").is_some());
    let last = format!("input {HISTORY_CAPACITY}");
    assert_eq!(read(&kvp, &last).map(|query| query.text), Some(last));
}

#[gpui::test]
async fn an_empty_input_records_nothing(cx: &mut TestAppContext) {
    let (kvp, workspace, mut cx) = setup_history(cx, "quick_history_empty").await;
    let cx = &mut cx;
    let session = quick(&workspace, full_modes(), cx);
    assert_eq!(session.query().text, "");
    dispatch("menu::Confirm", cx);
    cx.run_until_parked();
    cx.update(|_, cx| record(&kvp, &QuickQuery::plain(), cx));
    cx.run_until_parked();

    assert_eq!(read(&kvp, ""), None);
    let stored = kvp.scoped(NAMESPACE).read("").expect("the store reads");
    assert_eq!(stored, None, "not even the index is written");
}
