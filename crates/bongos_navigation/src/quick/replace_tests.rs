//! Tests of replace mode of quick project search: the prompt mark, RET asking for the replacement
//! and opening the decision view on the handed results, `C-c C-r` with its count question, the
//! edits left unsaved with one undo step per buffer, and an item closed before it holds every
//! match.

use std::cell::RefCell;
use std::rc::Rc;

use bongos_minibuffer::{ReadKeyView, SessionView};
use bongos_query_replace::session::batch_running;
use bongos_query_replace::view::QueryReplaceView;
use gpui::{BorrowAppContext as _, Entity, TestAppContext, VisualTestContext};
use language::Buffer;
use search::ProjectSearchView;
use settings::SettingsStore;
use workspace::{MinibufferRouting, SaveIntent, Workspace};
use zed_actions::minibuffer;

use crate::find::picker::tests::{dispatch, setup, type_text};
use crate::quick::actions::{QuickReplaceAll, QuickToggleReplace};
use crate::quick::session::{HOST, QuickSession, open_with};

const A: &str = "foo foo\n";
const B: &str = "foo\nfoo\n";

type Messages = Rc<RefCell<Vec<String>>>;

/// A workspace holding `a.txt` and `b.txt`, quick search routed to the minibuffer, and the echo
/// area recorded.
async fn scene(cx: &mut TestAppContext) -> (Entity<Workspace>, VisualTestContext, Messages) {
    scene_with(cx, &[("a.txt", A), ("b.txt", B)]).await
}

async fn scene_with(
    cx: &mut TestAppContext,
    files: &[(&str, &str)],
) -> (Entity<Workspace>, VisualTestContext, Messages) {
    let (workspace, mut cx) = setup(cx, files).await;
    let messages = Messages::default();
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.minibuffer.get_or_insert_default().enabled_for =
                    Some(vec![HOST.to_string()]);
            });
        });
        let messages = messages.clone();
        cx.update_global::<MinibufferRouting, _>(|routing, _| {
            routing.set_message_hook(Some(Rc::new(move |_, _, text, _| {
                messages.borrow_mut().push(text.to_string());
                true
            })));
        });
    });
    (workspace, cx, messages)
}

fn session_prompt(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> String {
    cx.read(|cx| {
        let view = workspace
            .read(cx)
            .active_modal::<SessionView>(cx)
            .expect("a session is open");
        view.read(cx).prompt_text().to_string()
    })
}

fn decision_view(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Option<Entity<QueryReplaceView>> {
    cx.read(|cx| workspace.read(cx).active_modal::<QueryReplaceView>(cx))
}

fn question(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> String {
    cx.read(|cx| {
        let view = workspace
            .read(cx)
            .active_modal::<ReadKeyView>(cx)
            .expect("a question is asked");
        view.read(cx).prompt_text().to_string()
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

fn buffer(workspace: &Entity<Workspace>, name: &str, cx: &mut VisualTestContext) -> Entity<Buffer> {
    cx.read(|cx| {
        workspace
            .read(cx)
            .project()
            .read(cx)
            .opened_buffers(cx)
            .into_iter()
            .find(|buffer| {
                buffer
                    .read(cx)
                    .file()
                    .is_some_and(|file| file.path().as_unix_str() == name)
            })
            .expect("the buffer is open")
    })
}

fn text(workspace: &Entity<Workspace>, name: &str, cx: &mut VisualTestContext) -> String {
    let buffer = buffer(workspace, name, cx);
    cx.read(|cx| buffer.read(cx).text())
}

/// Opens a session on `foo` and switches replace mode on.
fn replace_mode(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Rc<QuickSession> {
    let session = workspace.update_in(cx, |workspace, window, cx| {
        open_with(Vec::new(), workspace, window, cx)
    });
    cx.run_until_parked();
    type_text("foo", cx);
    cx.dispatch_action(QuickToggleReplace);
    cx.run_until_parked();
    session
}

/// Answers the replacement prompt with `to`.
fn answer(to: &str, workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
    assert_eq!(session_prompt(workspace, cx), "Replace foo with: ");
    type_text(to, cx);
    cx.dispatch_action(minibuffer::Confirm);
    cx.run_until_parked();
}

/// `C-c C-r` in replace mode with `bar` as the replacement: the count question is open.
fn asking_all(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
    replace_mode(workspace, cx);
    cx.dispatch_action(QuickReplaceAll);
    cx.run_until_parked();
    answer("bar", workspace, cx);
    assert_eq!(question(workspace, cx), "Replace 4 matches in 2 files? ");
}

#[gpui::test]
async fn m_percent_marks_the_prompt_replace(cx: &mut TestAppContext) {
    let (workspace, mut cx, _) = scene(cx).await;
    let cx = &mut cx;
    let session = workspace.update_in(cx, |workspace, window, cx| {
        open_with(Vec::new(), workspace, window, cx)
    });
    cx.run_until_parked();
    type_text("foo", cx);
    assert_eq!(session_prompt(&workspace, cx), "Project search: ");

    cx.dispatch_action(QuickToggleReplace);
    cx.run_until_parked();
    assert_eq!(session_prompt(&workspace, cx), "Project search [replace]: ");
    assert!(session.replace_mode());

    cx.dispatch_action(QuickToggleReplace);
    cx.run_until_parked();
    assert_eq!(session_prompt(&workspace, cx), "Project search: ");
    assert!(!session.replace_mode());
    dispatch("menu::Cancel", cx);
}

#[gpui::test]
async fn ret_asks_the_replacement_hands_over_and_asks_at_the_first_match(cx: &mut TestAppContext) {
    let (workspace, mut cx, _) = scene(cx).await;
    let cx = &mut cx;
    replace_mode(&workspace, cx);
    dispatch("menu::Confirm", cx);
    answer("bar", &workspace, cx);

    let views = search_views(&workspace, cx);
    assert_eq!(views.len(), 1, "one hand-over");
    let view = decision_view(&workspace, cx).expect("the decision view opens");
    cx.read(|cx| {
        assert_eq!(
            view.read(cx).prompt(),
            "Query replacing foo with bar: (y/n/!/./,/^/q/?)"
        );
        assert_eq!(view.read(cx).status(), "1/4");
    });
    assert_eq!(text(&workspace, "a.txt", cx), A);
    assert_eq!(text(&workspace, "b.txt", cx), B);
}

#[gpui::test]
async fn ctrl_c_ctrl_r_asks_the_count_and_replaces_all_on_yes(cx: &mut TestAppContext) {
    let (workspace, mut cx, messages) = scene(cx).await;
    let cx = &mut cx;
    asking_all(&workspace, cx);
    let views = search_views(&workspace, cx);
    let editor = cx.read(|cx| views[0].read(cx).results_editor().clone());

    cx.simulate_keystrokes("y");
    cx.run_until_parked();

    assert_eq!(text(&workspace, "a.txt", cx), "bar bar\n");
    assert_eq!(text(&workspace, "b.txt", cx), "bar\nbar\n");
    assert!(
        !cx.read(|cx| batch_running(editor.read(cx))),
        "the batch marker is cleared at the end"
    );
    assert_eq!(
        messages.borrow().last().map(String::as_str),
        Some("Replaced 4 occurrences")
    );
}

#[gpui::test]
async fn no_to_the_count_replaces_nothing(cx: &mut TestAppContext) {
    let (workspace, mut cx, _) = scene(cx).await;
    let cx = &mut cx;
    asking_all(&workspace, cx);

    cx.simulate_keystrokes("n");
    cx.run_until_parked();

    assert_eq!(text(&workspace, "a.txt", cx), A);
    assert_eq!(text(&workspace, "b.txt", cx), B);
    for name in ["a.txt", "b.txt"] {
        let buffer = buffer(&workspace, name, cx);
        assert!(
            !cx.read(|cx| buffer.read(cx).is_dirty()),
            "{name} is untouched"
        );
    }
}

#[gpui::test]
async fn replace_all_leaves_buffers_unsaved_and_one_undo_restores_each(cx: &mut TestAppContext) {
    let (workspace, mut cx, _) = scene(cx).await;
    let cx = &mut cx;
    asking_all(&workspace, cx);
    cx.simulate_keystrokes("y");
    cx.run_until_parked();

    for (name, before, after) in [("a.txt", A, "bar bar\n"), ("b.txt", B, "bar\nbar\n")] {
        let buffer = buffer(&workspace, name, cx);
        cx.read(|cx| {
            assert_eq!(buffer.read(cx).text(), after);
            assert!(
                buffer.read(cx).is_dirty(),
                "{name} is modified and not saved"
            );
        });
        cx.update(|_, cx| buffer.update(cx, |buffer, cx| buffer.undo(cx)));
        cx.read(|cx| assert_eq!(buffer.read(cx).text(), before, "one undo restores {name}"));
    }
}

/// 41 files of 50 matching lines: 2,050 matches, more than one pass reads before it is parked.
fn many_files() -> Vec<(String, String)> {
    (0..41)
        .map(|ix| (format!("f{ix:02}.txt"), "needle\n".repeat(50)))
        .collect()
}

/// Opens a session on `needle` in replace mode, its search still running, and presses `action`;
/// the replacement `bar` is then answered.
async fn replace_while_streaming(action: Box<dyn gpui::Action>, cx: &mut TestAppContext) {
    let files = many_files();
    let refs: Vec<(&str, &str)> = files
        .iter()
        .map(|(n, t)| (n.as_str(), t.as_str()))
        .collect();
    let (workspace, mut cx, messages) = scene_with(cx, &refs).await;
    let cx = &mut cx;
    let session = workspace.update_in(cx, |workspace, window, cx| {
        open_with(Vec::new(), workspace, window, cx)
    });
    cx.run_until_parked();
    let handle = session.handle().expect("the session is open");
    cx.update(|window, cx| handle.set_input("needle", window, cx));
    cx.update(|window, cx| window.dispatch_action(Box::new(QuickToggleReplace), cx));
    let collector = session.collector().expect("a pass started");
    // Step the scheduler until the first matches are in (a row to confirm), not until it ends.
    for _ in 0..10_000 {
        if collector.match_count() >= 100 {
            break;
        }
        cx.executor().tick();
    }
    assert!(collector.match_count() >= 100, "the first matches arrived");
    assert!(!collector.has_ended(), "the search still runs");

    cx.update(|window, cx| window.dispatch_action(action, cx));
    cx.run_until_parked();
    assert_eq!(session_prompt(&workspace, cx), "Replace needle with: ");
    type_text("bar", cx);
    cx.dispatch_action(minibuffer::Confirm);
    cx.run_until_parked();

    assert!(messages.borrow().is_empty(), "{:?}", messages.borrow());
    assert_eq!(search_views(&workspace, cx).len(), 1, "one hand-over");
    if decision_view(&workspace, cx).is_none() {
        assert_eq!(
            question(&workspace, cx),
            "Replace 2050 matches in 41 files? "
        );
    }
}

#[gpui::test]
async fn ret_while_the_search_still_runs_still_replaces(cx: &mut TestAppContext) {
    replace_while_streaming(Box::new(minibuffer::Confirm), cx).await;
}

#[gpui::test]
async fn replace_all_while_the_search_still_runs_still_replaces(cx: &mut TestAppContext) {
    replace_while_streaming(Box::new(QuickReplaceAll), cx).await;
}

#[gpui::test]
async fn an_item_closed_before_it_holds_every_match_starts_no_replace(cx: &mut TestAppContext) {
    let (workspace, mut cx, messages) = scene(cx).await;
    let cx = &mut cx;
    replace_mode(&workspace, cx);
    dispatch("menu::Confirm", cx);
    assert_eq!(session_prompt(&workspace, cx), "Replace foo with: ");
    type_text("bar", cx);

    // Confirm without letting the hand-over finish, then close its item at once.
    cx.update(|window, cx| window.dispatch_action(Box::new(minibuffer::Confirm), cx));
    let views = search_views(&workspace, cx);
    assert_eq!(views.len(), 1, "the item is open");
    let pane = cx.read(|cx| workspace.read(cx).active_pane().clone());
    let id = views[0].entity_id();
    drop(views);
    pane.update_in(cx, |pane, window, cx| {
        pane.close_item_by_id(id, SaveIntent::Skip, window, cx)
            .detach()
    });
    cx.run_until_parked();

    assert!(search_views(&workspace, cx).is_empty());
    assert!(decision_view(&workspace, cx).is_none(), "no replace starts");
    assert!(
        cx.read(|cx| workspace.read(cx).active_modal::<ReadKeyView>(cx))
            .is_none()
    );
    assert!(messages.borrow().is_empty(), "{:?}", messages.borrow());
    for name in ["a.txt", "b.txt"] {
        let buffer = buffer(&workspace, name, cx);
        assert!(!cx.read(|cx| buffer.read(cx).is_dirty()), "{name}");
    }
}
