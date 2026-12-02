use crate::{
    Editor, UntitledOrigin, clear_untitled_hook,
    editor_tests::init_test,
    persistence::{EditorDb, SerializedEditor},
    set_untitled_hook,
};
use gpui::{
    BorrowAppContext as _, Entity, EntityId, TestAppContext, VisualContext as _, VisualTestContext,
};
use language::Buffer;
use project::{FakeFs, Project};
use serde_json::json;
use settings::SettingsStore;
use std::{cell::RefCell, path::PathBuf, rc::Rc};
use util::path;
use workspace::{
    AppState, CloseActiveItem, CloseIntent, ItemId, MultiWorkspace, SplitDirection, Workspace,
    WorkspaceDb, WorkspaceId,
    item::{Item as _, SerializableItem as _},
};

type HookCalls = Rc<RefCell<Vec<(EntityId, UntitledOrigin)>>>;

/// Opens a window holding a workspace on a project with no worktrees.
async fn untitled_workspace(
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, &mut VisualTestContext) {
    init_test(cx, |_| {});
    let fs = FakeFs::new(cx.executor());
    let project = Project::test(fs, None, cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = multi_workspace.read_with(cx, |mw, _| mw.workspace().clone());
    (workspace, cx)
}

/// Records every call of the untitled hook.
fn record_hook_calls(cx: &mut VisualTestContext) -> HookCalls {
    let calls = HookCalls::default();
    cx.update(|_, cx| {
        let calls = calls.clone();
        set_untitled_hook(cx, move |editor, origin, _, _| {
            calls.borrow_mut().push((editor.entity_id(), origin));
        });
    });
    calls
}

fn active_editor(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<Editor> {
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_item(cx)
            .and_then(|item| item.downcast::<Editor>())
            .expect("an editor is active")
    })
}

fn buffer_of(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> Entity<Buffer> {
    editor.read_with(cx, |editor, cx| {
        editor
            .buffer()
            .read(cx)
            .as_singleton()
            .expect("a singleton")
    })
}

/// Opens an untitled editor with `workspace::NewFile`, types into it and marks
/// its buffer discardable.
fn new_discardable_editor(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> Entity<Editor> {
    cx.dispatch_action(workspace::NewFile);
    cx.run_until_parked();
    let editor = active_editor(workspace, cx);
    editor.update_in(cx, |editor, window, cx| {
        editor.insert("scratch text", window, cx)
    });
    let buffer = buffer_of(&editor, cx);
    assert!(buffer.read_with(cx, |buffer, _| buffer.is_dirty()));
    buffer.update(cx, |buffer, cx| buffer.set_discardable(true, cx));
    assert!(!editor.read_with(cx, |editor, cx| editor.is_dirty(cx)));
    editor
}

#[gpui::test]
async fn test_closing_untitled_discardable_editor_does_not_prompt(cx: &mut TestAppContext) {
    let (workspace, cx) = untitled_workspace(cx).await;
    new_discardable_editor(&workspace, cx);

    let pane = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
    let close = pane.update_in(cx, |pane, window, cx| {
        pane.close_active_item(&CloseActiveItem::default(), window, cx)
    });
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt(), "no save prompt is shown");
    close.await.unwrap();
    assert_eq!(pane.read_with(cx, |pane, _| pane.items_len()), 0);
}

#[gpui::test]
async fn test_quitting_with_untitled_discardable_editor_does_not_prompt(cx: &mut TestAppContext) {
    let (workspace, cx) = untitled_workspace(cx).await;
    let editor = new_discardable_editor(&workspace, cx);

    let quit = workspace.update_in(cx, |workspace, window, cx| {
        workspace.prepare_to_close(CloseIntent::Quit, window, cx)
    });
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt(), "no save prompt is shown");
    assert!(quit.await.unwrap());

    // The same editor prompts once its buffer is ordinary again.
    buffer_of(&editor, cx).update(cx, |buffer, cx| buffer.set_discardable(false, cx));
    let quit = workspace.update_in(cx, |workspace, window, cx| {
        workspace.prepare_to_close(CloseIntent::Quit, window, cx)
    });
    cx.run_until_parked();
    assert!(cx.has_pending_prompt(), "an ordinary dirty buffer prompts");
    cx.simulate_prompt_answer("Don't Save");
    cx.run_until_parked();
    assert!(quit.await.unwrap());
}

#[gpui::test]
async fn test_saving_untitled_discardable_editor_prompts_for_path(cx: &mut TestAppContext) {
    let (workspace, cx) = untitled_workspace(cx).await;
    new_discardable_editor(&workspace, cx);

    cx.dispatch_action(workspace::Save { save_intent: None });
    cx.run_until_parked();
    assert!(cx.did_prompt_for_new_path(), "saving asks for a path");
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
}

#[gpui::test]
async fn test_serializing_untitled_discardable_editor_stores_no_text(cx: &mut TestAppContext) {
    init_test(cx, |_| {});
    let fs = FakeFs::new(cx.executor());
    let project = Project::test(fs, None, cx).await;
    let workspace_db = cx.update(|cx| WorkspaceDb::global(cx));
    let workspace_id = workspace_db.next_id().await.unwrap();
    let (workspace, cx) = cx.add_window_view(|window, cx| {
        let app_state = AppState::test(cx);
        Workspace::new(Some(workspace_id), project.clone(), app_state, window, cx)
    });

    let mut editors = Vec::new();
    for discardable in [true, false] {
        let buffer = project
            .update(cx, |project, cx| project.create_buffer(None, true, cx))
            .await
            .unwrap();
        buffer.update(cx, |buffer, cx| {
            buffer.set_text("secret text", cx);
            buffer.set_discardable(discardable, cx);
        });
        let editor = cx.new_window_entity(|window, cx| {
            Editor::for_buffer(buffer, Some(project.clone()), window, cx)
        });
        editors.push((discardable, editor));
    }

    let editor_db = cx.update(|_, cx| EditorDb::global(cx));
    for (discardable, editor) in editors {
        let item_id = editor.entity_id().as_u64() as ItemId;
        workspace
            .update_in(cx, |workspace, window, cx| {
                editor.update(cx, |editor, cx| {
                    editor.serialize(workspace, item_id, false, window, cx)
                })
            })
            .expect("the editor serializes")
            .await
            .unwrap();
        let serialized = editor_db
            .get_serialized_editor(item_id, workspace_id)
            .unwrap()
            .expect("a stored editor");
        assert_eq!(serialized.abs_path, None);
        if discardable {
            assert_eq!(serialized.contents.as_deref(), Some(""));
            assert_eq!(serialized.language, None);
        } else {
            assert_eq!(serialized.contents.as_deref(), Some("secret text"));
        }
    }
}

#[gpui::test]
async fn test_untitled_hook_sees_new_for_new_file_actions(cx: &mut TestAppContext) {
    let (workspace, cx) = untitled_workspace(cx).await;
    let calls = record_hook_calls(cx);

    cx.dispatch_action(workspace::NewFile);
    cx.run_until_parked();
    let first = active_editor(&workspace, cx);
    assert_eq!(
        *calls.borrow(),
        vec![(first.entity_id(), UntitledOrigin::New)]
    );

    cx.dispatch_action(workspace::NewFileSplit(SplitDirection::Right));
    cx.run_until_parked();
    let second = active_editor(&workspace, cx);
    assert_ne!(first, second);
    assert_eq!(
        workspace.read_with(cx, |workspace, _| workspace.panes().len()),
        2
    );
    assert_eq!(
        *calls.borrow(),
        vec![
            (first.entity_id(), UntitledOrigin::New),
            (second.entity_id(), UntitledOrigin::New),
        ]
    );

    cx.update(|_, cx| clear_untitled_hook(cx));
}

#[gpui::test]
async fn test_untitled_hook_sees_restored_fileless_editors(cx: &mut TestAppContext) {
    init_test(cx, |_| {});
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/root"), json!({ "inside.txt": "inside" }))
        .await;
    fs.insert_tree(path!("/outside"), json!({ "outside.txt": "outside" }))
        .await;
    let project = Project::test(fs, [path!("/root").as_ref()], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = multi_workspace.read_with(cx, |mw, _| mw.workspace().clone());
    let workspace_id = cx
        .update(|_, cx| WorkspaceDb::global(cx))
        .next_id()
        .await
        .unwrap();
    let editor_db = cx.update(|_, cx| EditorDb::global(cx));
    let calls = record_hook_calls(cx);

    let entries = [
        (1, None, Some("unsaved")),
        (2, None, Some("dropped")),
        (3, Some(path!("/root/inside.txt")), None),
        (4, Some(path!("/outside/outside.txt")), None),
    ];
    for (item_id, abs_path, contents) in entries {
        editor_db
            .save_serialized_editor(
                item_id,
                workspace_id,
                SerializedEditor {
                    abs_path: abs_path.map(PathBuf::from),
                    contents: contents.map(str::to_string),
                    language: None,
                    mtime: None,
                },
            )
            .await
            .unwrap();
    }

    let mut restored = Vec::new();
    for (item_id, _, _) in entries {
        // Item 2 restores with `restore_unsaved_buffers` off, so its stored
        // text is dropped and it takes the branch with no contents.
        let restore_unsaved_buffers = item_id != 2;
        cx.update(|_, cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings
                        .session
                        .get_or_insert_default()
                        .restore_unsaved_buffers = Some(restore_unsaved_buffers);
                });
            });
        });
        let editor = deserialize_editor(item_id, workspace_id, &workspace, &project, cx).await;
        cx.run_until_parked();
        restored.push(editor);
    }

    let texts = restored
        .iter()
        .map(|editor| editor.read_with(cx, |editor, cx| editor.text(cx)))
        .collect::<Vec<_>>();
    assert_eq!(texts, ["unsaved", "", "inside", "outside"]);
    assert_eq!(
        *calls.borrow(),
        vec![
            (restored[0].entity_id(), UntitledOrigin::Restored),
            (restored[1].entity_id(), UntitledOrigin::Restored),
        ],
        "only the two fileless editors reach the hook"
    );

    cx.update(|_, cx| clear_untitled_hook(cx));
}

async fn deserialize_editor(
    item_id: ItemId,
    workspace_id: WorkspaceId,
    workspace: &Entity<Workspace>,
    project: &Entity<Project>,
    cx: &mut VisualTestContext,
) -> Entity<Editor> {
    workspace
        .update_in(cx, |workspace, window, cx| {
            Editor::deserialize(
                project.clone(),
                workspace.weak_handle(),
                workspace_id,
                item_id,
                window,
                cx,
            )
        })
        .await
        .unwrap()
}

#[gpui::test]
async fn test_new_file_without_hook_adds_untitled_editor(cx: &mut TestAppContext) {
    let (workspace, cx) = untitled_workspace(cx).await;
    cx.update(|_, cx| clear_untitled_hook(cx));

    cx.dispatch_action(workspace::NewFile);
    cx.run_until_parked();

    let editor = active_editor(&workspace, cx);
    let (panes, items) = workspace.read_with(cx, |workspace, cx| {
        (
            workspace.panes().len(),
            workspace.active_pane().read(cx).items_len(),
        )
    });
    assert_eq!((panes, items), (1, 1));
    editor.read_with(cx, |editor, cx| {
        assert_eq!(editor.text(cx), "");
        assert!(!editor.is_dirty(cx));
        let multibuffer = editor.buffer().read(cx);
        assert_eq!(multibuffer.title(cx), "untitled");
        let buffer = multibuffer.as_singleton().unwrap().read(cx);
        assert!(buffer.file().is_none());
        assert!(!buffer.is_discardable());
    });
}

#[gpui::test]
async fn test_untitled_discardable_buffer_with_a_file_is_dirty_and_serialized_with_its_path(
    cx: &mut TestAppContext,
) {
    init_test(cx, |_| {});
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/root"), json!({ "a.txt": "on disk" }))
        .await;
    let project = Project::test(fs, [path!("/root").as_ref()], cx).await;
    let workspace_db = cx.update(|cx| WorkspaceDb::global(cx));
    let workspace_id = workspace_db.next_id().await.unwrap();
    let (workspace, cx) = cx.add_window_view(|window, cx| {
        let app_state = AppState::test(cx);
        Workspace::new(Some(workspace_id), project.clone(), app_state, window, cx)
    });

    // A buffer that has a file, as an untitled buffer does after Save As.
    let buffer = project
        .update(cx, |project, cx| {
            let path = project.find_project_path(path!("/root/a.txt"), cx).unwrap();
            project.open_buffer(path, cx)
        })
        .await
        .unwrap();
    buffer.update(cx, |buffer, cx| {
        buffer.set_discardable(true, cx);
        buffer.set_text("edited", cx);
    });
    assert!(buffer.read_with(cx, |buffer, _| buffer.is_dirty()));
    assert!(!buffer.read_with(cx, |buffer, _| buffer.is_discardable()));

    let editor = cx.new_window_entity(|window, cx| {
        Editor::for_buffer(buffer, Some(project.clone()), window, cx)
    });
    let item_id = editor.entity_id().as_u64() as ItemId;
    workspace
        .update_in(cx, |workspace, window, cx| {
            editor.update(cx, |editor, cx| {
                editor.serialize(workspace, item_id, false, window, cx)
            })
        })
        .expect("the editor serializes")
        .await
        .unwrap();
    let serialized = cx
        .update(|_, cx| EditorDb::global(cx))
        .get_serialized_editor(item_id, workspace_id)
        .unwrap()
        .expect("a stored editor");
    assert_eq!(
        serialized.abs_path,
        Some(PathBuf::from(path!("/root/a.txt")))
    );
}
