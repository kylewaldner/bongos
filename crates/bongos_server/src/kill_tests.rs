//! `buffer: kill` is `buffer::KillBuffer`, and a buffer killed through the live buffer registry
//! leaves the session: its retention, its place in the recency order and its recovery file, and
//! releases a client waiting on it.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use bongos_buffers::actions::KillBuffer;
use bongos_minibuffer::ReadKeyView;
use bongos_server_model::WaitOutcome;
use editor::Editor;
use gpui::{App, Entity, Subscription, TestAppContext, VisualTestContext};
use language::Buffer;
use util::path;
use workspace::pane::Event as PaneEvent;
use workspace::{AppState, MinibufferRouting, OpenResult};

use crate::session_tests::{Harness, init_harness, open_editor, open_window, set_server_enabled};
use crate::{Kill, RECOVERY_DEBOUNCE, WaitRegistry};

type Echoes = Rc<RefCell<Vec<String>>>;

/// The server on, with the live buffer registry and its kill installed, and the echo area's
/// messages collected.
async fn init_test(cx: &mut TestAppContext) -> (Arc<AppState>, Harness, Echoes) {
    let (app_state, harness) = init_harness(cx).await;
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        bongos_minibuffer::init(cx);
        bongos_buffers_core::init(cx);
        bongos_buffers::init(cx);
    });
    let echoes = Echoes::default();
    let log = echoes.clone();
    cx.update(|cx| {
        cx.default_global::<MinibufferRouting>()
            .set_message_hook(Some(Rc::new(move |_, _, text, _| {
                log.borrow_mut().push(text.to_string());
                true
            })));
    });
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

/// Whether quitting would ask about `buffer`'s unsaved edits.
fn quit_asks_about(buffer: &Entity<Buffer>, cx: &mut TestAppContext) -> bool {
    let session = crate::session_tests::session(cx);
    session.read_with(cx, |session, cx| session.dirty_buffers(cx).contains(buffer))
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

/// Runs `on_removed` once, when the window's active pane first takes a tab out: the moment a
/// kill's closes are under way and the buffer is not killed yet.
fn on_first_tab_removed(
    result: &OpenResult,
    cx: &mut TestAppContext,
    on_removed: impl FnOnce(&mut App) + 'static,
) -> Subscription {
    let pane = result
        .workspace
        .read_with(cx, |workspace, _| workspace.active_pane().clone());
    let mut on_removed = Some(on_removed);
    cx.update(|cx| {
        cx.subscribe(&pane, move |_, event: &PaneEvent, cx| {
            if let PaneEvent::RemovedItem { .. } = event
                && let Some(on_removed) = on_removed.take()
            {
                on_removed(cx);
            }
        })
    })
}

#[gpui::test]
async fn test_kill_dispatches_kill_buffer(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    let window = open_window(&app_state, cx).await;
    let (_, buffer) = open_editor(&window, "a.txt", cx).await;
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "edited ")], None, cx));
    cx.run_until_parked();
    let dispatched = Rc::new(Cell::new(0));
    let count = dispatched.clone();
    window.workspace.update(cx, |workspace, cx| {
        workspace.register_action(move |_, _: &KillBuffer, _, _| count.set(count.get() + 1));
        // Its listeners are bound when it renders next.
        cx.notify();
    });
    cx.run_until_parked();

    kill(&window, cx);

    assert_eq!(dispatched.get(), 1);
    assert_eq!(open_question(&window, cx), None, "this kill does not ask");
    assert_eq!(tabs_showing(&window, &buffer, cx), 1);
}

#[gpui::test]
async fn test_killed_buffer_leaves_retention_recency_and_session_buffers(cx: &mut TestAppContext) {
    let (app_state, _harness, _) = init_test(cx).await;
    let first = open_window(&app_state, cx).await;
    let second = open_window(&app_state, cx).await;
    activate(&second, cx);
    let (_, b) = open_editor(&second, "b.txt", cx).await;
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

    assert_eq!(tabs_showing(&first, &a, cx), 0);
    assert_eq!(
        tabs_showing(&second, &b, cx),
        1,
        "the other window keeps its tab"
    );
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
async fn test_killing_a_waited_buffer_releases_its_waiter(cx: &mut TestAppContext) {
    let (app_state, _harness, _) = init_test(cx).await;
    let window = open_window(&app_state, cx).await;
    let (_, buffer) = open_editor(&window, "a.txt", cx).await;
    let (_, outcome) = cx.update(|cx| WaitRegistry::register(vec![buffer.clone()], cx));
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| WaitRegistry::waiter_count(cx)), 1);

    // A clean buffer: `buffer::KillBuffer` kills it through the registry without asking.
    kill(&window, cx);

    assert_eq!(outcome.await, Ok(WaitOutcome::Completed));
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| WaitRegistry::waiter_count(cx)), 0);
    assert_eq!(tabs_showing(&window, &buffer, cx), 0);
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
    assert!(open_question(&window, cx).is_some());
    press(&window, "s", cx);

    let text = app_state
        .fs
        .load(path!("/root/a.txt").as_ref())
        .await
        .unwrap();
    assert_eq!(text, "edited alpha\nsecond\n");
    assert_eq!(tabs_showing(&window, &buffer, cx), 0);
    assert!(!is_retained(&buffer, cx));
    assert_eq!(recovery_file_count(&harness.recovery_dir()), 0);

    // Nothing writes it again later, even after another edit to the killed buffer.
    edit(&buffer, cx);
    advance_past_debounce(cx);
    assert_eq!(recovery_file_count(&harness.recovery_dir()), 0);
    assert!(!quit_asks_about(&buffer, cx));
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
    assert!(quit_asks_about(&buffer, cx));

    kill(&window, cx);
    assert!(open_question(&window, cx).is_some());
    press(&window, "d", cx);

    let text = app_state
        .fs
        .load(path!("/root/a.txt").as_ref())
        .await
        .unwrap();
    assert_eq!(text, "alpha\nsecond\n", "nothing saved");
    assert_eq!(tabs_showing(&window, &buffer, cx), 0);
    assert!(!is_retained(&buffer, cx));
    assert!(
        !quit_asks_about(&buffer, cx),
        "quitting does not ask about discarded changes"
    );
    advance_past_debounce(cx);
    assert_eq!(recovery_file_count(&harness.recovery_dir()), 0);
}

#[gpui::test]
async fn test_edit_while_closing_a_clean_buffer_keeps_it_and_its_recovery_file(
    cx: &mut TestAppContext,
) {
    let (app_state, harness, echoes) = init_test(cx).await;
    let window = open_window(&app_state, cx).await;
    let (_, buffer) = open_editor(&window, "a.txt", cx).await;
    assert_eq!(recovery_file_count(&harness.recovery_dir()), 0);
    let late = buffer.clone();
    let _subscription = on_first_tab_removed(&window, cx, move |cx| {
        late.update(cx, |buffer, cx| buffer.edit([(0..0, "late ")], None, cx));
    });

    kill(&window, cx);

    assert_eq!(
        open_question(&window, cx),
        None,
        "a clean kill does not ask"
    );
    assert_eq!(tabs_showing(&window, &buffer, cx), 0);
    assert_eq!(
        buffer.read_with(cx, |buffer, _| buffer.text()),
        "late alpha\nsecond\n",
        "the late edit is in the buffer"
    );
    assert!(is_retained(&buffer, cx), "the session keeps it");
    assert!(quit_asks_about(&buffer, cx));
    let echo = echoes.borrow().last().cloned().unwrap_or_default();
    assert!(
        echo.contains("changed meanwhile; not killed"),
        "echoed {echo:?}"
    );
    advance_past_debounce(cx);
    assert_eq!(recovery_file_count(&harness.recovery_dir()), 1);
}
