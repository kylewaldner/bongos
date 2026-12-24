//! The session across two real windows: what it holds, the orders it keeps, and the state every
//! window already shares (the kill ring, minibuffer histories and the focused task) next to the
//! state each window keeps for itself (pane layout and cursors).

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use bongos_minibuffer::HistoryStore;
use bongos_work::{Focus, FocusStatus, WorkDirs};
use editor::Editor;
use editor::actions::{KillRingCut, KillRingYank, MoveToEnd};
use gpui::{AppContext as _, BorrowAppContext as _, Entity, Focusable as _, TestAppContext};
use language::{Buffer, Point};
use serde_json::json;
use settings::SettingsStore;
use util::path;
use workspace::{
    AppState, CloseIntent, OpenMode, OpenResult, SaveIntent, SessionProjects, SplitDirection,
    Workspace,
};

use crate::signals::{FakeSignalSource, SignalHooks};
use crate::{DataDir, Session, Signal};

/// What a test drives in place of the real data directory, signals, quit and exit.
pub(crate) struct Harness {
    pub data_dir: tempfile::TempDir,
    pub signals: FakeSignalSource,
    /// How many times a signal asked the app to quit.
    pub quits: Rc<Cell<usize>>,
    /// The codes the process was told to exit with.
    pub exits: Arc<Mutex<Vec<i32>>>,
    /// The signals that took their default action because the server was off.
    pub defaults: Arc<Mutex<Vec<Signal>>>,
}

impl Harness {
    pub fn recovery_dir(&self) -> PathBuf {
        DataDir::At(self.data_dir.path().to_path_buf()).recovery_dir()
    }
}

struct KeepHarness(#[allow(dead_code)] Harness);

impl gpui::Global for KeepHarness {}

pub(crate) async fn init_harness(cx: &mut TestAppContext) -> (Arc<AppState>, Harness) {
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        cx.set_global(db::AppDatabase::test_new());
        theme_settings::init(theme::LoadThemes::JustBase, cx);
    });
    let app_state = cx.update(AppState::test);
    let harness = Harness {
        data_dir: tempfile::tempdir().unwrap(),
        signals: FakeSignalSource::default(),
        quits: Rc::new(Cell::new(0)),
        exits: Arc::new(Mutex::new(Vec::new())),
        defaults: Arc::new(Mutex::new(Vec::new())),
    };
    let hooks = SignalHooks {
        source: Box::new(harness.signals.clone()),
        quit: {
            let quits = harness.quits.clone();
            Rc::new(move |_| quits.set(quits.get() + 1))
        },
        exit: {
            let exits = harness.exits.clone();
            Arc::new(move |code| exits.lock().unwrap().push(code))
        },
        default_action: {
            let defaults = harness.defaults.clone();
            Arc::new(move |signal| defaults.lock().unwrap().push(signal))
        },
    };
    let data_dir = DataDir::At(harness.data_dir.path().to_path_buf());
    cx.update(|cx| {
        editor::init(cx);
        crate::init_with(data_dir, Some(hooks), None, cx);
    });
    app_state
        .fs
        .as_fake()
        .insert_tree(
            path!("/root"),
            json!({ "a.txt": "alpha\nsecond\n", "b.txt": "beta\n" }),
        )
        .await;
    (app_state, harness)
}

async fn init_test(cx: &mut TestAppContext) -> Arc<AppState> {
    let (app_state, harness) = init_harness(cx).await;
    cx.update(|cx| cx.set_global(KeepHarness(harness)));
    app_state
}

pub(crate) fn set_server_enabled(enabled: bool, cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.server.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
    cx.run_until_parked();
}

pub(crate) fn session(cx: &mut TestAppContext) -> Entity<Session> {
    cx.update(|cx| Session::global(cx).expect("init creates the session"))
}

pub(crate) async fn open_window(app_state: &Arc<AppState>, cx: &mut TestAppContext) -> OpenResult {
    let result = cx
        .update(|cx| {
            Workspace::new_local(
                vec![PathBuf::from(path!("/root"))],
                app_state.clone(),
                None,
                None,
                None,
                OpenMode::NewWindow,
                cx,
            )
        })
        .await
        .unwrap();
    cx.run_until_parked();
    result
}

/// Opens `name` under `/root` in an editor tab of the window, focused, and returns the editor and
/// its buffer.
pub(crate) async fn open_editor(
    result: &OpenResult,
    name: &str,
    cx: &mut TestAppContext,
) -> (Entity<Editor>, Entity<Buffer>) {
    let project = result
        .workspace
        .read_with(cx, |workspace, _| workspace.project().clone());
    let path = PathBuf::from(path!("/root")).join(name);
    let buffer = project
        .update(cx, |project, cx| project.open_local_buffer(path, cx))
        .await
        .unwrap();
    let workspace = result.workspace.clone();
    let tab_buffer = buffer.clone();
    let editor = result
        .window
        .update(cx, |_, window, cx| {
            let editor = cx.new(|cx| Editor::for_buffer(tab_buffer, Some(project), window, cx));
            workspace.update(cx, |workspace, cx| {
                workspace.add_item_to_active_pane(Box::new(editor.clone()), None, true, window, cx);
            });
            window.focus(&editor.focus_handle(cx), cx);
            editor
        })
        .unwrap();
    cx.run_until_parked();
    (editor, buffer)
}

fn activate(result: &OpenResult, cx: &mut TestAppContext) {
    result
        .window
        .update(cx, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
}

async fn close_active_tab(result: &OpenResult, cx: &mut TestAppContext) {
    let workspace = result.workspace.clone();
    let close = result
        .window
        .update(cx, |_, window, cx| {
            let pane = workspace.read(cx).active_pane().clone();
            pane.update(cx, |pane, cx| {
                let id = pane.active_item().expect("a tab is open").item_id();
                pane.close_item_by_id(id, SaveIntent::Skip, window, cx)
            })
        })
        .unwrap();
    cx.run_until_parked();
    close.await.unwrap();
}

/// Takes the active tab out of its pane without a save prompt, as if it were closed while its
/// buffer stays dirty.
pub(crate) fn remove_active_tab(result: &OpenResult, cx: &mut TestAppContext) {
    let workspace = result.workspace.clone();
    result
        .window
        .update(cx, |_, window, cx| {
            let pane = workspace.read(cx).active_pane().clone();
            pane.update(cx, |pane, cx| {
                let id = pane.active_item().expect("a tab is open").item_id();
                pane.remove_item(id, false, false, window, cx);
            })
        })
        .unwrap();
    cx.run_until_parked();
}

fn remove_window(result: OpenResult, cx: &mut TestAppContext) {
    result
        .window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    drop(result);
    cx.run_until_parked();
}

fn buffer_ids(buffers: &[&Entity<Buffer>], cx: &mut TestAppContext) -> Vec<language::BufferId> {
    buffers
        .iter()
        .map(|buffer| buffer.read_with(cx, |buffer, _| buffer.remote_id()))
        .collect()
}

#[gpui::test]
async fn test_buffer_outlives_its_tab_and_window(cx: &mut TestAppContext) {
    let app_state = init_test(cx).await;
    set_server_enabled(true, cx);
    let first = open_window(&app_state, cx).await;
    let _second = open_window(&app_state, cx).await;

    let (editor, buffer) = open_editor(&first, "a.txt", cx).await;
    let weak = buffer.downgrade();
    drop((editor, buffer));
    close_active_tab(&first, cx).await;
    remove_window(first, cx);

    let buffer = weak.upgrade().expect("the session holds the buffer");
    session(cx).read_with(cx, |session, _| {
        assert_eq!(session.retained_buffers(), std::slice::from_ref(&buffer));
    });
}

#[gpui::test]
async fn test_recency_follows_focus_across_windows(cx: &mut TestAppContext) {
    let app_state = init_test(cx).await;
    set_server_enabled(true, cx);
    let first = open_window(&app_state, cx).await;
    let second = open_window(&app_state, cx).await;

    activate(&first, cx);
    let (_a_editor, a) = open_editor(&first, "a.txt", cx).await;
    let expected = buffer_ids(&[&a], cx);
    session(cx).read_with(cx, |session, _| assert_eq!(session.recency(), expected));

    activate(&second, cx);
    let (_b_editor, b) = open_editor(&second, "b.txt", cx).await;
    let expected = buffer_ids(&[&b, &a], cx);
    session(cx).read_with(cx, |session, _| assert_eq!(session.recency(), expected));

    // Focusing a window bumps the buffer its active tab shows.
    activate(&first, cx);
    let expected = buffer_ids(&[&a, &b], cx);
    session(cx).read_with(cx, |session, _| assert_eq!(session.recency(), expected));

    activate(&second, cx);
    let expected = buffer_ids(&[&b, &a], cx);
    session(cx).read_with(cx, |session, _| assert_eq!(session.recency(), expected));

    // The switcher's seam sees the same order.
    let by_recency = cx.update(|cx| workspace::session_buffers_by_recency(cx));
    assert_eq!(by_recency, vec![b.clone(), a.clone()]);

    // A tab that becomes active in the focused window bumps its buffer.
    activate(&first, cx);
    let (_b_in_first, _) = open_editor(&first, "b.txt", cx).await;
    let expected = buffer_ids(&[&b, &a], cx);
    session(cx).read_with(cx, |session, _| assert_eq!(session.recency(), expected));
}

#[gpui::test]
async fn test_window_order_follows_activation(cx: &mut TestAppContext) {
    let app_state = init_test(cx).await;
    set_server_enabled(true, cx);
    let first = open_window(&app_state, cx).await;
    let second = open_window(&app_state, cx).await;

    activate(&first, cx);
    activate(&second, cx);
    let order = session(cx).read_with(cx, |session, cx| session.windows_by_recency(cx));
    assert_eq!(order, vec![second.window, first.window]);

    activate(&first, cx);
    let order = session(cx).read_with(cx, |session, cx| session.windows_by_recency(cx));
    assert_eq!(order, vec![first.window, second.window]);

    let first_window = first.window;
    remove_window(second, cx);
    let order = session(cx).read_with(cx, |session, cx| session.windows_by_recency(cx));
    assert_eq!(order, vec![first_window]);
}

#[gpui::test]
async fn test_disabled_session_holds_nothing(cx: &mut TestAppContext) {
    let app_state = init_test(cx).await;
    set_server_enabled(false, cx);
    let first = open_window(&app_state, cx).await;
    let second = open_window(&app_state, cx).await;
    let (editor, buffer) = open_editor(&first, "a.txt", cx).await;
    activate(&second, cx);
    activate(&first, cx);

    session(cx).read_with(cx, |session, cx| {
        assert!(!session.is_enabled());
        assert!(session.retained_buffers().is_empty());
        assert!(session.recency().is_empty());
        assert!(session.windows_by_recency(cx).is_empty());
    });
    cx.update(|cx| {
        assert!(!SessionProjects::enabled(cx));
        assert!(workspace::session_buffers(cx).is_none());
    });

    let weak = buffer.downgrade();
    drop((editor, buffer));
    close_active_tab(&first, cx).await;
    remove_window(first, cx);
    assert!(weak.upgrade().is_none(), "nothing keeps a closed buffer");
}

#[gpui::test]
async fn test_kill_in_one_window_yanks_in_the_other(cx: &mut TestAppContext) {
    let app_state = init_test(cx).await;
    set_server_enabled(true, cx);
    let first = open_window(&app_state, cx).await;
    let second = open_window(&app_state, cx).await;

    let (_a_editor, a) = open_editor(&first, "a.txt", cx).await;
    cx.dispatch_action(first.window.into(), KillRingCut);
    a.read_with(cx, |buffer, _| assert_eq!(buffer.text(), "\nsecond\n"));

    let (_b_editor, b) = open_editor(&second, "b.txt", cx).await;
    cx.dispatch_action(second.window.into(), KillRingYank);
    b.read_with(cx, |buffer, _| assert_eq!(buffer.text(), "alphabeta\n"));
}

#[gpui::test]
async fn test_minibuffer_history_is_shared_by_windows(cx: &mut TestAppContext) {
    let app_state = init_test(cx).await;
    set_server_enabled(true, cx);
    let first = open_window(&app_state, cx).await;
    let second = open_window(&app_state, cx).await;

    first
        .window
        .update(cx, |_, _, cx| {
            let history = HistoryStore::global(cx);
            history.push("find-file", "a.txt", cx);
            history.push("find-file", "b.txt", cx);
        })
        .unwrap();

    // M-p in the second window's minibuffer walks back from the newest entry.
    let walked = second
        .window
        .update(cx, |_, _, cx| {
            let ring = HistoryStore::global(cx).ring("find-file");
            (0..2)
                .filter_map(|position| ring.get(position).map(str::to_string))
                .collect::<Vec<_>>()
        })
        .unwrap();
    assert_eq!(walked, ["b.txt", "a.txt"]);
}

#[gpui::test]
async fn test_task_focus_changes_both_status_bars(cx: &mut TestAppContext) {
    let app_state = init_test(cx).await;
    cx.update(|cx| {
        bongos_work::init(
            app_state.fs.clone(),
            WorkDirs {
                root: PathBuf::from(path!("/work")),
                worktrees: PathBuf::from(path!("/work-trees")),
                locations: None,
                projects: None,
            },
            cx,
        );
    });
    set_server_enabled(true, cx);
    let first = open_window(&app_state, cx).await;
    let second = open_window(&app_state, cx).await;

    let mut counts = Vec::new();
    let mut statuses = Vec::new();
    for result in [&first, &second] {
        let status = result
            .window
            .update(cx, |_, _, cx| cx.new(FocusStatus::new))
            .unwrap();
        let notified = Rc::new(Cell::new(0));
        counts.push(notified.clone());
        cx.update(|cx| {
            cx.observe(&status, move |_, _| notified.set(notified.get() + 1))
                .detach();
        });
        statuses.push(status);
    }

    let focus = cx.update(|cx| Focus::global(cx).expect("work init creates the focus"));
    focus.update(cx, |focus, cx| focus.set(Some("t1".to_string()), cx));
    cx.run_until_parked();

    for count in &counts {
        assert!(count.get() > 0, "both status bars redraw");
    }
    for result in [&first, &second] {
        let focused = result
            .window
            .update(cx, |_, _, cx| {
                Focus::global(cx).and_then(|focus| focus.read(cx).task_id().map(str::to_string))
            })
            .unwrap();
        assert_eq!(focused.as_deref(), Some("t1"));
    }
}

#[gpui::test]
async fn test_pane_layout_and_cursor_are_per_window(cx: &mut TestAppContext) {
    let app_state = init_test(cx).await;
    set_server_enabled(true, cx);
    let first = open_window(&app_state, cx).await;
    let second = open_window(&app_state, cx).await;
    let (first_editor, first_buffer) = open_editor(&first, "a.txt", cx).await;
    let (second_editor, second_buffer) = open_editor(&second, "a.txt", cx).await;
    assert_eq!(first_buffer, second_buffer, "the windows share the buffer");

    let workspace = first.workspace.clone();
    let editor = first_editor.clone();
    first
        .window
        .update(cx, |_, window, cx| {
            editor.update(cx, |editor, cx| editor.move_to_end(&MoveToEnd, window, cx));
            workspace.update(cx, |workspace, cx| {
                let pane = workspace.active_pane().clone();
                workspace.split_pane(pane, SplitDirection::Right, window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();

    let cursor = |editor: &Entity<Editor>, cx: &mut TestAppContext| {
        editor.update(cx, |editor, cx| {
            let snapshot = editor.display_snapshot(cx);
            editor.selections.newest::<Point>(&snapshot).head()
        })
    };
    assert_eq!(cursor(&first_editor, cx), Point::new(2, 0));
    assert_eq!(cursor(&second_editor, cx), Point::new(0, 0));

    let panes = |result: &OpenResult, cx: &mut TestAppContext| {
        result
            .workspace
            .read_with(cx, |workspace, _| workspace.center_panes().len())
    };
    assert_eq!(panes(&first, cx), 2);
    assert_eq!(panes(&second, cx), 1);
}

#[gpui::test]
async fn test_empty_session(cx: &mut TestAppContext) {
    let _app_state = init_test(cx).await;
    set_server_enabled(true, cx);
    session(cx).read_with(cx, |session, cx| {
        assert!(session.is_enabled());
        assert!(session.windows_by_recency(cx).is_empty());
        assert!(session.retained_buffers().is_empty());
        assert!(session.recency().is_empty());
        assert!(session.dirty_buffers(cx).is_empty());
    });
    cx.update(|cx| {
        assert!(SessionProjects::enabled(cx));
        assert!(workspace::session_buffers_by_recency(cx).is_empty());
    });
}

#[gpui::test]
async fn test_buffer_open_in_two_windows_is_held_once(cx: &mut TestAppContext) {
    let app_state = init_test(cx).await;
    set_server_enabled(true, cx);
    let first = open_window(&app_state, cx).await;
    let second = open_window(&app_state, cx).await;
    let (_first_editor, buffer) = open_editor(&first, "a.txt", cx).await;
    let (_second_editor, again) = open_editor(&second, "a.txt", cx).await;
    assert_eq!(buffer, again);

    session(cx).read_with(cx, |session, _| {
        assert_eq!(session.retained_buffers(), std::slice::from_ref(&buffer));
    });
}

#[gpui::test]
async fn test_held_buffer_leaves_only_through_kill(cx: &mut TestAppContext) {
    let app_state = init_test(cx).await;
    set_server_enabled(true, cx);
    let first = open_window(&app_state, cx).await;
    let (editor, buffer) = open_editor(&first, "a.txt", cx).await;
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "x")], None, cx));
    drop(editor);
    remove_active_tab(&first, cx);

    let session = session(cx);
    session.read_with(cx, |session, cx| {
        assert_eq!(session.dirty_buffers(cx), vec![buffer.clone()]);
    });
    let refused = session.update(cx, |session, cx| session.kill(&buffer, cx));
    assert!(refused.is_err(), "a dirty buffer is never killed silently");
    let refused = session.update(cx, |session, cx| session.release(&buffer, cx));
    assert!(refused.is_err(), "nor released");

    // Turning the session off would drop the unsaved edit, so it stays on.
    set_server_enabled(false, cx);
    session.read_with(cx, |session, _| {
        assert!(session.is_enabled());
        assert_eq!(session.retained_buffers(), std::slice::from_ref(&buffer));
    });

    let project = first
        .workspace
        .read_with(cx, |workspace, _| workspace.project().clone());
    project
        .update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
        .await
        .unwrap();
    session
        .update(cx, |session, cx| session.kill(&buffer, cx))
        .unwrap();
    session.read_with(cx, |session, _| {
        assert!(session.retained_buffers().is_empty());
        assert!(session.recency().is_empty());
    });
    remove_window(first, cx);
    session.read_with(cx, |session, _| {
        assert!(!session.retained_buffers().contains(&buffer));
    });
}

#[gpui::test]
async fn test_quit_asks_about_a_dirty_buffer_only_the_session_holds(cx: &mut TestAppContext) {
    let app_state = init_test(cx).await;
    set_server_enabled(true, cx);
    let first = open_window(&app_state, cx).await;
    let (editor, buffer) = open_editor(&first, "a.txt", cx).await;
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "edited ")], None, cx));
    drop(editor);
    remove_active_tab(&first, cx);

    let quit = |cx: &mut TestAppContext| {
        let workspace = first.workspace.clone();
        first
            .window
            .update(cx, |_, window, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.prepare_to_close(CloseIntent::Quit, window, cx)
                })
            })
            .unwrap()
    };

    let close = quit(cx);
    cx.run_until_parked();
    assert!(
        cx.has_pending_prompt(),
        "quitting asks about the held buffer"
    );
    cx.simulate_prompt_answer("Cancel");
    assert!(!close.await.unwrap(), "cancel stops the quit");

    let close = quit(cx);
    cx.run_until_parked();
    cx.simulate_prompt_answer("Save All");
    assert!(close.await.unwrap());
    let saved = app_state
        .fs
        .load(path!("/root/a.txt").as_ref())
        .await
        .unwrap();
    assert_eq!(saved, "edited alpha\nsecond\n");
}

#[gpui::test]
async fn test_discarding_at_quit_lets_the_buffer_go(cx: &mut TestAppContext) {
    let (app_state, harness) = init_harness(cx).await;
    set_server_enabled(true, cx);
    let first = open_window(&app_state, cx).await;
    let (editor, buffer) = open_editor(&first, "a.txt", cx).await;
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "edited ")], None, cx));
    drop(editor);
    remove_active_tab(&first, cx);
    cx.executor().advance_clock(crate::RECOVERY_DEBOUNCE);
    cx.run_until_parked();
    let recovery_files = || {
        std::fs::read_dir(harness.recovery_dir())
            .map(|entries| entries.count())
            .unwrap_or(0)
    };
    assert_eq!(recovery_files(), 1);

    let workspace = first.workspace.clone();
    let close = first
        .window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.prepare_to_close(CloseIntent::Quit, window, cx)
            })
        })
        .unwrap();
    cx.run_until_parked();
    cx.simulate_prompt_answer("Discard");
    assert!(close.await.unwrap());
    session(cx).read_with(cx, |session, cx| {
        assert!(session.retained_buffers().is_empty());
        assert!(session.dirty_buffers(cx).is_empty());
    });
    cx.run_until_parked();
    assert_eq!(recovery_files(), 0, "discarding removes the recovery file");
}
