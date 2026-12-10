//! Waited buffers across real windows: finishing, aborting and closing them, two clients on one
//! buffer, the key context in every window, and the actions outside a waited buffer. The open
//! request's side (directories, a client that went away) is tested with the open listener.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use bongos_server_model::WaitOutcome;
use editor::Editor;
use futures::channel::oneshot;
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Focusable as _, TestAppContext,
    VisualTestContext,
};
use language::Buffer;
use serde_json::json;
use settings::SettingsStore;
use util::path;
use workspace::{AppState, MinibufferRouting, OpenMode, OpenResult, SaveIntent, Workspace};

use crate::{Abort, BUSY, Finish, NOT_WAITED, WAIT_BUFFER_CONTEXT, WaitRegistry};

type Echoes = Rc<RefCell<Vec<String>>>;

async fn init_test(cx: &mut TestAppContext) -> (Arc<AppState>, Echoes) {
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        cx.set_global(db::AppDatabase::test_new());
        theme_settings::init(theme::LoadThemes::JustBase, cx);
    });
    let app_state = cx.update(AppState::test);
    cx.update(|cx| {
        editor::init(cx);
        crate::init(cx);
    });
    let echoes = Echoes::default();
    let log = echoes.clone();
    cx.update(|cx| {
        cx.default_global::<MinibufferRouting>()
            .set_message_hook(Some(Rc::new(move |_, _, text, _| {
                log.borrow_mut().push(text.to_string());
                true
            })));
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
    (app_state, echoes)
}

async fn open_window(app_state: &Arc<AppState>, cx: &mut TestAppContext) -> OpenResult {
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

/// Opens `name` under `/root` in an editor tab of the window, focused, and returns its buffer. The
/// editor is only held by its pane.
async fn open_editor(result: &OpenResult, name: &str, cx: &mut TestAppContext) -> Entity<Buffer> {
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
    result
        .window
        .update(cx, |_, window, cx| {
            let editor = cx.new(|cx| Editor::for_buffer(tab_buffer, Some(project), window, cx));
            workspace.update(cx, |workspace, cx| {
                workspace.add_item_to_active_pane(Box::new(editor.clone()), None, true, window, cx);
            });
            window.focus(&editor.focus_handle(cx), cx);
        })
        .unwrap();
    cx.run_until_parked();
    buffer
}

fn active_editor(result: &OpenResult, cx: &mut TestAppContext) -> Entity<Editor> {
    result.workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_item_as::<Editor>(cx)
            .expect("an editor is active")
    })
}

fn activate(result: &OpenResult, cx: &mut TestAppContext) {
    result
        .window
        .update(cx, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
}

fn register(
    buffers: &[&Entity<Buffer>],
    cx: &mut TestAppContext,
) -> oneshot::Receiver<WaitOutcome> {
    let buffers = buffers.iter().map(|buffer| (*buffer).clone()).collect();
    let (_, outcome) = cx.update(|cx| WaitRegistry::register(buffers, cx));
    cx.run_until_parked();
    outcome
}

fn edit(buffer: &Entity<Buffer>, cx: &mut TestAppContext) {
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "edited ")], None, cx));
    cx.run_until_parked();
}

fn has_context(result: &OpenResult, editor: &Entity<Editor>, cx: &mut TestAppContext) -> bool {
    let editor = editor.clone();
    result
        .window
        .update(cx, |_, window, cx| {
            editor.update(cx, |editor, cx| {
                editor.key_context(window, cx).contains(WAIT_BUFFER_CONTEXT)
            })
        })
        .unwrap()
}

fn editor_count(result: &OpenResult, cx: &mut TestAppContext) -> usize {
    result.workspace.read_with(cx, |workspace, cx| {
        workspace
            .items(cx)
            .filter(|item| item.act_as::<Editor>(cx).is_some())
            .count()
    })
}

fn registry_is_empty(cx: &mut TestAppContext) -> bool {
    cx.update(|cx| WaitRegistry::waiter_count(cx) == 0 && WaitRegistry::buffer_count(cx) == 0)
}

#[gpui::test]
async fn test_finish_saves_and_exits_zero(cx: &mut TestAppContext) {
    let (app_state, _) = init_test(cx).await;
    let window = open_window(&app_state, cx).await;
    let buffer = open_editor(&window, "a.txt", cx).await;
    let outcome = register(&[&buffer], cx);
    edit(&buffer, cx);

    cx.dispatch_action(window.window.into(), Finish);
    assert_eq!(outcome.await, Ok(WaitOutcome::Completed));
    cx.run_until_parked();

    let text = app_state
        .fs
        .load(path!("/root/a.txt").as_ref())
        .await
        .unwrap();
    assert_eq!(text, "edited alpha\n");
    assert_eq!(editor_count(&window, cx), 0, "the buffer closed");
    assert!(registry_is_empty(cx));
    let session = cx.update(|cx| crate::Session::global(cx).unwrap());
    session.read_with(cx, |session, _| {
        assert!(
            !session.retained_buffers().contains(&buffer),
            "the session let it go"
        );
    });
}

#[gpui::test]
async fn test_abort_dirty_asks_yes_exits_one_no_keeps_waiting(cx: &mut TestAppContext) {
    let (app_state, echoes) = init_test(cx).await;
    let first = open_window(&app_state, cx).await;
    let second = open_window(&app_state, cx).await;
    activate(&first, cx);
    let buffer = open_editor(&first, "a.txt", cx).await;
    activate(&second, cx);
    let _ = open_editor(&second, "a.txt", cx).await;
    activate(&first, cx);
    let mut outcome = register(&[&buffer], cx);
    edit(&buffer, cx);

    // No: the prompt closes and the client keeps waiting.
    cx.dispatch_action(first.window.into(), Abort);
    cx.run_until_parked();
    {
        let mut window = VisualTestContext::from_window(first.window.into(), cx);
        window.simulate_keystrokes("n");
        window.run_until_parked();
    }
    assert_eq!(outcome.try_recv(), Ok(None));
    assert!(buffer.read_with(cx, |buffer, _| buffer.is_dirty()));

    // While the question is open, a finish from the other window loses and says so.
    cx.dispatch_action(first.window.into(), Abort);
    cx.run_until_parked();
    activate(&second, cx);
    cx.dispatch_action(second.window.into(), Finish);
    cx.run_until_parked();
    assert_eq!(echoes.borrow().last().map(String::as_str), Some(BUSY));
    assert_eq!(outcome.try_recv(), Ok(None));

    // Yes: the edit is discarded, the file stays as it was and the client gets 1.
    {
        let mut window = VisualTestContext::from_window(first.window.into(), cx);
        window.simulate_keystrokes("y");
        window.run_until_parked();
    }
    assert_eq!(outcome.await, Ok(WaitOutcome::Aborted));
    cx.run_until_parked();
    let text = app_state
        .fs
        .load(path!("/root/a.txt").as_ref())
        .await
        .unwrap();
    assert_eq!(text, "alpha\n");
    assert!(!buffer.read_with(cx, |buffer, _| buffer.is_dirty()));
    assert_eq!(editor_count(&first, cx), 0);
    assert_eq!(editor_count(&second, cx), 0);
    assert!(registry_is_empty(cx));
}

#[gpui::test]
async fn test_closing_the_last_item_exits_zero(cx: &mut TestAppContext) {
    let (app_state, _) = init_test(cx).await;
    let window = open_window(&app_state, cx).await;
    let buffer = open_editor(&window, "a.txt", cx).await;
    let outcome = register(&[&buffer], cx);

    let workspace = window.workspace.clone();
    let close = window
        .window
        .update(cx, |_, window, cx| {
            let pane = workspace.read(cx).active_pane().clone();
            pane.update(cx, |pane, cx| {
                let id = pane.active_item().expect("a tab is open").item_id();
                pane.close_item_by_id(id, SaveIntent::Skip, window, cx)
            })
        })
        .unwrap();
    close.await.unwrap();

    assert_eq!(outcome.await, Ok(WaitOutcome::Completed));
    cx.run_until_parked();
    assert!(registry_is_empty(cx));
}

#[gpui::test]
async fn test_two_waits_on_one_file_both_release(cx: &mut TestAppContext) {
    let (app_state, _) = init_test(cx).await;
    let window = open_window(&app_state, cx).await;
    let a = open_editor(&window, "a.txt", cx).await;
    let b = open_editor(&window, "b.txt", cx).await;
    let only_a = register(&[&a], cx);
    let a_and_b = register(&[&a, &b], cx);

    // Finishing b first leaves the second client waiting on a.
    cx.dispatch_action(window.window.into(), Finish);
    cx.run_until_parked();
    let mut a_and_b = a_and_b;
    assert_eq!(a_and_b.try_recv(), Ok(None));

    let a_editor = active_editor(&window, cx);
    assert_eq!(
        a_editor.read_with(cx, |editor, cx| editor.buffer().read(cx).as_singleton()),
        Some(a.clone())
    );
    cx.dispatch_action(window.window.into(), Finish);
    assert_eq!(only_a.await, Ok(WaitOutcome::Completed));
    assert_eq!(a_and_b.await, Ok(WaitOutcome::Completed));
    cx.run_until_parked();
    assert!(registry_is_empty(cx));
}

#[gpui::test]
async fn test_wait_buffer_context_in_a_second_window(cx: &mut TestAppContext) {
    let (app_state, _) = init_test(cx).await;
    let first = open_window(&app_state, cx).await;
    let second = open_window(&app_state, cx).await;
    let buffer = open_editor(&first, "a.txt", cx).await;
    let _outcome = register(&[&buffer], cx);

    // An editor of the buffer made after the wait began, in another window.
    activate(&second, cx);
    let shown = open_editor(&second, "a.txt", cx).await;
    assert_eq!(shown, buffer);
    let first_editor = active_editor(&first, cx);
    let second_editor = active_editor(&second, cx);
    assert!(has_context(&first, &first_editor, cx));
    assert!(has_context(&second, &second_editor, cx));

    // An editor of another buffer does not get it.
    let _ = open_editor(&second, "b.txt", cx).await;
    let other = active_editor(&second, cx);
    assert!(!has_context(&second, &other, cx));
}

#[gpui::test]
async fn test_abort_clean_closes_the_tab_of_the_invoking_window(cx: &mut TestAppContext) {
    let (app_state, _) = init_test(cx).await;
    let window = open_window(&app_state, cx).await;
    let buffer = open_editor(&window, "a.txt", cx).await;
    let outcome = register(&[&buffer], cx);

    cx.dispatch_action(window.window.into(), Abort);
    assert_eq!(outcome.await, Ok(WaitOutcome::Aborted));
    cx.run_until_parked();

    assert_eq!(
        editor_count(&window, cx),
        0,
        "the invoking window's tab closed"
    );
    assert!(registry_is_empty(cx));
}

#[gpui::test]
async fn test_outside_a_wait_buffer_both_echo(cx: &mut TestAppContext) {
    let (app_state, echoes) = init_test(cx).await;
    let window = open_window(&app_state, cx).await;
    let buffer = open_editor(&window, "a.txt", cx).await;
    edit(&buffer, cx);

    cx.dispatch_action(window.window.into(), Finish);
    cx.run_until_parked();
    cx.dispatch_action(window.window.into(), Abort);
    cx.run_until_parked();

    assert_eq!(*echoes.borrow(), [NOT_WAITED, NOT_WAITED]);
    assert!(
        buffer.read_with(cx, |buffer, _| buffer.is_dirty()),
        "nothing saved"
    );
    assert_eq!(editor_count(&window, cx), 1, "nothing closed");
}

#[gpui::test]
async fn test_failed_save_on_finish_keeps_waiting_and_echoes(cx: &mut TestAppContext) {
    let (app_state, echoes) = init_test(cx).await;
    let window = open_window(&app_state, cx).await;
    let buffer = open_editor(&window, "a.txt", cx).await;
    let mut outcome = register(&[&buffer], cx);
    edit(&buffer, cx);
    let editor = active_editor(&window, cx);

    // A directory now stands where the file was, so the save cannot write it.
    let file = PathBuf::from(path!("/root/a.txt"));
    app_state
        .fs
        .remove_file(&file, fs::RemoveOptions::default())
        .await
        .unwrap();
    app_state.fs.create_dir(&file).await.unwrap();
    cx.run_until_parked();

    cx.dispatch_action(window.window.into(), Finish);
    cx.run_until_parked();
    {
        let echoes = echoes.borrow();
        let last = echoes.last().expect("the failure is echoed");
        assert!(last.starts_with("Could not save"), "echoed {last:?}");
    }
    assert_eq!(outcome.try_recv(), Ok(None), "the client keeps waiting");
    assert!(buffer.read_with(cx, |buffer, _| buffer.is_dirty()));
    assert!(has_context(&window, &editor, cx), "still a waited buffer");
    assert_eq!(editor_count(&window, cx), 1, "nothing closed");
    assert!(!registry_is_empty(cx));

    // The failed finish let go of the buffer, so another one is not turned away as busy.
    cx.dispatch_action(window.window.into(), Finish);
    cx.run_until_parked();
    let echoes = echoes.borrow();
    assert!(echoes.iter().all(|text| text != BUSY), "echoed {echoes:?}");
    assert_eq!(echoes.len(), 2);
}
