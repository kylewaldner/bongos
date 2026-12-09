use std::path::PathBuf;

use super::*;
use crate::{
    CloseIntent, OpenMode, OpenResult,
    item::{Item, test::TestItem},
    persistence::{WorkspaceDb, model::SerializedPaneGroup},
};
use gpui::{
    AppContext as _, Context, EventEmitter, FocusHandle, Focusable, IntoElement, Render,
    SharedString, TestAppContext, Window, div,
};
use serde_json::json;
use settings::SettingsStore;
use util::path;

async fn init_test(cx: &mut TestAppContext) -> Arc<AppState> {
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        cx.set_global(db::AppDatabase::test_new());
        theme_settings::init(theme::LoadThemes::JustBase, cx);
    });
    let app_state = cx.update(AppState::test);
    app_state
        .fs
        .as_fake()
        .insert_tree(path!("/root"), json!({ "a.txt": "one" }))
        .await;
    app_state
}

fn open_root(
    app_state: &Arc<AppState>,
    cx: &mut TestAppContext,
) -> gpui::Task<anyhow::Result<OpenResult>> {
    cx.update(|cx| {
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
}

fn project_of(result: &OpenResult, cx: &mut TestAppContext) -> Entity<Project> {
    result
        .workspace
        .read_with(cx, |workspace, _| workspace.project().clone())
}

fn database_id(result: &OpenResult, cx: &mut TestAppContext) -> WorkspaceId {
    result
        .workspace
        .read_with(cx, |workspace, _| workspace.database_id())
        .expect("a local workspace has a row")
}

async fn flush(result: &OpenResult, cx: &mut TestAppContext) {
    let workspace = result.workspace.clone();
    result
        .window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.flush_serialization(window, cx)
            })
        })
        .unwrap()
        .await;
}

/// A view of one buffer, dirty whenever its buffer is.
struct BufferView {
    buffer: Entity<Buffer>,
    focus_handle: FocusHandle,
}

impl EventEmitter<()> for BufferView {}

impl Focusable for BufferView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for BufferView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl Item for BufferView {
    type Event = ();

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        "buffer".into()
    }

    fn is_dirty(&self, cx: &App) -> bool {
        self.buffer.read(cx).is_dirty()
    }

    fn for_each_project_item(
        &self,
        cx: &App,
        f: &mut dyn FnMut(EntityId, &dyn project::ProjectItem),
    ) {
        f(self.buffer.entity_id(), self.buffer.read(cx))
    }
}

#[gpui::test]
async fn test_disabled_registry_opens_separate_projects(cx: &mut TestAppContext) {
    let app_state = init_test(cx).await;

    let first = open_root(&app_state, cx).await.unwrap();
    let second = open_root(&app_state, cx).await.unwrap();

    assert_ne!(project_of(&first, cx), project_of(&second, cx));
    cx.update(|cx| {
        assert!(!SessionProjects::enabled(cx));
        assert!(SessionProjects::projects(cx).is_empty());
    });
}

#[gpui::test]
async fn test_enabled_registry_shares_project_and_buffers(cx: &mut TestAppContext) {
    let app_state = init_test(cx).await;
    cx.update(|cx| SessionProjects::set_enabled(true, cx));

    // Both opens start in the same frame, before either has awaited anything.
    let first = open_root(&app_state, cx);
    let second = open_root(&app_state, cx);
    let first = first.await.unwrap();
    let second = second.await.unwrap();

    let project = project_of(&first, cx);
    assert_eq!(project, project_of(&second, cx));
    assert_ne!(first.workspace, second.workspace);
    assert_ne!(first.window, second.window);

    let path = PathBuf::from(path!("/root/a.txt"));
    let buffer_a = project
        .update(cx, |project, cx| project.open_local_buffer(&path, cx))
        .await
        .unwrap();
    let buffer_b = project_of(&second, cx)
        .update(cx, |project, cx| project.open_local_buffer(&path, cx))
        .await
        .unwrap();
    assert_eq!(buffer_a, buffer_b);
}

#[gpui::test]
async fn test_second_workspace_on_shared_project_gets_new_row(cx: &mut TestAppContext) {
    let app_state = init_test(cx).await;
    cx.update(|cx| SessionProjects::set_enabled(true, cx));

    let first = open_root(&app_state, cx).await.unwrap();
    flush(&first, cx).await;
    let first_id = database_id(&first, cx);

    // A saved row for these folders exists now, and the first window uses it.
    let second = open_root(&app_state, cx).await.unwrap();
    let second_id = database_id(&second, cx);

    assert_eq!(project_of(&first, cx), project_of(&second, cx));
    assert_ne!(first_id, second_id);
}

#[gpui::test]
async fn test_saving_shared_windows_keeps_both_rows(cx: &mut TestAppContext) {
    let app_state = init_test(cx).await;
    cx.update(|cx| SessionProjects::set_enabled(true, cx));

    cx.update(|cx| crate::register_serializable_item::<TestItem>(cx));

    let first = open_root(&app_state, cx).await.unwrap();
    let second = open_root(&app_state, cx).await.unwrap();
    add_serializable_items(&first, 1, cx);
    add_serializable_items(&second, 2, cx);

    flush(&first, cx).await;
    flush(&second, cx).await;
    flush(&first, cx).await;

    let db = cx.update(|cx| WorkspaceDb::global(cx));
    let first_row = db
        .workspace_for_id(database_id(&first, cx))
        .expect("first window's row survives the second window's save");
    let second_row = db
        .workspace_for_id(database_id(&second, cx))
        .expect("second window's row survives the first window's save");
    assert_eq!(item_count(&first_row.center_group), 1);
    assert_eq!(item_count(&second_row.center_group), 2);
}

fn add_serializable_items(result: &OpenResult, count: usize, cx: &mut TestAppContext) {
    let workspace = result.workspace.clone();
    result
        .window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                for _ in 0..count {
                    let item = cx.new(|cx| {
                        TestItem::new(cx).with_serialize(|| Some(gpui::Task::ready(Ok(()))))
                    });
                    workspace.add_item_to_active_pane(Box::new(item), None, true, window, cx);
                }
            })
        })
        .unwrap();
}

fn item_count(group: &SerializedPaneGroup) -> usize {
    match group {
        SerializedPaneGroup::Pane(pane) => pane.children.len(),
        SerializedPaneGroup::Group { children, .. } => children.iter().map(item_count).sum(),
    }
}

#[gpui::test]
async fn test_restore_reads_every_shared_window_row(cx: &mut TestAppContext) {
    let app_state = init_test(cx).await;
    cx.update(|cx| SessionProjects::set_enabled(true, cx));

    let first = open_root(&app_state, cx).await.unwrap();
    let second = open_root(&app_state, cx).await.unwrap();
    flush(&first, cx).await;
    flush(&second, cx).await;

    // On the next launch this session is the previous one.
    let session_id = cx.update(|cx| app_state.session.read(cx).id().to_owned());
    let db = cx.update(|cx| WorkspaceDb::global(cx));
    let restored = db
        .last_session_workspace_locations(&session_id, None, app_state.fs.as_ref())
        .await
        .unwrap();
    let mut restored_ids = restored
        .iter()
        .map(|workspace| workspace.workspace_id)
        .collect::<Vec<_>>();
    restored_ids.sort();
    let mut expected = vec![database_id(&first, cx), database_id(&second, cx)];
    expected.sort();
    assert_eq!(restored_ids, expected);
}

#[gpui::test]
async fn test_rows_of_older_sessions_are_still_cleared(cx: &mut TestAppContext) {
    let app_state = init_test(cx).await;
    cx.update(|cx| SessionProjects::set_enabled(true, cx));

    let first = open_root(&app_state, cx).await.unwrap();
    let second = open_root(&app_state, cx).await.unwrap();
    flush(&first, cx).await;
    flush(&second, cx).await;

    let db = cx.update(|cx| WorkspaceDb::global(cx));
    let mut older = db.workspace_for_id(database_id(&first, cx)).unwrap();
    older.id = db.next_id().await.unwrap();
    older.session_id = Some("an-older-session".to_owned());
    older.window_id = None;
    let older_id = older.id;
    // Write the older row without clearing the windows' rows of this session.
    let session_id = cx.update(|cx| app_state.session.read(cx).id().to_owned());
    db.save_workspace_keeping_sessions(older, Some((session_id, None)))
        .await;
    assert!(db.workspace_for_id(older_id).is_some());
    assert!(db.workspace_for_id(database_id(&second, cx)).is_some());

    flush(&first, cx).await;

    assert!(
        db.workspace_for_id(older_id).is_none(),
        "a row of an older session for the same folders is cleared"
    );
    assert!(db.workspace_for_id(database_id(&first, cx)).is_some());
    assert!(db.workspace_for_id(database_id(&second, cx)).is_some());
}

#[gpui::test]
async fn test_closing_one_shared_window_keeps_dirty_buffer(cx: &mut TestAppContext) {
    let app_state = init_test(cx).await;
    cx.update(|cx| SessionProjects::set_enabled(true, cx));

    let first = open_root(&app_state, cx).await.unwrap();
    let second = open_root(&app_state, cx).await.unwrap();
    let project = project_of(&first, cx);

    let buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer(PathBuf::from(path!("/root/a.txt")), cx)
        })
        .await
        .unwrap();
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "edited ")], None, cx));

    // Only the first window shows the buffer.
    let workspace = first.workspace.clone();
    let view_buffer = buffer.clone();
    first
        .window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                let view = cx.new(|cx| BufferView {
                    buffer: view_buffer,
                    focus_handle: cx.focus_handle(),
                });
                workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
            })
        })
        .unwrap();
    let weak_buffer = buffer.downgrade();
    drop(buffer);

    let workspace = first.workspace.clone();
    let close = first
        .window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.prepare_to_close(CloseIntent::CloseWindow, window, cx)
            })
        })
        .unwrap();
    cx.run_until_parked();
    assert!(
        !cx.has_pending_prompt(),
        "no save prompt for a kept project"
    );
    assert!(close.await.unwrap());

    first
        .window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    drop(first);
    cx.run_until_parked();

    let buffer = weak_buffer
        .upgrade()
        .expect("the session keeps the dirty buffer");
    buffer.read_with(cx, |buffer, _| {
        assert!(buffer.is_dirty());
        assert_eq!(buffer.text(), "edited one");
    });
    assert_eq!(project_of(&second, cx), project);
    cx.update(|cx| {
        assert!(SessionProjects::retains(&project, cx));
        assert!(SessionProjects::kept_buffers(&project, cx).contains(&buffer));
    });
}

#[gpui::test]
async fn test_project_outlives_its_last_workspace(cx: &mut TestAppContext) {
    let app_state = init_test(cx).await;
    cx.update(|cx| SessionProjects::set_enabled(true, cx));

    let only = open_root(&app_state, cx).await.unwrap();
    let weak_project = project_of(&only, cx).downgrade();

    only.window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    drop(only);
    cx.run_until_parked();

    let project = weak_project
        .upgrade()
        .expect("the session keeps the project after its last window");
    let paths = [PathBuf::from(path!("/root"))];
    cx.update(|cx| {
        assert_eq!(
            SessionProjects::project_for_paths(&paths, cx),
            Some(project.clone())
        );
    });

    // A new window on the same folders reuses the kept project.
    let reopened = open_root(&app_state, cx).await.unwrap();
    assert_eq!(project_of(&reopened, cx), project);

    cx.update(|cx| {
        assert_eq!(SessionProjects::remove(&paths, cx), Some(project.clone()));
        assert!(SessionProjects::project_for_paths(&paths, cx).is_none());
    });
}
