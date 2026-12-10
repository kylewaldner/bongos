//! The desktop across a restart with the server on: two windows on one project come back as two
//! windows with their own pane layouts, and after a `SIGTERM` quit the windows and the unsaved
//! text come back too, the text through the recovery offer of the first window.
//!
//! Each start is its own app sharing the first one's database and data directory, as a second
//! process would.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bongos_minibuffer::ReadKeyView;
use bongos_server::{DataDir, Signal, test_support};
use editor::Editor;
use gpui::{BorrowAppContext as _, Entity, TestAppContext, VisualTestContext, WindowHandle};
use language::Buffer;
use serde_json::json;
use session::Session;
use settings::SettingsStore;
use util::path;
use workspace::{AppState, MultiWorkspace, OpenMode, OpenOptions, Workspace};

use super::tests::init_test;

/// Starts an app with the server on, its recovery files under `data_dir` and, when given, the
/// database of an earlier start.
async fn launch(
    data_dir: &Path,
    database: Option<db::AppDatabase>,
    cx: &mut TestAppContext,
) -> Arc<AppState> {
    let app_state = init_test(cx);
    cx.update(|cx| {
        if let Some(database) = database {
            cx.set_global(database);
        }
        test_support::use_data_dir(DataDir::At(data_dir.to_path_buf()), cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.server.get_or_insert_default().enabled = Some(true);
            });
        });
    });
    app_state
        .fs
        .as_fake()
        .insert_tree(
            path!("/root"),
            json!({ "a.txt": "alpha\n", "b.txt": "beta\n" }),
        )
        .await;
    cx.run_until_parked();
    app_state
}

async fn open_window(
    app_state: &Arc<AppState>,
    cx: &mut TestAppContext,
) -> (WindowHandle<MultiWorkspace>, Entity<Workspace>) {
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
        .expect("the window opens");
    cx.run_until_parked();
    (result.window, result.workspace)
}

/// Opens `/root/<name>` in the active pane, or in a new pane to the right with `split`, and
/// returns its buffer.
async fn open_file(
    window: WindowHandle<MultiWorkspace>,
    workspace: &Entity<Workspace>,
    name: &str,
    split: bool,
    cx: &mut TestAppContext,
) -> Entity<Buffer> {
    let path = PathBuf::from(path!("/root")).join(name);
    let opened = window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                if split {
                    workspace.split_abs_path(path, false, window, cx)
                } else {
                    workspace.open_abs_path(path, OpenOptions::default(), window, cx)
                }
            })
        })
        .unwrap()
        .await
        .expect("the file opens");
    cx.run_until_parked();
    cx.read(|cx| {
        opened
            .act_as::<Editor>(cx)
            .and_then(|editor| editor.read(cx).buffer().read(cx).as_singleton())
            .expect("an editor of one buffer")
    })
}

/// The desktop the tests restore: the first window has `a.txt` and `b.txt` side by side, the
/// second only `b.txt`. Returns the first window's `a.txt` buffer.
async fn open_desktop(app_state: &Arc<AppState>, cx: &mut TestAppContext) -> Entity<Buffer> {
    let (first, first_workspace) = open_window(app_state, cx).await;
    let a = open_file(first, &first_workspace, "a.txt", false, cx).await;
    open_file(first, &first_workspace, "b.txt", true, cx).await;
    let (second, second_workspace) = open_window(app_state, cx).await;
    open_file(second, &second_workspace, "b.txt", false, cx).await;
    // Let the throttled item serialization run, as time passing does in the app.
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    a
}

async fn flush_serialization(cx: &mut TestAppContext) {
    let tasks = cx.update(|cx| {
        let mut tasks = Vec::new();
        for window in windows(cx) {
            window
                .update(cx, |multi_workspace, window, cx| {
                    for workspace in multi_workspace.workspaces() {
                        tasks.push(workspace.update(cx, |workspace, cx| {
                            workspace.flush_serialization(window, cx)
                        }));
                    }
                    tasks.push(multi_workspace.flush_serialization());
                })
                .unwrap();
        }
        tasks
    });
    futures::future::join_all(tasks).await;
    cx.run_until_parked();
}

fn windows(cx: &gpui::App) -> Vec<WindowHandle<MultiWorkspace>> {
    cx.windows()
        .into_iter()
        .filter_map(|window| window.downcast::<MultiWorkspace>())
        .collect()
}

/// Each window's panes, each pane's tab titles in order; windows sorted.
fn layouts(cx: &mut TestAppContext) -> Vec<Vec<Vec<String>>> {
    let mut layouts = cx.update(|cx| {
        windows(cx)
            .into_iter()
            .map(|window| {
                window
                    .read_with(cx, |multi_workspace, cx| {
                        multi_workspace
                            .workspace()
                            .read(cx)
                            .panes()
                            .iter()
                            .map(|pane| {
                                pane.read(cx)
                                    .items()
                                    .map(|item| item.tab_content_text(0, cx).to_string())
                                    .collect::<Vec<_>>()
                            })
                            .filter(|tabs| !tabs.is_empty())
                            .collect::<Vec<_>>()
                    })
                    .unwrap()
            })
            .collect::<Vec<_>>()
    });
    layouts.sort();
    layouts
}

fn expected_layouts() -> Vec<Vec<Vec<String>>> {
    let tabs = |names: &[&str]| names.iter().map(|name| name.to_string()).collect();
    vec![
        vec![tabs(&["a.txt"]), tabs(&["b.txt"])],
        vec![tabs(&["b.txt"])],
    ]
}

/// The next start: an app on the first one's database and data directory, whose session follows
/// the first one's.
async fn relaunch(
    data_dir: &Path,
    first: &Arc<AppState>,
    cx_a: &mut TestAppContext,
    cx_b: &mut TestAppContext,
) -> Arc<AppState> {
    let (database, session_id) = cx_a.read(|cx| {
        (
            db::AppDatabase(db::AppDatabase::global(cx).clone()),
            first.session.read(cx).id().to_owned(),
        )
    });
    let app_state = launch(data_dir, Some(database), cx_b).await;
    cx_b.update(|cx| {
        app_state.session.update(cx, |session, _| {
            session.replace_session_for_test(Session::test_with_old_session(session_id));
        });
    });
    app_state
}

async fn restore(app_state: &Arc<AppState>, cx: &mut TestAppContext) {
    let mut async_cx = cx.to_async();
    crate::restore_or_create_workspace(app_state.clone(), &mut async_cx)
        .await
        .expect("the workspaces restore");
    cx.run_until_parked();
}

#[gpui::test]
async fn test_two_windows_on_one_project_restore_with_their_own_layouts(
    cx_a: &mut TestAppContext,
    cx_b: &mut TestAppContext,
) {
    let data_dir = tempfile::tempdir().unwrap();
    let first = launch(data_dir.path(), None, cx_a).await;
    open_desktop(&first, cx_a).await;
    assert_eq!(layouts(cx_a), expected_layouts());
    flush_serialization(cx_a).await;

    let second = relaunch(data_dir.path(), &first, cx_a, cx_b).await;
    restore(&second, cx_b).await;
    assert_eq!(layouts(cx_b), expected_layouts());
}

#[gpui::test]
async fn test_after_a_sigterm_quit_windows_and_unsaved_text_come_back(
    cx_a: &mut TestAppContext,
    cx_b: &mut TestAppContext,
) {
    let data_dir = tempfile::tempdir().unwrap();
    let first = launch(data_dir.path(), None, cx_a).await;
    let a = open_desktop(&first, cx_a).await;
    a.update(cx_a, |buffer, cx| {
        buffer.edit([(0..0, "unsaved ")], None, cx)
    });
    cx_a.run_until_parked();

    cx_a.update(|cx| test_support::deliver_signal(Signal::Terminate, cx));
    cx_a.run_until_parked();
    let recovery_dir = DataDir::At(data_dir.path().to_path_buf()).recovery_dir();
    assert_eq!(
        std::fs::read_dir(&recovery_dir).unwrap().count(),
        1,
        "the quit wrote the unsaved buffer's recovery file"
    );

    // The next start took the instance lock free: it sets the files aside before any window
    // opens, restores the windows and offers the files in the first one.
    let second = relaunch(data_dir.path(), &first, cx_a, cx_b).await;
    let leftovers = cx_b
        .update(|cx| bongos_server::set_aside_leftovers(true, cx).expect("the quit left a file"));
    restore(&second, cx_b).await;
    assert_eq!(layouts(cx_b), expected_layouts());
    let fs = second.fs.clone();
    let _ = cx_b.update(|cx| bongos_server::offer_recovery_at_first_window(leftovers, fs, cx));
    cx_b.run_until_parked();

    let asking = cx_b
        .update(|cx| {
            windows(cx).into_iter().find(|window| {
                window
                    .read_with(cx, |multi_workspace, cx| {
                        multi_workspace
                            .workspace()
                            .read(cx)
                            .active_modal::<ReadKeyView>(cx)
                            .is_some_and(|view| {
                                view.read(cx)
                                    .prompt_text()
                                    .starts_with("Recover 1 unsaved buffer?")
                            })
                    })
                    .unwrap_or(false)
            })
        })
        .expect("a restored window asks");
    let mut asking_cx = VisualTestContext::from_window(asking.into(), cx_b);
    asking_cx.simulate_keystrokes("y");
    asking_cx.run_until_parked();

    let restored_a = cx_b.update(|cx| {
        let workspace = asking.read(cx).unwrap().workspace().clone();
        let workspace = workspace.read(cx);
        workspace
            .items(cx)
            .filter_map(|item| item.act_as::<Editor>(cx))
            .filter_map(|editor| editor.read(cx).buffer().read(cx).as_singleton())
            .find(|buffer| {
                buffer
                    .read(cx)
                    .file()
                    .is_some_and(|file| file.path().as_unix_str() == "a.txt")
            })
            .map(|buffer| {
                let buffer = buffer.read(cx);
                (buffer.text(), buffer.is_dirty())
            })
    });
    assert_eq!(restored_a, Some(("unsaved alpha\n".to_string(), true)));
    // The answered file is gone; the buffer keeps a recovery file of its own.
    let offered = DataDir::At(data_dir.path().to_path_buf()).offered_dir();
    assert_eq!(std::fs::read_dir(&offered).unwrap().count(), 0);
    assert_eq!(std::fs::read_dir(&recovery_dir).unwrap().count(), 1);
}
