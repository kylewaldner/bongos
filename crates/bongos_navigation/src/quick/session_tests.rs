//! Tests of the quick project search session: its style, seed and state, its rows and status
//! while typing, the preview, and what a confirm opens and pushes.

use std::{cell::RefCell, rc::Rc, sync::Arc};

use bongos_emacs::mark;
use bongos_minibuffer::SessionView;
use bongos_navigation_model::quick::Mode;
use editor::ToPoint as _;
use gpui::{BorrowAppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext};
use language::Point;
use settings::{MinibufferStyleContent, QuickStyleContent, SettingsStore};
use workspace::{MinibufferHost, Workspace};
use zed_actions::minibuffer;

use super::{HOST, QuickSession, open_with};
use crate::find::picker::tests::{
    active_editor, active_pane, dispatch, file_name, open_file, select, selections, setup,
    type_text, world,
};
use crate::quick::engine::QuickRow;
use crate::registry;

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

fn host(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<MinibufferHost> {
    cx.read(|cx| workspace.read(cx).modal_layer().read(cx).minibuffer_modal())
}

fn is_closed(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> bool {
    cx.read(|cx| registry::current(cx, workspace.entity_id()).is_none())
}

/// The rows the session shows, as `path:line`, walked with the selection. The walk ends where
/// the selection wraps; a `More` row is shown as `more`.
fn rows(session: &QuickSession, cx: &mut VisualTestContext) -> Vec<String> {
    let handle = session.handle().expect("the session is open");
    let mut seen: Vec<bongos_minibuffer::Value> = Vec::new();
    let mut rows = Vec::new();
    while let Some(value) = cx.read(|cx| handle.selected(cx)) {
        if seen.iter().any(|old| Arc::ptr_eq(old, &value)) {
            break;
        }
        match value.downcast_ref::<QuickRow>() {
            Some(QuickRow::Match { buffer, line, .. }) => {
                let path = cx.read(|cx| {
                    buffer
                        .read(cx)
                        .file()
                        .map(|file| file.path().as_unix_str().to_string())
                        .unwrap_or_default()
                });
                rows.push(format!("{path}:{line}"));
            }
            Some(QuickRow::More { .. }) => rows.push("more".to_string()),
            None => {}
        }
        seen.push(value);
        assert!(seen.len() < 100, "the selection wraps");
        dispatch("menu::SelectNext", cx);
    }
    rows
}

fn selected_index(session: &QuickSession, cx: &mut VisualTestContext) -> Option<usize> {
    let handle = session.handle().expect("the session is open");
    cx.read(|cx| handle.selected_index(cx))
}

#[gpui::test]
async fn quick_style_picks_the_strip_or_the_dialog_under_either_minibuffer_style(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx) = setup_quick(cx, &[("a.txt", "needle\n")]).await;
    let cx = &mut cx;
    let combos = [
        (
            QuickStyleContent::Minibuffer,
            MinibufferStyleContent::Minibuffer,
            MinibufferHost::Strip,
        ),
        (
            QuickStyleContent::Minibuffer,
            MinibufferStyleContent::Modal,
            MinibufferHost::Strip,
        ),
        (
            QuickStyleContent::Modal,
            MinibufferStyleContent::Minibuffer,
            MinibufferHost::Dialog,
        ),
        (
            QuickStyleContent::Modal,
            MinibufferStyleContent::Modal,
            MinibufferHost::Dialog,
        ),
    ];
    for (quick_style, minibuffer_style, expected) in combos {
        cx.update(|_, cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content.minibuffer.get_or_insert_default().style = Some(minibuffer_style);
                    content.project_search.get_or_insert_default().quick_style = Some(quick_style);
                });
            });
        });
        let session = quick(&workspace, Vec::new(), cx);
        assert_eq!(
            host(&workspace, cx),
            Some(expected),
            "{quick_style:?} {minibuffer_style:?}"
        );
        let view = cx
            .read(|cx| workspace.read(cx).active_modal::<SessionView>(cx))
            .expect("the session is open");
        let prompt = cx.read(|cx| view.read(cx).prompt_text());
        assert_eq!(prompt, "Project search: ");
        assert_eq!(
            session.style(),
            match expected {
                MinibufferHost::Strip => workspace::MinibufferStyle::Minibuffer,
                _ => workspace::MinibufferStyle::Modal,
            }
        );
        dispatch("menu::Cancel", cx);
        assert!(is_closed(&workspace, cx));
    }
}

#[gpui::test]
async fn quick_seeds_from_the_region_else_the_symbol_else_empty_and_starts_plain(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx) = setup_quick(cx, &[("a.txt", "let alpha = beta;\n\nend\n")]).await;
    let cx = &mut cx;
    let editor = open_file(&workspace, "a.txt", cx).await;

    let cases = [
        (Point::new(0, 12)..Point::new(0, 16), "beta"),
        (Point::new(0, 5)..Point::new(0, 5), "alpha"),
        (Point::new(1, 0)..Point::new(1, 0), ""),
    ];
    for (selection, seed) in cases {
        select(&editor, selection, cx);
        cx.update(|window, cx| window.focus(&editor.focus_handle(cx), cx));
        let session = quick(
            &workspace,
            vec![Mode::Regex, Mode::Include("*.kt".into())],
            cx,
        );
        assert_eq!(session.seed(), seed);
        assert_eq!(session.query().text, seed);
        assert!(session.query().regex);
        assert_eq!(session.query().include, "*.kt");
        dispatch("menu::Cancel", cx);
        assert!(is_closed(&workspace, cx));

        cx.update(|window, cx| window.focus(&editor.focus_handle(cx), cx));
        cx.dispatch_action(super::super::actions::Quick);
        cx.run_until_parked();
        let session = cx.read(|cx| {
            registry::current(cx, workspace.entity_id())
                .expect("a session is open")
                .as_any()
                .downcast_ref::<QuickSession>()
                .map(|session| (session.query(), session.seed().to_string()))
        });
        let (query, opened_seed) = session.expect("the quick session");
        assert_eq!(opened_seed, seed);
        assert_eq!(
            query,
            bongos_navigation_model::quick::QuickQuery {
                text: seed.to_string(),
                ..bongos_navigation_model::quick::QuickQuery::plain()
            }
        );
        dispatch("menu::Cancel", cx);
    }
}

#[gpui::test]
async fn quick_typing_replaces_the_rows_and_the_status_reads_searching_then_clears(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx) = setup_quick(
        cx,
        &[("a.txt", "alpha\nalphabet\n"), ("b.txt", "alpha one\n")],
    )
    .await;
    let cx = &mut cx;
    let session = quick(&workspace, Vec::new(), cx);
    let view = cx
        .read(|cx| workspace.read(cx).active_modal::<SessionView>(cx))
        .expect("the session is open");
    let statuses = Rc::new(RefCell::new(Vec::<String>::new()));
    let _observe = cx.update(|_, cx| {
        let statuses = statuses.clone();
        cx.observe(&view, move |view, cx| {
            let status = view.read(cx).status().to_string();
            let mut statuses = statuses.borrow_mut();
            if statuses.last() != Some(&status) {
                statuses.push(status);
            }
        })
    });

    type_text("alpha", cx);
    let seen = statuses.borrow().clone();
    let searching = seen
        .iter()
        .position(|status| status == "searching")
        .expect("the status read searching");
    assert_eq!(&seen[searching..], ["searching", ""]);
    assert!(session.settled());
    let mut found = rows(&session, cx);
    found.sort();
    assert_eq!(found, ["a.txt:1", "a.txt:2", "b.txt:1"]);
    assert_eq!(session.query().text, "alpha");
    assert_eq!(session.collector().expect("a pass ran").match_count(), 3);

    type_text("bet", cx);
    assert_eq!(rows(&session, cx), ["a.txt:2"]);
    dispatch("menu::Cancel", cx);
}

fn needle_file() -> String {
    (0..40)
        .map(|ix| {
            if ix == 29 {
                "the needle here\n".to_string()
            } else {
                format!("line {ix}\n")
            }
        })
        .collect()
}

#[gpui::test]
async fn quick_cancel_with_c_g_or_escape_after_a_preview_leaves_the_world(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup_quick(cx, &[("a.txt", &needle_file()), ("b.txt", "\n")]).await;
    let cx = &mut cx;
    set_quick_style(QuickStyleContent::Minibuffer, cx);
    open_file(&workspace, "b.txt", cx).await;
    let pane = active_pane(&workspace, cx);
    let before = world(&workspace, cx);

    for key in ["ctrl-g", "escape"] {
        let session = quick(&workspace, Vec::new(), cx);
        type_text("needle", cx);
        let slot = cx
            .read(|cx| pane.read(cx).preview().cloned())
            .unwrap_or_else(|| panic!("the resolved pane previews under {key}"));
        let frame = slot
            .downcast::<crate::preview::PreviewFrame>()
            .expect("a transient editor under a header");
        let editor = cx.read(|cx| frame.read(cx).editor().clone());
        assert_eq!(file_name(&editor, cx), "a.txt");
        assert_eq!(
            selections(&editor, cx),
            [Point::new(29, 0)..Point::new(29, 0)]
        );

        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        assert!(session.handle().is_none(), "{key} closes the session");
        assert!(is_closed(&workspace, cx));
        assert_eq!(world(&workspace, cx), before, "{key}");
    }
}

#[gpui::test]
async fn quick_rows_narrow_and_move_like_the_shared_session_rows(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup_quick(
        cx,
        &[
            ("a.txt", "needle one\nneedle two\n"),
            ("b.txt", "needle three\n"),
            ("c.txt", "none\n"),
        ],
    )
    .await;
    let cx = &mut cx;
    let session = quick(&workspace, Vec::new(), cx);
    type_text("needle", cx);
    assert_eq!(selected_index(&session, cx), Some(0));
    let all = rows(&session, cx);
    assert_eq!(all.len(), 3);
    let files: Vec<&str> = all
        .iter()
        .map(|row| row.split(':').next().unwrap())
        .collect();
    assert!(
        files[0] == files[1] || files[1] == files[2],
        "the matches of a file are adjacent: {all:?}"
    );
    assert_ne!(files[0], files[2], "{all:?}");

    assert_eq!(selected_index(&session, cx), Some(0));
    dispatch("menu::SelectNext", cx);
    assert_eq!(selected_index(&session, cx), Some(1));
    dispatch("menu::SelectNext", cx);
    dispatch("menu::SelectPrevious", cx);
    assert_eq!(selected_index(&session, cx), Some(1));

    type_text(" t", cx);
    assert_eq!(session.query().text, "needle t");
    assert_eq!(rows(&session, cx), ["a.txt:2", "b.txt:1"]);
    dispatch("menu::Cancel", cx);
}

#[gpui::test]
async fn quick_confirm_opens_the_match_and_pushes_the_origin_mark_and_goto_entry(
    cx: &mut TestAppContext,
) {
    let origin_text: String = (0..10).map(|ix| format!("origin {ix}\n")).collect();
    let (workspace, mut cx) = setup_quick(
        cx,
        &[("a.txt", "one\ntwo needle\n"), ("b.txt", &origin_text)],
    )
    .await;
    let cx = &mut cx;
    let origin = open_file(&workspace, "b.txt", cx).await;
    select(&origin, Point::new(5, 2)..Point::new(5, 2), cx);
    let pane = active_pane(&workspace, cx);
    let depth =
        |cx: &mut VisualTestContext| cx.read(|cx| pane.read(cx).nav_history().stack_depths().0);
    let before = depth(cx);

    quick(&workspace, Vec::new(), cx);
    type_text("needle", cx);
    dispatch("menu::Confirm", cx);

    let editor = active_editor(&workspace, cx);
    assert_eq!(file_name(&editor, cx), "a.txt");
    assert_eq!(
        selections(&editor, cx),
        [Point::new(1, 4)..Point::new(1, 10)]
    );
    assert!(is_closed(&workspace, cx));

    let mark = cx.update(|_, cx| {
        let mark = mark::mark_for(&origin, cx)?;
        let snapshot = origin.read(cx).buffer().read(cx).snapshot(cx);
        Some(mark.to_point(&snapshot))
    });
    assert_eq!(mark, Some(Point::new(5, 2)));
    assert_eq!(depth(cx), before + 1);
    let newest = cx.read(|cx| {
        pane.read(cx)
            .nav_history()
            .entries_newest_first(cx)
            .into_iter()
            .next()
            .expect("an entry")
    });
    assert_eq!(newest.row, Some(5));
    assert_eq!(newest.item.id(), origin.entity_id());
}

#[gpui::test]
async fn quick_split_right_opens_the_match_in_a_new_right_pane(cx: &mut TestAppContext) {
    let (workspace, mut cx) =
        setup_quick(cx, &[("a.txt", "one\ntwo needle\n"), ("b.txt", "\n")]).await;
    let cx = &mut cx;
    open_file(&workspace, "b.txt", cx).await;
    let first = active_pane(&workspace, cx);

    quick(&workspace, Vec::new(), cx);
    type_text("needle", cx);
    cx.dispatch_action(minibuffer::Actions);
    cx.run_until_parked();
    cx.simulate_keystrokes("r");
    cx.run_until_parked();

    let panes = cx.read(|cx| workspace.read(cx).center_panes());
    assert_eq!(panes.len(), 2);
    assert_eq!(panes[0], first);
    let right = panes[1].clone();
    let editor = cx
        .read(|cx| right.read(cx).active_item())
        .and_then(|item| item.downcast::<editor::Editor>())
        .expect("the new pane shows an editor");
    assert_eq!(file_name(&editor, cx), "a.txt");
    assert_eq!(
        selections(&editor, cx),
        [Point::new(1, 4)..Point::new(1, 10)]
    );
}

#[gpui::test]
async fn quick_caps_the_rows_at_2000_with_a_more_row_and_confirming_it_closes_the_session(
    cx: &mut TestAppContext,
) {
    let lines = "needle\n".repeat(50);
    let names: Vec<String> = (0..41).map(|ix| format!("f{ix:02}.txt")).collect();
    let files: Vec<(&str, &str)> = names
        .iter()
        .map(|name| (name.as_str(), lines.as_str()))
        .collect();
    let (workspace, mut cx) = setup_quick(cx, &files).await;
    let cx = &mut cx;
    let session = quick(&workspace, Vec::new(), cx);
    type_text("needle", cx);

    dispatch("menu::SelectPrevious", cx);
    assert_eq!(
        selected_index(&session, cx),
        Some(2_000),
        "2,000 rows then a More row"
    );
    let handle = session.handle().expect("the session is open");
    let selected = cx
        .read(|cx| handle.selected(cx))
        .expect("a row is selected");
    assert!(matches!(
        selected.downcast_ref::<QuickRow>(),
        Some(QuickRow::More {
            count: 50,
            at_least: false
        })
    ));
    assert_eq!(
        session.collector().expect("a pass ran").match_count(),
        2_050
    );

    dispatch("menu::Confirm", cx);
    assert!(is_closed(&workspace, cx), "the confirm ends the session");
}
