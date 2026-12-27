//! Tests of quick to buffer: the hand-off of the open session's matches to a project search
//! buffer, from the key and from the more row, and what stays when there is nothing to hand.

use std::{cell::RefCell, rc::Rc};

use bongos_minibuffer::{HistoryStore, SessionView};
use bongos_navigation_model::quick::Mode;
use gpui::{BorrowAppContext as _, Entity, TestAppContext, VisualTestContext};
use project::search::SearchInputKind;
use search::{ProjectSearchView, SearchOptions};
use settings::{QuickStyleContent, SettingsStore};
use workspace::{MinibufferRouting, SaveIntent, SplitDirection, Workspace, item::ItemHandle};

use super::NOTHING_TO_SEARCH;
use crate::find::picker::tests::{dispatch, setup, type_text};
use crate::quick::actions::QuickToBuffer;
use crate::quick::engine::QuickRow;
use crate::quick::history;
use crate::quick::session::{HISTORY, HOST, QuickSession, open_with};
use crate::registry::{self, NO_PICKER};

async fn setup_quick(
    cx: &mut TestAppContext,
    files: &[(&str, &str)],
) -> (Entity<Workspace>, VisualTestContext) {
    let (workspace, cx_visual) = setup(cx, files).await;
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.minibuffer.get_or_insert_default().enabled_for =
                    Some(vec![HOST.to_string()]);
            });
        });
    });
    (workspace, cx_visual)
}

fn set_quick_style(style: QuickStyleContent, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.project_search.get_or_insert_default().quick_style = Some(style);
            });
        });
    });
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

fn capture_messages(cx: &mut VisualTestContext) -> Rc<RefCell<Vec<String>>> {
    let messages = Rc::new(RefCell::new(Vec::new()));
    cx.update(|_, cx| {
        let messages = messages.clone();
        cx.update_global::<MinibufferRouting, _>(|routing, _| {
            routing.set_message_hook(Some(Rc::new(move |_, _, text, _| {
                messages.borrow_mut().push(text.to_string());
                true
            })));
        });
    });
    messages
}

fn is_closed(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> bool {
    cx.read(|cx| {
        registry::current(cx, workspace.entity_id()).is_none()
            && workspace.read(cx).active_modal::<SessionView>(cx).is_none()
    })
}

fn search_views(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Vec<Entity<ProjectSearchView>> {
    cx.read(|cx| {
        workspace
            .read(cx)
            .items_of_type::<ProjectSearchView>(cx)
            .collect()
    })
}

fn query_history_len(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> usize {
    cx.read(|cx| {
        workspace
            .read(cx)
            .project()
            .read(cx)
            .search_history(SearchInputKind::Query)
            .len()
    })
}

fn lines(count: usize) -> String {
    "needle\n".repeat(count)
}

/// 41 files of 50 matching lines: 2,050 matches, past the 2,000 rows the session shows.
fn many_files() -> Vec<(String, String)> {
    (0..41)
        .map(|ix| (format!("f{ix:02}.txt"), lines(50)))
        .collect()
}

fn as_refs(files: &[(String, String)]) -> Vec<(&str, &str)> {
    files
        .iter()
        .map(|(name, text)| (name.as_str(), text.as_str()))
        .collect()
}

#[gpui::test]
async fn to_buffer_in_either_style_hands_the_query_and_the_matches_over_without_searching_again(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx) = setup_quick(
        cx,
        &[
            ("src/a.txt", "needle needles\nNeedle\n"),
            ("src/b.txt", "needle\n"),
            ("src/skip/c.txt", "needle\n"),
            ("other/d.txt", "needle\n"),
        ],
    )
    .await;
    let cx = &mut cx;
    let messages = capture_messages(cx);
    for style in [QuickStyleContent::Minibuffer, QuickStyleContent::Modal] {
        set_quick_style(style, cx);
        let before = search_views(&workspace, cx);
        let session = quick(
            &workspace,
            vec![
                Mode::Regex,
                Mode::CaseSensitive,
                Mode::WholeWord,
                Mode::Include("src/**".into()),
                Mode::Exclude("src/skip/**".into()),
            ],
            cx,
        );
        type_text("nee.le", cx);
        let collected = session.collector().expect("a pass ran").match_count();
        assert_eq!(collected, 2, "{style:?}");

        cx.dispatch_action(QuickToBuffer);
        cx.run_until_parked();

        assert!(is_closed(&workspace, cx), "{style:?}");
        let views = search_views(&workspace, cx);
        assert_eq!(views.len(), before.len() + 1, "{style:?}");
        let view = views
            .into_iter()
            .find(|view| !before.contains(view))
            .expect("a new project search item");
        cx.read(|cx| {
            let view = view.read(cx);
            assert_eq!(view.search_query_text(cx), "nee.le");
            assert_eq!(
                view.search_options(),
                SearchOptions::REGEX | SearchOptions::CASE_SENSITIVE | SearchOptions::WHOLE_WORD
            );
            assert_eq!(
                view.file_filters(cx),
                ("src/**".to_string(), "src/skip/**".to_string(), true)
            );
            assert_eq!(view.get_matches(cx).len(), collected, "{style:?}");
        });
        assert_eq!(query_history_len(&workspace, cx), 0, "no second search");
        let kept = cx.update(|_, cx| {
            let kvp = HistoryStore::global(cx).kvp().clone();
            history::read(&kvp, "nee.le")
        });
        assert!(kept.is_some_and(|query| query.regex && query.include == "src/**"));
        let ring = cx.update(|_, cx| HistoryStore::global(cx).ring(HISTORY));
        assert_eq!(ring.entries().last().map(String::as_str), Some("nee.le"));

        messages.borrow_mut().clear();
        cx.dispatch_action(QuickToBuffer);
        cx.run_until_parked();
        assert_eq!(
            *messages.borrow(),
            [NO_PICKER],
            "the second press finds no session"
        );
        assert_eq!(search_views(&workspace, cx).len(), before.len() + 1);
    }
}

#[gpui::test]
async fn to_buffer_while_the_search_runs_ends_with_every_match(cx: &mut TestAppContext) {
    let files = many_files();
    let (workspace, mut cx) = setup_quick(cx, &as_refs(&files)).await;
    let cx = &mut cx;
    let session = quick(&workspace, Vec::new(), cx);
    let handle = session.handle().expect("the session is open");
    cx.update(|window, cx| handle.set_input("needle", window, cx));
    let collector = session.collector().expect("a pass started");
    assert!(!collector.has_ended(), "the search still runs");
    assert!(collector.match_count() < 2_050);

    cx.update(|window, cx| window.dispatch_action(Box::new(QuickToBuffer), cx));
    cx.run_until_parked();

    assert!(is_closed(&workspace, cx));
    let views = search_views(&workspace, cx);
    assert_eq!(views.len(), 1);
    cx.read(|cx| assert_eq!(views[0].read(cx).get_matches(cx).len(), 2_050));
    assert_eq!(query_history_len(&workspace, cx), 0);
}

#[gpui::test]
async fn to_buffer_with_empty_text_echoes_and_keeps_the_session(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup_quick(cx, &[("a.txt", "needle\n")]).await;
    let cx = &mut cx;
    let messages = capture_messages(cx);
    let session = quick(&workspace, Vec::new(), cx);
    assert_eq!(session.query().text, "");

    cx.dispatch_action(QuickToBuffer);
    cx.run_until_parked();

    assert_eq!(*messages.borrow(), [NOTHING_TO_SEARCH]);
    assert!(session.handle().is_some());
    assert!(!is_closed(&workspace, cx));
    assert!(search_views(&workspace, cx).is_empty());
    dispatch("menu::Cancel", cx);
}

#[gpui::test]
async fn ret_on_the_more_row_hands_over_like_to_buffer(cx: &mut TestAppContext) {
    let files = many_files();
    let (workspace, mut cx) = setup_quick(cx, &as_refs(&files)).await;
    let cx = &mut cx;
    let session = quick(&workspace, Vec::new(), cx);
    type_text("needle", cx);
    dispatch("menu::SelectPrevious", cx);
    let handle = session.handle().expect("the session is open");
    let selected = cx
        .read(|cx| handle.selected(cx))
        .expect("a row is selected");
    assert!(matches!(
        selected.downcast_ref::<QuickRow>(),
        Some(QuickRow::More { count: 50, .. })
    ));

    dispatch("menu::Confirm", cx);

    assert!(is_closed(&workspace, cx));
    let views = search_views(&workspace, cx);
    assert_eq!(views.len(), 1);
    cx.read(|cx| {
        let view = views[0].read(cx);
        assert_eq!(view.search_query_text(cx), "needle");
        assert_eq!(view.get_matches(cx).len(), 2_050);
    });
    assert_eq!(query_history_len(&workspace, cx), 0);
}

#[gpui::test]
async fn the_handed_item_is_a_search_results_buffer(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup_quick(cx, &[("a.txt", &lines(3))]).await;
    let cx = &mut cx;
    quick(&workspace, Vec::new(), cx);
    type_text("needle", cx);
    cx.dispatch_action(QuickToBuffer);
    cx.run_until_parked();

    let views = search_views(&workspace, cx);
    assert_eq!(views.len(), 1);
    // The buffer list (C-x C-b) and the switcher (C-x b) list every pane item by its major mode.
    let mode = cx.read(|cx| {
        workspace
            .read(cx)
            .active_item(cx)
            .map(|item| item.major_mode(cx).as_str().to_string())
    });
    assert_eq!(mode.as_deref(), Some("search-results-mode"));
    let active = cx.read(|cx| {
        workspace
            .read(cx)
            .active_item(cx)
            .map(|item| item.item_id())
    });
    assert_eq!(active, Some(views[0].entity_id()));
}

#[gpui::test]
async fn the_handed_item_splits_and_closes_even_while_it_fills(cx: &mut TestAppContext) {
    let files = many_files();
    let (workspace, mut cx) = setup_quick(cx, &as_refs(&files)).await;
    let cx = &mut cx;
    quick(&workspace, Vec::new(), cx);
    type_text("needle", cx);
    cx.dispatch_action(QuickToBuffer);
    cx.run_until_parked();

    let view = search_views(&workspace, cx)
        .into_iter()
        .next()
        .expect("the item is open");
    assert!(cx.read(|cx| ItemHandle::can_split(&view, cx)));
    let pane = cx.read(|cx| workspace.read(cx).active_pane().clone());
    let split = workspace.update_in(cx, |workspace, window, cx| {
        workspace.split_and_clone(pane.clone(), SplitDirection::Right, window, cx)
    });
    let right = split.await.expect("the item splits");
    cx.run_until_parked();
    assert_ne!(right, pane);
    assert_eq!(search_views(&workspace, cx).len(), 2);

    for pane in [right, pane] {
        let id = cx.read(|cx| pane.read(cx).active_item().map(|item| item.item_id()));
        let id = id.expect("the pane shows the item");
        let close = pane.update_in(cx, |pane, window, cx| {
            pane.close_item_by_id(id, SaveIntent::Skip, window, cx)
        });
        close.await.expect("the item closes");
        cx.run_until_parked();
    }
    assert!(search_views(&workspace, cx).is_empty());

    // Closing the item while the handed search still fills it changes nothing else.
    let session = quick(&workspace, Vec::new(), cx);
    let handle = session.handle().expect("the session is open");
    cx.update(|window, cx| {
        handle.set_input("needle", window, cx);
    });
    cx.update(|window, cx| window.dispatch_action(Box::new(QuickToBuffer), cx));
    let pane = cx.read(|cx| workspace.read(cx).active_pane().clone());
    let id = cx
        .read(|cx| pane.read(cx).active_item().map(|item| item.item_id()))
        .expect("the item opened");
    let close = pane.update_in(cx, |pane, window, cx| {
        pane.close_item_by_id(id, SaveIntent::Skip, window, cx)
    });
    cx.run_until_parked();
    close.await.expect("the item closes");
    assert!(search_views(&workspace, cx).is_empty());
    assert!(is_closed(&workspace, cx));
}

#[gpui::test]
async fn to_buffer_with_an_invalid_query_keeps_the_session_and_its_status(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup_quick(cx, &[("a.txt", "needle\n")]).await;
    let cx = &mut cx;
    let session = quick(&workspace, vec![Mode::Regex], cx);
    type_text("(", cx);
    let view = cx
        .read(|cx| workspace.read(cx).active_modal::<SessionView>(cx))
        .expect("the session is open");
    let status = cx.read(|cx| view.read(cx).status().to_string());
    assert!(status.starts_with("Invalid regexp"), "{status}");

    cx.dispatch_action(QuickToBuffer);
    cx.run_until_parked();

    assert!(session.handle().is_some());
    assert!(!is_closed(&workspace, cx));
    assert_eq!(cx.read(|cx| view.read(cx).status().to_string()), status);
    assert!(search_views(&workspace, cx).is_empty());
    assert_eq!(query_history_len(&workspace, cx), 0);
    dispatch("menu::Cancel", cx);
}
