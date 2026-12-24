//! Tests of the hook that opens a task's default note when a chat is started or resumed: where the
//! note opens, that the chat keeps focus, and when nothing opens. The note is on disk for the
//! default-note lookup and in a fake file system for the project, at the same path.

use std::fs;
use std::path::PathBuf;

use bongos_work::{ChatStartHooks, ChatStarted};
use gpui::{
    AppContext as _, Entity, Focusable as _, TestAppContext, UpdateGlobal as _, VisualTestContext,
};
use project::Project;
use serde_json::json;
use settings::SettingsStore;
use tempfile::TempDir;
use workspace::item::test::TestItem;
use workspace::{AppState, MultiWorkspace, Pane, SplitDirection, Workspace};

struct Scene {
    workspace: Entity<Workspace>,
    project: Entity<Project>,
    /// Stands in for the chat: the only item of a dedicated pane, which a note never opens in.
    chat: Entity<TestItem>,
    task_dir: PathBuf,
    cx: VisualTestContext,
    _temp: TempDir,
}

const NOTES_ON: &str = r#"{ "notes": { "enabled": true } }"#;

/// A window with a chat stand-in focused in its dedicated pane, the one center pane. The task has a
/// default note when `with_note`.
async fn scene(cx: &mut TestAppContext, settings: &str, with_note: bool) -> Scene {
    let temp = TempDir::new().unwrap();
    let task_dir = fs::canonicalize(temp.path()).unwrap().join("task");
    fs::create_dir_all(task_dir.join("notes")).unwrap();
    let mut tree = json!({});
    if with_note {
        fs::write(task_dir.join("notes/task.md"), "# Plan\n").unwrap();
        tree = json!({ "notes": { "task.md": "# Plan\n" } });
    }
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        crate::init(cx);
        SettingsStore::update_global(cx, |store: &mut SettingsStore, cx| {
            store.set_user_settings(settings, cx).result().unwrap();
        });
        app_state
    });
    app_state.fs.as_fake().insert_tree(&task_dir, tree).await;
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    let chat = cx.new(TestItem::new);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        let pane = workspace.active_pane().clone();
        pane.update(cx, |pane, cx| {
            pane.add_item(Box::new(chat.clone()), true, true, None, window, cx);
            pane.set_dedicated(true, cx);
        });
        window.focus(&chat.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    Scene {
        workspace,
        project,
        chat,
        task_dir,
        cx,
        _temp: temp,
    }
}

impl Scene {
    /// A chat is shown on the task.
    fn shown(&mut self, resumed: bool) {
        let started = ChatStarted {
            task_id: "t1".to_string(),
            scope_dir: self.task_dir.clone(),
            resumed,
        };
        self.workspace
            .update_in(&mut self.cx, |workspace, window, cx| {
                ChatStartHooks::notify(&started, workspace, window, cx)
            });
        self.cx.run_until_parked();
    }

    fn center_panes(&mut self) -> Vec<Entity<Pane>> {
        self.workspace
            .read_with(&self.cx, |workspace, _| workspace.center_panes())
    }

    /// The center pane `index`'s items, as absolute paths.
    fn opened_in(&mut self, pane: &Entity<Pane>) -> Vec<PathBuf> {
        let project = self.project.clone();
        self.cx.update(|_, cx| {
            pane.read(cx)
                .items()
                .filter_map(|item| {
                    let path = item.project_path(cx)?;
                    project.read(cx).absolute_path(&path, cx)
                })
                .collect()
        })
    }

    fn opened_everywhere(&mut self) -> Vec<PathBuf> {
        let panes = self.center_panes();
        panes.iter().flat_map(|pane| self.opened_in(pane)).collect()
    }

    fn chat_has_focus(&mut self) -> bool {
        let chat = self.chat.clone();
        self.cx
            .update(|window, cx| chat.read(cx).focus_handle(cx).is_focused(window))
    }

    fn note(&self) -> PathBuf {
        self.task_dir.join("notes/task.md")
    }

    /// Splits the only center pane, so the chat has a pane beside it, and returns both panes
    /// (left, right); the right one is the one the user touched last.
    fn split_center(&mut self) -> (Entity<Pane>, Entity<Pane>) {
        let panes = self
            .workspace
            .update_in(&mut self.cx, |workspace, window, cx| {
                let left = workspace.active_pane().clone();
                let right = workspace.split_pane(left.clone(), SplitDirection::Right, window, cx);
                let handle = right.read(cx).focus_handle(cx);
                window.focus(&handle, cx);
                (left, right)
            });
        self.cx.run_until_parked();
        // The chat takes focus back, as it has it when it is shown.
        let chat = self.chat.clone();
        self.cx
            .update(|window, cx| window.focus(&chat.focus_handle(cx), cx));
        self.cx.run_until_parked();
        panes
    }
}

#[gpui::test]
async fn a_new_chat_opens_the_default_note_in_the_other_pane_and_keeps_focus(
    cx: &mut TestAppContext,
) {
    let mut scene = scene(cx, NOTES_ON, true).await;
    let (left, right) = scene.split_center();
    assert!(scene.chat_has_focus());
    scene.shown(false);
    let note = scene.note();
    assert_eq!(scene.opened_in(&right), [note]);
    assert!(scene.opened_in(&left).is_empty());
    assert!(scene.chat_has_focus(), "the chat keeps focus");
}

#[gpui::test]
async fn a_resumed_chat_opens_the_default_note_the_same_way(cx: &mut TestAppContext) {
    let mut scene = scene(cx, NOTES_ON, true).await;
    let (left, right) = scene.split_center();
    scene.shown(true);
    let note = scene.note();
    assert_eq!(scene.opened_in(&right), [note]);
    assert!(scene.opened_in(&left).is_empty());
    assert!(scene.chat_has_focus(), "the chat keeps focus");
}

#[gpui::test]
async fn with_no_other_pane_the_pane_is_split_and_the_note_opens_in_the_new_one(
    cx: &mut TestAppContext,
) {
    let mut scene = scene(cx, NOTES_ON, true).await;
    // The only center pane is taken (dedicated), as the chat's own pane would be: the note must
    // not open in it.
    let only = scene.center_panes().remove(0);
    scene
        .cx
        .update(|_, cx| only.update(cx, |pane, cx| pane.set_dedicated(true, cx)));
    scene.shown(false);
    let panes = scene.center_panes();
    assert_eq!(panes.len(), 2, "a pane was split off");
    assert_eq!(panes[0], only, "to the right of the first");
    assert!(scene.opened_in(&only).is_empty());
    let note = scene.note();
    assert_eq!(scene.opened_in(&panes[1]), [note]);
    assert!(scene.chat_has_focus(), "the chat keeps focus");
}

#[gpui::test]
async fn a_scope_with_no_default_note_opens_nothing(cx: &mut TestAppContext) {
    let mut scene = scene(cx, NOTES_ON, false).await;
    scene.shown(false);
    assert!(scene.opened_everywhere().is_empty());
    assert_eq!(scene.center_panes().len(), 1);
    assert!(scene.chat_has_focus());
}

#[gpui::test]
async fn opening_the_default_note_with_a_chat_can_be_turned_off(cx: &mut TestAppContext) {
    let mut scene = scene(
        cx,
        r#"{ "notes": { "enabled": true, "open_default_with_chat": false } }"#,
        true,
    )
    .await;
    scene.shown(false);
    assert!(scene.opened_everywhere().is_empty());
    assert!(scene.chat_has_focus());
}

#[gpui::test]
async fn a_note_that_is_already_open_is_not_opened_again(cx: &mut TestAppContext) {
    let mut scene = scene(cx, NOTES_ON, true).await;
    let (left, right) = scene.split_center();
    scene.shown(false);
    scene.shown(true);
    let note = scene.note();
    assert_eq!(scene.opened_in(&right), vec![note.clone()]);
    assert!(scene.opened_in(&left).is_empty());
    assert_eq!(scene.opened_everywhere(), [note]);
    assert_eq!(scene.center_panes().len(), 2);
}

#[gpui::test]
async fn with_notes_off_nothing_opens(cx: &mut TestAppContext) {
    let mut scene = scene(cx, r#"{ "notes": { "enabled": false } }"#, true).await;
    scene.shown(false);
    assert!(scene.opened_everywhere().is_empty());
}
