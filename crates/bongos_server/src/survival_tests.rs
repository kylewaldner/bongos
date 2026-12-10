//! Zero-window survival: with the server on, closing the last window quits nothing, and
//! `ensure_window` brings a window back on the session's last layout.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use anyhow::anyhow;
use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::{
    AppContext as _, Focusable as _, QuitMode, Subscription, Task, TestAppContext, WindowHandle,
};
use util::path;
use workspace::{AppState, CloseWindow, MultiWorkspace, OpenMode, SessionProjects, Workspace};

use crate::session_tests::{
    Harness, init_harness, open_editor, open_window, session, set_server_enabled,
};
use crate::{RECOVERY_DEBOUNCE, RecoveryRecord, survival};

/// What the app wires around the last close, with recording stand-ins for quitting and for the
/// close-window hook that asks about live runs.
pub(crate) struct Wiring {
    pub quits: Rc<Cell<usize>>,
    hook_calls: Rc<Cell<usize>>,
    _quit_subscription: Option<Subscription>,
}

pub(crate) fn wire(cx: &mut TestAppContext) -> Wiring {
    let quits = Rc::new(Cell::new(0));
    let hook_calls = Rc::new(Cell::new(0));
    let subscription = cx.update(|cx| {
        let hook = hook_calls.clone();
        cx.set_global(survival::close_window_guard(move |_, _, _| {
            hook.set(hook.get() + 1);
            false
        }));
        let quit = quits.clone();
        survival::quit_when_last_window_closes(true, move |_| quit.set(quit.get() + 1), cx)
    });
    Wiring {
        quits,
        hook_calls,
        _quit_subscription: subscription,
    }
}

/// Closes `window` as the `CloseWindow` action does, through the close-window hook.
pub(crate) fn close_window(window: WindowHandle<MultiWorkspace>, cx: &mut TestAppContext) {
    window
        .update(cx, |multi_workspace, window, cx| {
            multi_workspace.close_window(&CloseWindow, window, cx)
        })
        .unwrap();
    cx.run_until_parked();
}

pub(crate) fn window_count(cx: &mut TestAppContext) -> usize {
    cx.update(|cx| cx.windows().len())
}

/// A fallback opener that must not run.
fn no_fallback(_: &mut gpui::App) -> Task<anyhow::Result<()>> {
    panic!("the session kept a window, so no fallback opens one")
}

/// A fallback that opens an empty window and counts its calls.
pub(crate) fn empty_window_fallback(
    app_state: &Arc<AppState>,
    calls: &Rc<Cell<usize>>,
) -> impl FnOnce(&mut gpui::App) -> Task<anyhow::Result<()>> + 'static {
    let app_state = app_state.clone();
    let calls = calls.clone();
    move |cx| {
        calls.set(calls.get() + 1);
        let open = Workspace::new_local(
            Vec::new(),
            app_state,
            None,
            None,
            None,
            OpenMode::NewWindow,
            cx,
        );
        cx.spawn(async move |_| open.await.map(|_| ()))
    }
}

async fn ensure_window(
    app_state: &Arc<AppState>,
    fallback: impl FnOnce(&mut gpui::App) -> Task<anyhow::Result<()>> + 'static,
    cx: &mut TestAppContext,
) -> anyhow::Result<()> {
    let task = cx.update(|cx| survival::ensure_window(app_state.clone(), fallback, cx));
    cx.run_until_parked();
    task.await
}

pub(crate) fn only_window(cx: &mut TestAppContext) -> WindowHandle<MultiWorkspace> {
    let windows = cx.update(|cx| cx.windows());
    assert_eq!(windows.len(), 1, "exactly one window is open");
    windows[0].downcast::<MultiWorkspace>().unwrap()
}

fn root_paths(window: WindowHandle<MultiWorkspace>, cx: &mut TestAppContext) -> Vec<PathBuf> {
    window
        .read_with(cx, |multi_workspace, cx| {
            multi_workspace
                .workspace()
                .read(cx)
                .root_paths(cx)
                .iter()
                .map(|path| path.to_path_buf())
                .collect()
        })
        .unwrap()
}

fn recovery_texts(harness: &Harness) -> Vec<String> {
    let dir = harness.recovery_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    entries
        .map(|entry| {
            let contents = std::fs::read(entry.unwrap().path()).unwrap();
            serde_json::from_slice::<RecoveryRecord>(&contents)
                .unwrap()
                .text
        })
        .collect()
}

#[gpui::test]
async fn test_closing_the_last_window_keeps_the_app_running_and_the_buffers(
    cx: &mut TestAppContext,
) {
    let (app_state, _harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    let wiring = wire(cx);
    assert!(
        wiring._quit_subscription.is_none(),
        "with the server on no quit is bound to the last close"
    );
    assert_eq!(cx.update(|cx| cx.quit_mode()), QuitMode::Explicit);

    let window = open_window(&app_state, cx).await;
    let (_editor, buffer) = open_editor(&window, "a.txt", cx).await;
    let weak_buffer = buffer.downgrade();
    drop(buffer);
    let handle = window.window;
    drop(window);

    close_window(handle, cx);
    assert_eq!(window_count(cx), 0);
    assert_eq!(wiring.quits.get(), 0, "the app keeps running");
    let session = session(cx);
    let retained = session.read_with(cx, |session, _| session.retained_buffers().to_vec());
    let buffer = weak_buffer.upgrade().expect("the session holds the buffer");
    assert_eq!(retained, vec![buffer]);
    assert!(session.read_with(cx, |session, _| session.is_enabled()));
}

#[gpui::test]
async fn test_the_last_close_with_no_buffer_leaves_an_empty_session(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    let wiring = wire(cx);

    let window = open_window(&app_state, cx).await;
    close_window(window.window, cx);

    assert_eq!(window_count(cx), 0);
    assert_eq!(wiring.quits.get(), 0);
    let session = session(cx);
    session.read_with(cx, |session, _| {
        assert!(session.is_enabled());
        assert!(session.retained_buffers().is_empty());
    });
}

#[gpui::test]
async fn test_ensure_window_reopens_the_last_layout(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    let _wiring = wire(cx);

    let window = open_window(&app_state, cx).await;
    let (_editor, buffer) = open_editor(&window, "a.txt", cx).await;
    let handle = window.window;
    drop(window);
    close_window(handle, cx);
    assert_eq!(window_count(cx), 0);

    ensure_window(&app_state, no_fallback, cx).await.unwrap();
    let reopened = only_window(cx);
    assert_ne!(reopened, handle);
    assert_eq!(
        root_paths(reopened, cx),
        vec![PathBuf::from(path!("/root"))]
    );

    // The session's buffer is the one the reopened window's project holds.
    let project = reopened
        .read_with(cx, |multi_workspace, cx| {
            multi_workspace.workspace().read(cx).project().clone()
        })
        .unwrap();
    let path = PathBuf::from(path!("/root/a.txt"));
    let reopened_buffer = project
        .update(cx, |project, cx| project.open_local_buffer(path, cx))
        .await
        .unwrap();
    assert_eq!(reopened_buffer, buffer);

    // With a window open, ensure_window focuses it and opens nothing.
    ensure_window(&app_state, no_fallback, cx).await.unwrap();
    assert_eq!(only_window(cx), reopened);
}

#[gpui::test]
async fn test_ensure_window_with_no_saved_layout_opens_an_empty_window(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    assert_eq!(window_count(cx), 0);

    let calls = Rc::new(Cell::new(0));
    ensure_window(&app_state, empty_window_fallback(&app_state, &calls), cx)
        .await
        .unwrap();
    assert_eq!(calls.get(), 1);
    let window = only_window(cx);
    assert!(root_paths(window, cx).is_empty());
}

#[gpui::test]
async fn test_a_failed_window_is_reported_and_the_process_runs_on(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    let wiring = wire(cx);

    let error = ensure_window(&app_state, |_| Task::ready(Err(anyhow!("no display"))), cx)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("no display"));
    assert_eq!(window_count(cx), 0);
    assert_eq!(wiring.quits.get(), 0);

    // The next call still opens a window.
    let calls = Rc::new(Cell::new(0));
    ensure_window(&app_state, empty_window_fallback(&app_state, &calls), cx)
        .await
        .unwrap();
    assert_eq!(window_count(cx), 1);
}

#[gpui::test]
async fn test_two_ensure_windows_at_zero_windows_lose_no_buffer(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    let _wiring = wire(cx);

    let window = open_window(&app_state, cx).await;
    let (_editor, buffer) = open_editor(&window, "a.txt", cx).await;
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "unsaved ")], None, cx));
    let handle = window.window;
    drop(window);
    close_window(handle, cx);
    assert_eq!(window_count(cx), 0);

    // A command line open and a dock click at once, both on the foreground thread.
    let (first, second) = cx.update(|cx| {
        (
            survival::ensure_window(app_state.clone(), no_fallback, cx),
            survival::ensure_window(app_state.clone(), no_fallback, cx),
        )
    });
    cx.run_until_parked();
    first.await.unwrap();
    second.await.unwrap();

    let windows = window_count(cx);
    assert!(
        (1..=2).contains(&windows),
        "one or two windows, not {windows}"
    );
    let session = session(cx);
    let retained = session.read_with(cx, |session, _| session.retained_buffers().to_vec());
    assert_eq!(retained, vec![buffer.clone()]);
    assert_eq!(
        buffer.read_with(cx, |buffer, _| buffer.text()),
        "unsaved alpha\nsecond\n"
    );
}

#[gpui::test]
async fn test_an_edit_at_zero_windows_survives_the_reopened_window(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    let _wiring = wire(cx);

    let window = open_window(&app_state, cx).await;
    let (_editor, buffer) = open_editor(&window, "a.txt", cx).await;
    // Dirty at the last close, so the close writes the editor's contents to the database.
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "unsaved ")], None, cx));
    let handle = window.window;
    drop(window);
    close_window(handle, cx);
    assert_eq!(window_count(cx), 0);

    // A chat or a run edits the buffer while no window is open.
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "later ")], None, cx));

    ensure_window(&app_state, no_fallback, cx).await.unwrap();
    let reopened = only_window(cx);
    let shown = reopened
        .read_with(cx, |multi_workspace, cx| {
            multi_workspace
                .workspace()
                .read(cx)
                .active_item(cx)
                .and_then(|item| crate::session::editor_buffer(item.as_ref(), cx))
        })
        .unwrap();
    assert_eq!(
        shown,
        Some(buffer.clone()),
        "the window shows the session's buffer"
    );
    assert_eq!(
        buffer.read_with(cx, |buffer, _| buffer.text()),
        "later unsaved alpha\nsecond\n",
        "the edit made with no window open survives the reopen"
    );
}

#[gpui::test]
async fn test_a_quit_at_zero_windows_brings_up_a_window_to_ask_in(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_harness(cx).await;
    set_server_enabled(false, cx);
    let needs_window =
        |asks: bool, cx: &mut TestAppContext| cx.update(|cx| survival::quit_needs_window(asks, cx));
    // With the server off, quitting does what it did before.
    assert!(!needs_window(true, cx));

    set_server_enabled(true, cx);
    let _wiring = wire(cx);
    let window = open_window(&app_state, cx).await;
    let (_editor, buffer) = open_editor(&window, "a.txt", cx).await;
    // With a window open, the quit asks in it.
    assert!(!needs_window(true, cx));

    let handle = window.window;
    drop(window);
    close_window(handle, cx);
    assert_eq!(window_count(cx), 0);
    // Nothing to ask and nothing unsaved: the quit goes on with no window.
    assert!(!needs_window(false, cx));
    // A running chat or `confirm_quit` asks.
    assert!(needs_window(true, cx));
    // Unsaved edits the session holds are asked about.
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "unsaved ")], None, cx));
    assert!(needs_window(false, cx));

    // The window it brings up is where the save prompt shows.
    ensure_window(&app_state, no_fallback, cx).await.unwrap();
    assert_eq!(window_count(cx), 1);
    assert!(!needs_window(false, cx));
}

#[gpui::test]
async fn test_a_chat_keeps_running_at_zero_windows(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    let _wiring = wire(cx);

    let window = open_window(&app_state, cx).await;
    let project = window
        .workspace
        .read_with(cx, |workspace, _| workspace.project().clone());

    // A chat streams into an app task that outlives windows, on a project the session keeps.
    let (tx, mut rx) = mpsc::unbounded::<String>();
    let received = Rc::new(RefCell::new(Vec::new()));
    cx.update(|cx| {
        let received = received.clone();
        cx.spawn(async move |_| {
            while let Some(chunk) = rx.next().await {
                received.borrow_mut().push(chunk);
            }
        })
        .detach();
    });
    tx.unbounded_send("before".into()).unwrap();
    cx.run_until_parked();

    let handle = window.window;
    drop(window);
    close_window(handle, cx);
    assert_eq!(window_count(cx), 0);

    tx.unbounded_send("after".into()).unwrap();
    cx.run_until_parked();
    assert_eq!(*received.borrow(), vec!["before", "after"]);
    let kept =
        cx.update(|cx| SessionProjects::project_for_paths(&[PathBuf::from(path!("/root"))], cx));
    assert_eq!(kept, Some(project), "the chat's project stays live");
}

#[gpui::test]
async fn test_the_recovery_store_writes_at_zero_windows(cx: &mut TestAppContext) {
    let (app_state, harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    let _wiring = wire(cx);

    let window = open_window(&app_state, cx).await;
    let (_editor, buffer) = open_editor(&window, "a.txt", cx).await;
    let handle = window.window;
    drop(window);
    close_window(handle, cx);
    assert_eq!(window_count(cx), 0);

    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "late ")], None, cx));
    cx.executor()
        .advance_clock(RECOVERY_DEBOUNCE + Duration::from_millis(1));
    cx.run_until_parked();
    assert_eq!(recovery_texts(&harness), vec!["late alpha\nsecond\n"]);
}

#[gpui::test]
async fn test_disabled_the_last_close_quits_as_before(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_harness(cx).await;
    set_server_enabled(false, cx);
    let before = cx.update(|cx| cx.quit_mode());
    let wiring = wire(cx);
    assert!(wiring._quit_subscription.is_some());
    assert_eq!(cx.update(|cx| cx.quit_mode()), before);

    let window = open_window(&app_state, cx).await;
    close_window(window.window, cx);

    assert_eq!(window_count(cx), 0);
    assert_eq!(wiring.hook_calls.get(), 1, "the close-window hook ran");
    assert_eq!(wiring.quits.get(), 1, "the last close quit the app");
}

#[gpui::test]
async fn test_turning_the_server_off_puts_the_quit_mode_back(cx: &mut TestAppContext) {
    let (_app_state, _harness) = init_harness(cx).await;
    set_server_enabled(false, cx);
    let before = cx.update(|cx| cx.quit_mode());
    set_server_enabled(true, cx);
    assert_eq!(cx.update(|cx| cx.quit_mode()), QuitMode::Explicit);
    assert!(cx.update(|cx| workspace::outlives_windows(cx)));
    set_server_enabled(false, cx);
    assert_eq!(cx.update(|cx| cx.quit_mode()), before);
    assert!(!cx.update(|cx| workspace::outlives_windows(cx)));
}

#[gpui::test]
async fn test_a_live_run_survives_the_last_close_and_the_hook_never_runs(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    let wiring = wire(cx);

    let window = open_window(&app_state, cx).await;
    // A live run: steps that keep arriving to a task of this process.
    let (tx, mut rx) = mpsc::unbounded::<usize>();
    let steps = Rc::new(Cell::new(0));
    cx.update(|cx| {
        let steps = steps.clone();
        cx.spawn(async move |_| {
            while rx.next().await.is_some() {
                steps.set(steps.get() + 1);
            }
        })
        .detach();
    });
    tx.unbounded_send(1).unwrap();
    cx.run_until_parked();

    close_window(window.window, cx);
    assert_eq!(window_count(cx), 0);
    assert_eq!(
        wiring.hook_calls.get(),
        0,
        "the close-window hook never ran"
    );
    assert_eq!(wiring.quits.get(), 0);

    tx.unbounded_send(2).unwrap();
    cx.run_until_parked();
    assert_eq!(steps.get(), 2, "the run kept running after the last close");
}

#[gpui::test]
async fn test_a_dirty_untitled_buffer_reopens_as_the_sessions_buffer(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    let _wiring = wire(cx);

    let window = open_window(&app_state, cx).await;
    let project = window
        .workspace
        .read_with(cx, |workspace, _| workspace.project().clone());
    let buffer = project
        .update(cx, |project, cx| project.create_buffer(None, true, cx))
        .await
        .unwrap();
    let workspace = window.workspace.clone();
    let editor = window
        .window
        .update(cx, |_, window, cx| {
            let editor = cx.new(|cx| {
                editor::Editor::for_buffer(buffer.clone(), Some(project.clone()), window, cx)
            });
            workspace.update(cx, |workspace, cx| {
                workspace.add_item_to_active_pane(Box::new(editor.clone()), None, true, window, cx);
            });
            window.focus(&editor.focus_handle(cx), cx);
            editor
        })
        .unwrap();
    buffer.update(cx, |buffer, cx| {
        buffer.edit([(0..0, "untitled text")], None, cx)
    });
    cx.run_until_parked();
    drop(editor);
    drop(workspace);
    let handle = window.window;
    drop(window);
    // The last close writes the editor's hot-exit snapshot of the untitled text.
    close_window(handle, cx);
    assert_eq!(window_count(cx), 0);

    // The window reopens on the session's last layout and restores that editor row.
    ensure_window(&app_state, no_fallback, cx).await.unwrap();
    let reopened = only_window(cx);
    let shown = reopened
        .read_with(cx, |multi_workspace, cx| {
            multi_workspace
                .workspace()
                .read(cx)
                .active_item(cx)
                .and_then(|item| crate::session::editor_buffer(item.as_ref(), cx))
        })
        .unwrap();
    assert_eq!(shown, Some(buffer.clone()), "the session's untitled buffer");
    let untitled = project.read_with(cx, |project, cx| {
        project
            .opened_buffers(cx)
            .into_iter()
            .filter(|buffer| buffer.read(cx).file().is_none())
            .count()
    });
    assert_eq!(untitled, 1, "no second buffer from the snapshot");
    assert_eq!(
        buffer.read_with(cx, |buffer, _| buffer.text()),
        "untitled text"
    );
}

#[gpui::test]
async fn test_a_second_quit_at_zero_windows_is_the_same_quit(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    let _wiring = wire(cx);
    let window = open_window(&app_state, cx).await;
    let (_editor, buffer) = open_editor(&window, "a.txt", cx).await;
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "unsaved ")], None, cx));
    let handle = window.window;
    drop(window);
    close_window(handle, cx);
    assert_eq!(window_count(cx), 0);

    let ensures = Rc::new(Cell::new(0));
    let thens = Rc::new(RefCell::new(Vec::new()));
    let quit = |cx: &mut TestAppContext| {
        let ensures = ensures.clone();
        let thens = thens.clone();
        let app_state = app_state.clone();
        cx.update(|cx| {
            survival::quit_through_window(
                false,
                move |cx| {
                    ensures.set(ensures.get() + 1);
                    survival::ensure_window(app_state, no_fallback, cx)
                },
                move |opened, _| thens.borrow_mut().push(opened),
                cx,
            )
        })
    };
    assert!(quit(cx));
    assert!(quit(cx), "the second quit is taken by the first");
    cx.run_until_parked();
    assert_eq!(ensures.get(), 1, "one window comes up");
    assert_eq!(*thens.borrow(), vec![true]);
    assert_eq!(window_count(cx), 1);

    // With the window up, a quit asks in it.
    assert!(!quit(cx));
    assert_eq!(ensures.get(), 1);
}

#[gpui::test]
async fn test_keeps_running_observers_run_only_when_it_changes(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_harness(cx).await;
    set_server_enabled(false, cx);
    let calls = Rc::new(Cell::new(0));
    let _subscription = cx.update(|cx| {
        let calls = calls.clone();
        survival::observe_keeps_running(move |_| calls.set(calls.get() + 1), cx)
    });

    set_server_enabled(true, cx);
    assert_eq!(calls.get(), 1);
    // Focus and buffer changes notify the session and leave it on.
    let window = open_window(&app_state, cx).await;
    open_editor(&window, "a.txt", cx).await;
    open_editor(&window, "b.txt", cx).await;
    assert_eq!(calls.get(), 1);
    set_server_enabled(false, cx);
    assert_eq!(calls.get(), 2);
}
