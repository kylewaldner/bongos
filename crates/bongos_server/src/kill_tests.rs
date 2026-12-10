//! Killing a buffer across real windows: closing it everywhere, the one question about unsaved
//! changes and each of its answers, what the panes show afterwards, and what the session and its
//! recovery files let go of.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use bongos_minibuffer::ReadKeyView;
use bongos_server_model::WaitOutcome;
use editor::Editor;
use gpui::{Entity, TestAppContext, VisualTestContext};
use language::Buffer;
use util::path;
use workspace::{AppState, MinibufferRouting, OpenResult};

use crate::session_tests::{Harness, init_harness, open_editor, open_window, set_server_enabled};
use crate::{Kill, RECOVERY_DEBOUNCE, WaitRegistry};

type Echoes = Rc<RefCell<Vec<String>>>;

async fn init_test(cx: &mut TestAppContext) -> (Arc<AppState>, Harness, Echoes) {
    let (app_state, harness) = init_harness(cx).await;
    let echoes = Echoes::default();
    let log = echoes.clone();
    cx.update(|cx| {
        cx.default_global::<MinibufferRouting>()
            .set_message_hook(Some(Rc::new(move |_, _, text, _| {
                log.borrow_mut().push(text.to_string());
                true
            })));
    });
    app_state
        .fs
        .as_fake()
        .insert_file(path!("/root/c.txt"), b"gamma\n".to_vec())
        .await;
    set_server_enabled(true, cx);
    (app_state, harness, echoes)
}

fn activate(result: &OpenResult, cx: &mut TestAppContext) {
    result
        .window
        .update(cx, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
}

fn edit(buffer: &Entity<Buffer>, cx: &mut TestAppContext) {
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "edited ")], None, cx));
    cx.run_until_parked();
}

fn is_dirty(buffer: &Entity<Buffer>, cx: &mut TestAppContext) -> bool {
    buffer.read_with(cx, |buffer, _| buffer.is_dirty())
}

fn kill(result: &OpenResult, cx: &mut TestAppContext) {
    cx.dispatch_action(result.window.into(), Kill);
    cx.run_until_parked();
}

fn press(result: &OpenResult, keys: &str, cx: &mut TestAppContext) {
    let mut window = VisualTestContext::from_window(result.window.into(), cx);
    window.simulate_keystrokes(keys);
    window.run_until_parked();
}

/// How many tabs of the window's workspace, in any pane, show `buffer`.
fn tabs_showing(result: &OpenResult, buffer: &Entity<Buffer>, cx: &mut TestAppContext) -> usize {
    result.workspace.read_with(cx, |workspace, cx| {
        workspace
            .items(cx)
            .filter_map(|item| item.act_as::<Editor>(cx))
            .filter(|editor| {
                editor.read(cx).buffer().read(cx).as_singleton().as_ref() == Some(buffer)
            })
            .count()
    })
}

/// The buffer of the window's active editor.
fn active_buffer(result: &OpenResult, cx: &mut TestAppContext) -> Option<Entity<Buffer>> {
    result.workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_item_as::<Editor>(cx)
            .and_then(|editor| editor.read(cx).buffer().read(cx).as_singleton())
    })
}

/// The prompt of the read-key question open in the window, if one is.
fn open_question(result: &OpenResult, cx: &mut TestAppContext) -> Option<String> {
    result.workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_modal::<ReadKeyView>(cx)
            .map(|view| view.read(cx).prompt_text().to_string())
    })
}

fn is_retained(buffer: &Entity<Buffer>, cx: &mut TestAppContext) -> bool {
    let session = crate::session_tests::session(cx);
    session.read_with(cx, |session, _| session.retained_buffers().contains(buffer))
}

/// The number of recovery files, none when the directory does not exist.
fn recovery_file_count(dir: &Path) -> usize {
    match std::fs::read_dir(dir) {
        Ok(entries) => entries.count(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
        Err(error) => panic!("reading {dir:?}: {error}"),
    }
}

fn advance_past_debounce(cx: &mut TestAppContext) {
    cx.executor().advance_clock(RECOVERY_DEBOUNCE * 2);
    cx.run_until_parked();
}

#[gpui::test]
async fn test_kill_closes_the_buffer_in_both_windows(cx: &mut TestAppContext) {
    let (app_state, _harness, _) = init_test(cx).await;
    let first = open_window(&app_state, cx).await;
    let second = open_window(&app_state, cx).await;
    activate(&second, cx);
    let (_, shown) = open_editor(&second, "a.txt", cx).await;
    activate(&first, cx);
    let (_, buffer) = open_editor(&first, "a.txt", cx).await;
    assert_eq!(shown, buffer);
    assert_eq!(tabs_showing(&first, &buffer, cx), 1);
    assert_eq!(tabs_showing(&second, &buffer, cx), 1);

    kill(&first, cx);

    assert_eq!(tabs_showing(&first, &buffer, cx), 0);
    assert_eq!(tabs_showing(&second, &buffer, cx), 0);
}

#[gpui::test]
async fn test_dirty_kill_asks_once_in_the_invoking_window(cx: &mut TestAppContext) {
    let (app_state, _harness, _) = init_test(cx).await;
    let first = open_window(&app_state, cx).await;
    let second = open_window(&app_state, cx).await;
    activate(&second, cx);
    let _ = open_editor(&second, "a.txt", cx).await;
    activate(&first, cx);
    let (_, buffer) = open_editor(&first, "a.txt", cx).await;
    edit(&buffer, cx);

    kill(&first, cx);

    let question = open_question(&first, cx).expect("the invoking window asks");
    assert!(question.contains("a.txt"), "asked {question:?}");
    assert_eq!(
        open_question(&second, cx),
        None,
        "the other window does not ask"
    );
    assert_eq!(
        tabs_showing(&first, &buffer, cx),
        1,
        "nothing closes before the answer"
    );
    assert_eq!(tabs_showing(&second, &buffer, cx), 1);
}

#[gpui::test]
async fn test_cancel_keeps_every_view(cx: &mut TestAppContext) {
    let (app_state, _harness, _) = init_test(cx).await;
    let first = open_window(&app_state, cx).await;
    let second = open_window(&app_state, cx).await;
    activate(&second, cx);
    let _ = open_editor(&second, "a.txt", cx).await;
    activate(&first, cx);
    let (_, buffer) = open_editor(&first, "a.txt", cx).await;
    edit(&buffer, cx);

    kill(&first, cx);
    press(&first, "c", cx);
    assert_eq!(
        open_question(&first, cx),
        None,
        "the answer ends the question"
    );

    // RET answers the default, which is cancel too.
    kill(&first, cx);
    press(&first, "enter", cx);
    assert_eq!(open_question(&first, cx), None);

    assert_eq!(tabs_showing(&first, &buffer, cx), 1);
    assert_eq!(tabs_showing(&second, &buffer, cx), 1);
    assert!(is_dirty(&buffer, cx));
    assert!(is_retained(&buffer, cx));
    let text = app_state
        .fs
        .load(path!("/root/a.txt").as_ref())
        .await
        .unwrap();
    assert_eq!(text, "alpha\nsecond\n", "nothing saved");
}

#[gpui::test]
async fn test_save_then_kill_writes_the_file_and_removes_its_recovery_file(
    cx: &mut TestAppContext,
) {
    let (app_state, harness, _) = init_test(cx).await;
    let window = open_window(&app_state, cx).await;
    let (_, buffer) = open_editor(&window, "a.txt", cx).await;
    edit(&buffer, cx);
    advance_past_debounce(cx);
    assert_eq!(recovery_file_count(&harness.recovery_dir()), 1);

    kill(&window, cx);
    press(&window, "s", cx);

    let text = app_state
        .fs
        .load(path!("/root/a.txt").as_ref())
        .await
        .unwrap();
    assert_eq!(text, "edited alpha\nsecond\n");
    assert_eq!(tabs_showing(&window, &buffer, cx), 0);
    assert_eq!(recovery_file_count(&harness.recovery_dir()), 0);

    // Nothing writes it again later, even after another edit to the killed buffer.
    edit(&buffer, cx);
    advance_past_debounce(cx);
    assert_eq!(recovery_file_count(&harness.recovery_dir()), 0);
}

#[gpui::test]
async fn test_discard_then_kill_leaves_the_file_and_removes_its_recovery_file(
    cx: &mut TestAppContext,
) {
    let (app_state, harness, _) = init_test(cx).await;
    let window = open_window(&app_state, cx).await;
    let (_, buffer) = open_editor(&window, "a.txt", cx).await;
    edit(&buffer, cx);
    advance_past_debounce(cx);
    assert_eq!(recovery_file_count(&harness.recovery_dir()), 1);

    kill(&window, cx);
    press(&window, "d", cx);

    let text = app_state
        .fs
        .load(path!("/root/a.txt").as_ref())
        .await
        .unwrap();
    assert_eq!(text, "alpha\nsecond\n", "nothing saved");
    assert!(!is_dirty(&buffer, cx), "the changes were discarded");
    assert_eq!(tabs_showing(&window, &buffer, cx), 0);
    assert!(!is_retained(&buffer, cx));
    advance_past_debounce(cx);
    assert_eq!(recovery_file_count(&harness.recovery_dir()), 0);
}

#[gpui::test]
async fn test_other_panes_show_their_previous_item(cx: &mut TestAppContext) {
    let (app_state, _harness, _) = init_test(cx).await;
    let first = open_window(&app_state, cx).await;
    let second = open_window(&app_state, cx).await;

    // The second window's tabs are b, a, c, and a was activated after c: its previous item is c,
    // though b is the tab next to it on the left.
    activate(&second, cx);
    let (_, b) = open_editor(&second, "b.txt", cx).await;
    let (a_editor, a) = open_editor(&second, "a.txt", cx).await;
    let (_, c) = open_editor(&second, "c.txt", cx).await;
    let workspace = second.workspace.clone();
    second
        .window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.activate_item(&a_editor, true, true, window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(active_buffer(&second, cx), Some(a.clone()));

    activate(&first, cx);
    let _ = open_editor(&first, "b.txt", cx).await;
    let _ = open_editor(&first, "a.txt", cx).await;

    kill(&first, cx);

    assert_eq!(active_buffer(&first, cx), Some(b.clone()));
    assert_eq!(active_buffer(&second, cx), Some(c));
    assert_eq!(tabs_showing(&second, &a, cx), 0);
    assert_eq!(tabs_showing(&second, &b, cx), 1);
}

#[gpui::test]
async fn test_killed_buffer_leaves_retention_recency_and_session_buffers(cx: &mut TestAppContext) {
    let (app_state, _harness, _) = init_test(cx).await;
    let first = open_window(&app_state, cx).await;
    let second = open_window(&app_state, cx).await;
    activate(&second, cx);
    let (_, b) = open_editor(&second, "b.txt", cx).await;
    let _ = open_editor(&second, "a.txt", cx).await;
    activate(&first, cx);
    let (_, a) = open_editor(&first, "a.txt", cx).await;
    let a_id = a.read_with(cx, |buffer, _| buffer.remote_id());
    let session = crate::session_tests::session(cx);
    session.read_with(cx, |session, _| {
        assert!(session.retained_buffers().contains(&a));
        assert!(session.recency().contains(&a_id));
    });
    assert!(cx.update(|cx| workspace::session_buffers_by_recency(cx).contains(&a)));

    kill(&first, cx);

    session.read_with(cx, |session, _| {
        assert!(!session.retained_buffers().contains(&a));
        assert!(!session.recency().contains(&a_id));
        assert!(
            session.retained_buffers().contains(&b),
            "other buffers stay"
        );
    });
    let by_recency = cx.update(|cx| workspace::session_buffers_by_recency(cx));
    assert!(!by_recency.contains(&a));
    assert!(by_recency.contains(&b));
}

#[gpui::test]
async fn test_failed_save_closes_nothing(cx: &mut TestAppContext) {
    let (app_state, _harness, echoes) = init_test(cx).await;
    let first = open_window(&app_state, cx).await;
    let second = open_window(&app_state, cx).await;
    activate(&second, cx);
    let _ = open_editor(&second, "a.txt", cx).await;
    activate(&first, cx);
    let (_, buffer) = open_editor(&first, "a.txt", cx).await;
    edit(&buffer, cx);

    // A directory now stands where the file was, so the save cannot write it.
    let file = PathBuf::from(path!("/root/a.txt"));
    app_state
        .fs
        .remove_file(&file, fs::RemoveOptions::default())
        .await
        .unwrap();
    app_state.fs.create_dir(&file).await.unwrap();
    cx.run_until_parked();

    kill(&first, cx);
    press(&first, "s", cx);

    {
        let echoes = echoes.borrow();
        let last = echoes.last().expect("the failure is echoed");
        assert!(last.starts_with("Could not save"), "echoed {last:?}");
    }
    assert_eq!(tabs_showing(&first, &buffer, cx), 1);
    assert_eq!(tabs_showing(&second, &buffer, cx), 1);
    assert!(is_dirty(&buffer, cx));
    assert!(is_retained(&buffer, cx));
}

#[gpui::test]
async fn test_killing_a_waited_buffer_releases_its_waiter(cx: &mut TestAppContext) {
    let (app_state, _harness, _) = init_test(cx).await;
    let window = open_window(&app_state, cx).await;
    let (_, buffer) = open_editor(&window, "a.txt", cx).await;
    let (_, outcome) = cx.update(|cx| WaitRegistry::register(vec![buffer.clone()], cx));
    cx.run_until_parked();

    kill(&window, cx);

    assert_eq!(outcome.await, Ok(WaitOutcome::Completed));
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| WaitRegistry::waiter_count(cx)), 0);
    assert_eq!(tabs_showing(&window, &buffer, cx), 0);
}
