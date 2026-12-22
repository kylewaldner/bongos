//! Tests of the scratch registry: creating, revealing, closing, killing and releasing scratch
//! buffers, and the untitled hook.

use std::sync::Arc;

use editor::{Editor, actions::MoveToBeginning};
use gpui::{
    BorrowAppContext as _, Entity, Focusable as _, TestAppContext, VisualContext as _,
    VisualTestContext, WindowHandle,
};
use language::Buffer;
use project::Project;
use serde_json::json;
use settings::SettingsStore;
use workspace::{
    AppState, MultiWorkspace, Pane, SaveIntent, SplitDirection, Workspace, WorkspaceDb,
    item::SerializableItem as _,
};

use super::{Origin, ScratchAddon, ScratchBuffers};

fn init(cx: &mut TestAppContext) -> Arc<AppState> {
    cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        crate::init(cx);
        app_state
    })
}

fn set_enabled(cx: &mut TestAppContext, enabled: bool) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.scratch_buffers.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
}

/// Turns the buffer list off, so closing a tab closes the buffer as it always did.
fn set_buffers_off(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.buffers.get_or_insert_default().enabled = Some(false);
            });
        });
    });
}

/// Opens a window on a new project with no worktrees.
async fn open_window(
    app_state: &Arc<AppState>,
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, VisualTestContext) {
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window holds a workspace");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        window.focus(&workspace.active_pane().read(cx).focus_handle(cx), cx);
    });
    cx.run_until_parked();
    (workspace, cx)
}

fn names(cx: &mut VisualTestContext) -> Vec<String> {
    cx.update(|_, cx| {
        ScratchBuffers::global(cx)
            .expect("the registry is installed")
            .read(cx)
            .names()
            .map(str::to_string)
            .collect()
    })
}

fn held_editor(name: &str, cx: &mut VisualTestContext) -> Option<Entity<Editor>> {
    cx.update(|_, cx| {
        let registry = ScratchBuffers::global(cx)?;
        registry
            .read(cx)
            .get(name)
            .map(|entry| entry.editor.clone())
    })
}

fn create(workspace: &Entity<Workspace>, name: &str, cx: &mut VisualTestContext) -> Entity<Editor> {
    let editor = workspace.update_in(cx, |workspace, window, cx| {
        ScratchBuffers::create(workspace, name, Origin::User, window, cx)
            .expect("a local project creates")
    });
    cx.run_until_parked();
    editor
}

fn active_pane(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<Pane> {
    workspace.read_with(cx, |workspace, _| workspace.active_pane().clone())
}

fn reveal(
    workspace: &Entity<Workspace>,
    pane: &Entity<Pane>,
    name: &str,
    cx: &mut VisualTestContext,
) -> Entity<Editor> {
    let editor = workspace.update_in(cx, |workspace, window, cx| {
        ScratchBuffers::reveal(name, workspace, pane, window, cx).expect("the name is live")
    });
    cx.run_until_parked();
    editor
}

async fn close(pane: &Entity<Pane>, editor: &Entity<Editor>, cx: &mut VisualTestContext) {
    let id = editor.entity_id();
    let task = pane.update_in(cx, |pane, window, cx| {
        pane.close_item_by_id(id, SaveIntent::Skip, window, cx)
    });
    cx.run_until_parked();
    task.await.expect("the editor closes");
    cx.run_until_parked();
}

fn holds(pane: &Entity<Pane>, editor: &Entity<Editor>, cx: &mut VisualTestContext) -> bool {
    pane.read_with(cx, |pane, _| {
        pane.items()
            .any(|item| item.item_id() == editor.entity_id())
    })
}

fn editors_of_buffer(
    workspace: &Entity<Workspace>,
    buffer: &Entity<Buffer>,
    cx: &mut VisualTestContext,
) -> usize {
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .panes()
            .iter()
            .flat_map(|pane| pane.read(cx).items_of_type::<Editor>().collect::<Vec<_>>())
            .filter(|editor| buffer_of(editor, cx) == *buffer)
            .count()
    })
}

fn buffer_of(editor: &Entity<Editor>, cx: &gpui::App) -> Entity<Buffer> {
    editor
        .read(cx)
        .buffer()
        .read(cx)
        .as_singleton()
        .expect("a singleton")
}

fn title(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> String {
    editor.read_with(cx, |editor, cx| {
        editor.buffer().read(cx).title(cx).to_string()
    })
}

fn insert(editor: &Entity<Editor>, text: &str, cx: &mut VisualTestContext) {
    editor.update_in(cx, |editor, window, cx| editor.insert(text, window, cx));
    cx.run_until_parked();
}

fn cursor(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> (u32, u32) {
    editor.update(cx, |editor, cx| {
        let display = editor.display_snapshot(cx);
        let head = editor.selections.newest_display(&display).head();
        (head.row().0, head.column())
    })
}

#[gpui::test]
async fn create_gives_a_discardable_fundamental_editor_titled_by_name(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let (workspace, mut cx) = open_window(&app_state, cx).await;
    assert!(
        names(&mut cx).is_empty(),
        "no entry until something creates one"
    );

    let editor = create(&workspace, "*notes*", &mut cx);
    assert_eq!(names(&mut cx), ["*notes*"]);
    assert_eq!(held_editor("*notes*", &mut cx), Some(editor.clone()));
    assert_eq!(title(&editor, &mut cx), "*notes*");
    cx.update(|_, cx| {
        assert!(editor.read(cx).addon::<ScratchAddon>().is_some());
        let buffer = buffer_of(&editor, cx);
        let buffer = buffer.read(cx);
        assert!(buffer.is_discardable());
        assert!(buffer.is_fundamental());
        assert!(buffer.file().is_none());
        assert_eq!(buffer.text(), "");
    });
    let pane = active_pane(&workspace, &mut cx);
    assert!(!holds(&pane, &editor, &mut cx), "create shows nothing");
}

#[gpui::test]
async fn close_then_reveal_returns_the_same_text_cursor_and_undo_history(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let (workspace, mut cx) = open_window(&app_state, cx).await;
    let held = create(&workspace, "*notes*", &mut cx);
    let pane = active_pane(&workspace, &mut cx);
    let shown = reveal(&workspace, &pane, "*notes*", &mut cx);
    assert_eq!(shown, held, "the held editor goes in when no pane holds it");

    insert(&shown, "hello", &mut cx);
    shown.update_in(&mut cx, |editor, window, cx| {
        editor.move_to_beginning(&MoveToBeginning, window, cx)
    });
    let before = cursor(&shown, &mut cx);
    close(&pane, &shown, &mut cx).await;
    assert!(!holds(&pane, &shown, &mut cx));
    assert_eq!(
        names(&mut cx),
        ["*notes*"],
        "a non-empty buffer stays hidden"
    );

    let again = reveal(&workspace, &pane, "*notes*", &mut cx);
    assert_eq!(again, held);
    assert!(holds(&pane, &again, &mut cx));
    assert_eq!(again.read_with(&cx, |editor, cx| editor.text(cx)), "hello");
    assert_eq!(cursor(&again, &mut cx), before);
    again.update_in(&mut cx, |editor, window, cx| {
        editor.undo(&editor::actions::Undo, window, cx)
    });
    assert_eq!(again.read_with(&cx, |editor, cx| editor.text(cx)), "");
}

#[gpui::test]
async fn revealing_in_a_second_window_adds_a_new_editor_of_the_same_buffer(
    cx: &mut TestAppContext,
) {
    let app_state = init(cx);
    let (first, mut first_cx) = open_window(&app_state, cx).await;
    let (second, mut second_cx) = open_window(&app_state, cx).await;
    let held = create(&first, "*notes*", &mut first_cx);
    let first_pane = active_pane(&first, &mut first_cx);
    assert_eq!(reveal(&first, &first_pane, "*notes*", &mut first_cx), held);

    let second_pane = active_pane(&second, &mut second_cx);
    let other = reveal(&second, &second_pane, "*notes*", &mut second_cx);
    assert_ne!(other, held, "the held editor never leaves its window");
    assert!(holds(&first_pane, &held, &mut first_cx));
    assert!(!holds(&second_pane, &held, &mut second_cx));
    assert!(holds(&second_pane, &other, &mut second_cx));
    let buffer = cx.update(|cx| buffer_of(&held, cx));
    assert_eq!(
        cx.update(|cx| buffer_of(&other, cx)),
        buffer,
        "one shared buffer"
    );
    assert_eq!(title(&other, &mut second_cx), "*notes*");
    assert!(other.read_with(&second_cx, |editor, _| {
        editor.addon::<ScratchAddon>().is_some()
    }));

    insert(&held, "from one", &mut first_cx);
    assert_eq!(other.read_with(&second_cx, |e, cx| e.text(cx)), "from one");
    insert(&other, " and two", &mut second_cx);
    assert_eq!(
        held.read_with(&first_cx, |e, cx| e.text(cx)),
        "from one and two"
    );

    // Revealing again in the second window activates the editor already there.
    assert_eq!(
        reveal(&second, &second_pane, "*notes*", &mut second_cx),
        other
    );
    assert_eq!(names(&mut first_cx), ["*notes*"]);
}

#[gpui::test]
async fn an_empty_buffer_closed_in_its_last_pane_is_dropped(cx: &mut TestAppContext) {
    let app_state = init(cx);
    set_buffers_off(cx);
    let (workspace, mut cx) = open_window(&app_state, cx).await;
    create(&workspace, "*notes*", &mut cx);
    let pane = active_pane(&workspace, &mut cx);
    let shown = reveal(&workspace, &pane, "*notes*", &mut cx);
    close(&pane, &shown, &mut cx).await;
    assert!(names(&mut cx).is_empty(), "the name is free");
    assert_eq!(held_editor("*notes*", &mut cx), None);

    // The name can be taken again.
    create(&workspace, "*notes*", &mut cx);
    assert_eq!(names(&mut cx), ["*notes*"]);
}

#[gpui::test]
async fn kill_closes_the_buffer_in_two_workspaces_and_frees_the_name(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let (first, mut first_cx) = open_window(&app_state, cx).await;
    let (second, mut second_cx) = open_window(&app_state, cx).await;
    let held = create(&first, "*notes*", &mut first_cx);
    let first_pane = active_pane(&first, &mut first_cx);
    reveal(&first, &first_pane, "*notes*", &mut first_cx);
    let second_pane = active_pane(&second, &mut second_cx);
    reveal(&second, &second_pane, "*notes*", &mut second_cx);
    insert(&held, "unsaved", &mut first_cx);
    let buffer = cx.update(|cx| buffer_of(&held, cx));
    drop(held);

    assert!(cx.update(|cx| ScratchBuffers::kill("*notes*", cx)));
    first_cx.run_until_parked();
    second_cx.run_until_parked();
    assert!(!first_cx.has_pending_prompt());
    assert!(!second_cx.has_pending_prompt());
    assert_eq!(editors_of_buffer(&first, &buffer, &mut first_cx), 0);
    assert_eq!(editors_of_buffer(&second, &buffer, &mut second_cx), 0);
    assert!(names(&mut first_cx).is_empty());
    assert!(!cx.update(|cx| ScratchBuffers::kill("*notes*", cx)));
}

#[gpui::test]
async fn on_killed_drops_a_non_empty_entry(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let (workspace, mut cx) = open_window(&app_state, cx).await;
    let held = create(&workspace, "*notes*", &mut cx);
    insert(&held, "kept text", &mut cx);
    let buffer = cx.update(|_, cx| buffer_of(&held, cx));
    cx.update(|_, cx| ScratchBuffers::on_killed(&buffer, cx));
    assert!(names(&mut cx).is_empty());
}

#[gpui::test]
async fn a_buffer_shown_in_two_panes_is_kept_until_both_close(cx: &mut TestAppContext) {
    let app_state = init(cx);
    set_buffers_off(cx);
    let (workspace, mut cx) = open_window(&app_state, cx).await;
    let held = create(&workspace, "*notes*", &mut cx);
    let left = active_pane(&workspace, &mut cx);
    assert_eq!(reveal(&workspace, &left, "*notes*", &mut cx), held);
    let right = workspace.update_in(&mut cx, |workspace, window, cx| {
        workspace.split_pane(left.clone(), SplitDirection::Right, window, cx)
    });
    cx.run_until_parked();
    let clone = reveal(&workspace, &right, "*notes*", &mut cx);
    assert_ne!(
        clone, held,
        "the same window gets a clone while the held editor is shown"
    );
    assert_eq!(
        cx.update(|_, cx| buffer_of(&clone, cx)),
        cx.update(|_, cx| buffer_of(&held, cx))
    );
    assert_eq!(title(&clone, &mut cx), "*notes*");
    assert!(clone.read_with(&cx, |editor, _| editor.addon::<ScratchAddon>().is_some()));

    close(&left, &held, &mut cx).await;
    assert_eq!(names(&mut cx), ["*notes*"], "the right pane still shows it");
    close(&right, &clone, &mut cx).await;
    assert!(names(&mut cx).is_empty());
}

#[gpui::test]
async fn new_file_actions_take_numbered_scratch_names(cx: &mut TestAppContext) {
    let app_state = init(cx);
    set_enabled(cx, true);
    let (workspace, mut cx) = open_window(&app_state, cx).await;

    cx.dispatch_action(workspace::NewFile);
    cx.run_until_parked();
    let first = active_editor(&workspace, &mut cx);
    assert_eq!(names(&mut cx), ["*scratch-2*"]);
    assert_eq!(held_editor("*scratch-2*", &mut cx), Some(first.clone()));
    assert_eq!(title(&first, &mut cx), "*scratch-2*");
    cx.update(|_, cx| {
        assert!(first.read(cx).addon::<ScratchAddon>().is_some());
        let buffer = buffer_of(&first, cx);
        assert!(buffer.read(cx).is_discardable());
        assert!(buffer.read(cx).is_fundamental());
    });

    cx.dispatch_action(workspace::NewFileSplit(SplitDirection::Right));
    cx.run_until_parked();
    let second = active_editor(&workspace, &mut cx);
    assert_ne!(first, second);
    assert_eq!(names(&mut cx), ["*scratch-2*", "*scratch-3*"]);
    assert_eq!(title(&second, &mut cx), "*scratch-3*");

    // With the setting off the hook is gone and new files stay ordinary.
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.scratch_buffers.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    cx.dispatch_action(workspace::NewFile);
    cx.run_until_parked();
    let third = active_editor(&workspace, &mut cx);
    assert_eq!(names(&mut cx), ["*scratch-2*", "*scratch-3*"]);
    assert_eq!(title(&third, &mut cx), "untitled");
}

fn active_editor(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<Editor> {
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_item(cx)
            .and_then(|item| item.downcast::<Editor>())
            .expect("an editor is active")
    })
}

#[gpui::test]
async fn a_restored_untitled_editor_becomes_an_empty_default_scratch(cx: &mut TestAppContext) {
    let app_state = init(cx);
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |settings| {
                settings
                    .session
                    .get_or_insert_default()
                    .restore_unsaved_buffers = Some(true);
            });
        });
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let workspace_id = cx
        .update(|cx| WorkspaceDb::global(cx))
        .next_id()
        .await
        .unwrap();
    let (workspace, cx) = cx.add_window_view(|window, cx| {
        Workspace::new(
            Some(workspace_id),
            project.clone(),
            app_state.clone(),
            window,
            cx,
        )
    });

    // An untitled editor with text, saved with the session while scratch buffers are off.
    let buffer = project
        .update(cx, |project, cx| project.create_buffer(None, true, cx))
        .await
        .unwrap();
    buffer.update(cx, |buffer, cx| buffer.set_text("old notes", cx));
    let saved = cx.new_window_entity(|window, cx| {
        Editor::for_buffer(buffer, Some(project.clone()), window, cx)
    });
    let item_id = saved.entity_id().as_u64() as workspace::ItemId;
    workspace
        .update_in(cx, |workspace, window, cx| {
            saved.update(cx, |editor, cx| {
                editor.serialize(workspace, item_id, false, window, cx)
            })
        })
        .expect("the editor serializes")
        .await
        .unwrap();

    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.scratch_buffers.get_or_insert_default().enabled = Some(true);
            });
        });
    });
    let restored = workspace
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
        .unwrap();
    cx.run_until_parked();

    assert_eq!(names(cx), ["*scratch*"]);
    assert_eq!(held_editor("*scratch*", cx), Some(restored.clone()));
    assert_eq!(restored.read_with(cx, |editor, cx| editor.text(cx)), "");
    assert_eq!(title(&restored, cx), "*scratch*");
    cx.update(|_, cx| {
        let buffer = buffer_of(&restored, cx);
        assert!(buffer.read(cx).is_discardable());
        assert!(
            buffer.read(cx).peek_undo_stack().is_none(),
            "undo cannot bring the old text back"
        );
    });
}

#[gpui::test]
async fn a_buffer_that_gains_a_file_is_released(cx: &mut TestAppContext) {
    let app_state = init(cx);
    app_state
        .fs
        .as_fake()
        .insert_tree("/root", json!({ "a.txt": "a" }))
        .await;
    let project = Project::test(app_state.fs.clone(), ["/root".as_ref()], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window holds a workspace");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();

    let held = create(&workspace, "*notes*", &mut cx);
    insert(&held, "keep me", &mut cx);
    let buffer = cx.update(|_, cx| buffer_of(&held, cx));
    let path = cx
        .update(|_, cx| project.read(cx).find_project_path("/root/notes.txt", cx))
        .expect("a path in the worktree");
    project
        .update(&mut cx, |project, cx| {
            project.save_buffer_as(buffer.clone(), path, cx)
        })
        .await
        .expect("save as succeeds");
    cx.run_until_parked();

    assert!(buffer.read_with(&cx, |buffer, _| buffer.file().is_some()));
    assert!(names(&mut cx).is_empty(), "the entry is released");
    assert!(!buffer.read_with(&cx, |buffer, _| buffer.is_discardable()));
}

#[gpui::test]
async fn closing_a_window_drops_its_non_empty_scratch_and_frees_the_project(
    cx: &mut TestAppContext,
) {
    let app_state = init(cx);
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let weak_project = project.downgrade();
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window holds a workspace");
    let mut window_cx = VisualTestContext::from_window(window.into(), cx);
    let held = create(&workspace, "*notes*", &mut window_cx);
    insert(&held, "unsaved", &mut window_cx);
    assert_eq!(names(&mut window_cx), ["*notes*"]);

    // The entry's held editor holds the project, so the entry has to go with the window.
    drop(held);
    drop(workspace);
    drop(project);
    window
        .update(cx, |_, window, _| window.remove_window())
        .expect("the window is open");
    cx.run_until_parked();
    drop(window_cx);

    assert!(cx.update(|cx| {
        ScratchBuffers::global(cx)
            .expect("the registry is installed")
            .read(cx)
            .names()
            .next()
            .is_none()
    }));
    assert!(
        weak_project.upgrade().is_none(),
        "no entry keeps the project alive"
    );
}

#[gpui::test]
async fn closing_the_creating_window_keeps_a_scratch_another_window_shows(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let first = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window holds a workspace");
    let mut first_cx = VisualTestContext::from_window(window.into(), cx);
    let (second, mut second_cx) = open_window(&app_state, cx).await;

    let held = create(&first, "*notes*", &mut first_cx);
    let weak_held = held.downgrade();
    let second_pane = active_pane(&second, &mut second_cx);
    let other = reveal(&second, &second_pane, "*notes*", &mut second_cx);
    assert_ne!(other, held);
    let buffer = cx.update(|cx| buffer_of(&held, cx));

    drop(held);
    drop(first);
    drop(project);
    window
        .update(cx, |_, window, _| window.remove_window())
        .expect("the window is open");
    cx.run_until_parked();
    drop(first_cx);
    second_cx.run_until_parked();

    assert_eq!(
        names(&mut second_cx),
        ["*notes*"],
        "the second window shows it"
    );
    assert_eq!(
        held_editor("*notes*", &mut second_cx),
        Some(other.clone()),
        "the entry is re-homed on the second window's editor"
    );
    assert!(
        weak_held.upgrade().is_none(),
        "the editor bound to the closed window is freed"
    );
    insert(&other, "still here", &mut second_cx);
    assert_eq!(
        buffer.read_with(&second_cx, |buffer, _| buffer.text()),
        "still here"
    );

    assert!(cx.update(|cx| ScratchBuffers::kill("*notes*", cx)));
    second_cx.run_until_parked();
    assert!(!second_cx.has_pending_prompt());
    assert!(!holds(&second_pane, &other, &mut second_cx));
    assert_eq!(editors_of_buffer(&second, &buffer, &mut second_cx), 0);
    assert!(names(&mut second_cx).is_empty(), "the name is free");
}
