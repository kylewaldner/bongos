//! Quitting with scratch buffers: one echoed line names the scratch buffers whose text is
//! discarded, they never prompt, a dirty file still does, and a restart brings the scratch tabs
//! back empty with no scratch text in the session database.

use std::{path::Path, sync::Arc, time::Duration};

use bongos_buffers::{Origin, ScratchBuffers, quit::take_logged_notices};
use editor::Editor;
use gpui::{BorrowAppContext as _, Entity, TestAppContext, WindowHandle};
use project::Project;
use serde_json::json;
use session::Session;
use settings::SettingsStore;
use util::path;
use workspace::{AppState, MultiWorkspace, OpenMode, Workspace, WorkspaceDb};
use zed_actions::Quit;

use super::tests::init_test;

const NOTICE: &str = "Scratch buffers with text will be discarded: *scratch*";

fn setup(cx: &mut TestAppContext) -> Arc<AppState> {
    let app_state = init_test(cx);
    cx.update(|cx| {
        super::init(cx);
        bongos_minibuffer::init(cx);
        bongos_buffers::init(cx);
    });
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                // A quit with the server on keeps unsaved files, so the prompt tests need it off.
                content.server.get_or_insert_default().enabled = Some(false);
                content.scratch_buffers.get_or_insert_default().enabled = Some(true);
                let minibuffer = content.minibuffer.get_or_insert_default();
                minibuffer.enabled_for = Some(vec![bongos_minibuffer::MESSAGES.to_string()]);
                minibuffer.style = Some(settings::MinibufferStyleContent::Minibuffer);
            });
        });
    });
    take_logged_notices();
    app_state
}

/// A window on `/dir` (holding `a.txt`), active.
async fn open_window(
    app_state: &Arc<AppState>,
    cx: &mut TestAppContext,
) -> (
    WindowHandle<MultiWorkspace>,
    Entity<Workspace>,
    Entity<Project>,
) {
    app_state
        .fs
        .as_fake()
        .insert_tree(path!("/dir"), json!({ "a.txt": "content a" }))
        .await;
    let project = Project::test(app_state.fs.clone(), [path!("/dir").as_ref()], cx).await;
    let window = cx.add_window({
        let project = project.clone();
        |window, cx| MultiWorkspace::test_new(project, window, cx)
    });
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    window
        .update(cx, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
    (window, workspace, project)
}

/// Creates the scratch buffer `name` holding `chars` characters and shows it.
fn scratch(
    window: WindowHandle<MultiWorkspace>,
    workspace: &Entity<Workspace>,
    name: &str,
    chars: usize,
    cx: &mut TestAppContext,
) -> Entity<Editor> {
    let editor = window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                ScratchBuffers::create(workspace, name, Origin::User, window, cx)
                    .expect("a local project creates");
                let pane = workspace.active_pane().clone();
                ScratchBuffers::reveal(name, workspace, &pane, window, cx)
                    .expect("the name is live")
            })
        })
        .unwrap();
    window
        .update(cx, |_, window, cx| {
            editor.update(cx, |editor, cx| {
                editor.insert(&"x".repeat(chars), window, cx)
            })
        })
        .unwrap();
    cx.run_until_parked();
    editor
}

fn echoed(window: WindowHandle<MultiWorkspace>, cx: &mut TestAppContext) -> Vec<String> {
    window
        .update(cx, |_, window, cx| {
            bongos_minibuffer::minibuffer_for_window(window.window_handle(), cx)
                .expect("the window has a strip")
                .read(cx)
                .messages()
                .into_iter()
                .map(|line| line.text.to_string())
                .collect()
        })
        .unwrap()
}

/// Makes `a.txt` dirty in `workspace`.
async fn dirty_file(
    window: WindowHandle<MultiWorkspace>,
    workspace: &Entity<Workspace>,
    project: &Entity<Project>,
    cx: &mut TestAppContext,
) {
    let worktree_id = project.update(cx, |project, cx| {
        project.worktrees(cx).next().unwrap().read(cx).id()
    });
    let editor = window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.open_path(
                    (worktree_id, util::rel_path::rel_path("a.txt")),
                    None,
                    true,
                    window,
                    cx,
                )
            })
        })
        .unwrap()
        .await
        .unwrap()
        .downcast::<Editor>()
        .unwrap();
    window
        .update(cx, |_, window, cx| {
            editor.update(cx, |editor, cx| editor.insert("dirty", window, cx))
        })
        .unwrap();
    cx.run_until_parked();
}

#[gpui::test]
async fn quit_echoes_one_line_naming_scratch_buffers_over_the_threshold(cx: &mut TestAppContext) {
    let app_state = setup(cx);
    let (window, workspace, _) = open_window(&app_state, cx).await;
    scratch(window, &workspace, "*scratch*", 300, cx);
    scratch(window, &workspace, "*sql*", 10, cx);

    cx.dispatch_action(*window, Quit);
    cx.run_until_parked();

    assert!(!cx.has_pending_prompt(), "scratch buffers never prompt");
    assert_eq!(echoed(window, cx), [NOTICE]);
    assert!(
        take_logged_notices().is_empty(),
        "the echo is not logged; the quit hook logs"
    );
}

#[gpui::test]
async fn quit_echoes_nothing_under_the_threshold(cx: &mut TestAppContext) {
    let app_state = setup(cx);
    let (window, workspace, _) = open_window(&app_state, cx).await;
    scratch(window, &workspace, "*scratch*", 200, cx);
    scratch(window, &workspace, "*sql*", 10, cx);

    cx.dispatch_action(*window, Quit);
    cx.run_until_parked();

    assert!(!cx.has_pending_prompt());
    assert!(echoed(window, cx).is_empty());
}

#[gpui::test]
async fn quit_with_a_dirty_file_still_prompts(cx: &mut TestAppContext) {
    let app_state = setup(cx);
    let (window, workspace, project) = open_window(&app_state, cx).await;
    scratch(window, &workspace, "*scratch*", 300, cx);
    dirty_file(window, &workspace, &project, cx).await;

    cx.dispatch_action(*window, Quit);
    cx.run_until_parked();

    assert!(cx.has_pending_prompt(), "the dirty file asks to be saved");
    assert_eq!(echoed(window, cx), [NOTICE]);
}

#[gpui::test]
async fn a_quit_cancelled_at_the_save_prompt_logs_nothing(cx: &mut TestAppContext) {
    let app_state = setup(cx);
    let (window, workspace, project) = open_window(&app_state, cx).await;
    scratch(window, &workspace, "*scratch*", 300, cx);
    dirty_file(window, &workspace, &project, cx).await;

    cx.dispatch_action(*window, Quit);
    cx.run_until_parked();
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();

    assert_eq!(cx.windows().len(), 1, "the app stays open");
    assert!(take_logged_notices().is_empty());
    let names = cx.read(|cx| {
        ScratchBuffers::global(cx)
            .unwrap()
            .read(cx)
            .names()
            .map(str::to_string)
            .collect::<Vec<_>>()
    });
    assert_eq!(names, ["*scratch*"], "the scratch buffer is kept");
}

/// Every editor in the panes of the window's active workspace, as (title, text), sorted.
fn tabs(window: WindowHandle<MultiWorkspace>, cx: &mut TestAppContext) -> Vec<(String, String)> {
    let mut tabs = window
        .read_with(cx, |multi_workspace, cx| {
            multi_workspace
                .workspace()
                .read(cx)
                .panes()
                .iter()
                .flat_map(|pane| pane.read(cx).items_of_type::<Editor>().collect::<Vec<_>>())
                .map(|editor| {
                    let editor = editor.read(cx);
                    (
                        editor.buffer().read(cx).title(cx).to_string(),
                        editor.text(cx),
                    )
                })
                .collect::<Vec<_>>()
        })
        .unwrap();
    tabs.sort();
    tabs
}

/// Opens `/dir` as a session workspace with two scratch tabs full of text and quits.
async fn quit_with_two_scratch_tabs(
    app_state: &Arc<AppState>,
    cx: &mut TestAppContext,
) -> WindowHandle<MultiWorkspace> {
    app_state
        .fs
        .as_fake()
        .insert_tree(path!("/dir"), json!({}))
        .await;
    let workspace::OpenResult { window, .. } = cx
        .update(|cx| {
            Workspace::new_local(
                vec![path!("/dir").into()],
                app_state.clone(),
                None,
                None,
                None,
                OpenMode::Activate,
                cx,
            )
        })
        .await
        .expect("the workspace opens");
    window
        .update(cx, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    for name in ["*scratch*", "*notes*"] {
        let editor = scratch(window, &workspace, name, 0, cx);
        window
            .update(cx, |_, window, cx| {
                editor.update(cx, |editor, cx| {
                    editor.insert(&"secret scratch text ".repeat(20), window, cx)
                })
            })
            .unwrap();
    }
    cx.run_until_parked();
    assert_eq!(
        tabs(window, cx)
            .into_iter()
            .map(|(title, _)| title)
            .collect::<Vec<_>>(),
        ["*notes*", "*scratch*"]
    );
    // Let the throttled item serialization run, as time passing does in the app.
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();

    cx.dispatch_action(*window, Quit);
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    window
}

#[gpui::test]
async fn a_restart_restores_two_scratch_tabs_empty(cx: &mut TestAppContext) {
    let app_state = setup(cx);
    let session_id = cx.read(|cx| app_state.session.read(cx).id().to_owned());
    let window = quit_with_two_scratch_tabs(&app_state, cx).await;

    window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        app_state.session.update(cx, |app_session, _| {
            app_session.replace_session_for_test(Session::test_with_old_session(session_id));
        });
    });
    let mut async_cx = cx.to_async();
    crate::restore_or_create_workspace(app_state.clone(), &mut async_cx)
        .await
        .expect("the workspaces restore");
    cx.run_until_parked();

    let windows: Vec<WindowHandle<MultiWorkspace>> = cx.read(|cx| {
        cx.windows()
            .into_iter()
            .filter_map(|window| window.downcast::<MultiWorkspace>())
            .collect()
    });
    assert_eq!(windows.len(), 1);
    let restored_root = windows[0]
        .read_with(cx, |multi_workspace, cx| {
            multi_workspace.workspace().read(cx).root_paths(cx)
        })
        .unwrap();
    assert!(
        restored_root
            .iter()
            .any(|path| path.as_ref() == Path::new(path!("/dir")))
    );
    assert_eq!(
        tabs(windows[0], cx),
        [
            ("*scratch*".to_string(), String::new()),
            ("*scratch-2*".to_string(), String::new()),
        ]
    );
    let names = cx.read(|cx| {
        let mut names = ScratchBuffers::global(cx)
            .unwrap()
            .read(cx)
            .names()
            .map(str::to_string)
            .collect::<Vec<_>>();
        names.sort();
        names
    });
    assert_eq!(names, ["*scratch*", "*scratch-2*"]);
}

#[gpui::test]
async fn the_session_database_holds_no_scratch_text(cx: &mut TestAppContext) {
    let app_state = setup(cx);
    quit_with_two_scratch_tabs(&app_state, cx).await;

    let contents = cx.read(|cx| {
        WorkspaceDb::global(cx)
            .select::<Option<String>>("SELECT contents FROM editors")
            .expect("the query prepares")()
        .expect("the query runs")
    });
    assert_eq!(
        contents
            .iter()
            .filter(|text| text.as_deref() == Some(""))
            .count(),
        2,
        "both scratch tabs are saved, empty: {contents:?}"
    );
    assert!(
        contents
            .iter()
            .flatten()
            .all(|text| !text.contains("secret")),
        "{contents:?}"
    );
}
