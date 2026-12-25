//! What the window calls a focused task. A new-format task's directory is named by the task's id
//! (`<files>/<uuid v7>`), so the folder name says nothing: the title bar and the window title show
//! the project's title for a project's top task, the goal for any other task, and the folder name
//! for an ordinary folder.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_work_model::store::{Project, Task as WorkTask};
use bongos_work_model::{Kind, ProjectFile, TaskFile};
use db::AppDatabase;
use fs::Fs as _;
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use project::Project as WorkspaceProject;
use serde_json::json;
use settings::Settings as _;
use tempfile::TempDir;
use workspace::{AppState, MultiWorkspace, Workspace};

use crate::command_tests::{dispatch, wait_until};
use crate::commands::{init_palette, register};
use crate::store_tests::{canonical, set_enabled};
use crate::{
    GlobalWorkStore, ProjectSource, ProjectSources, WorkDirs, WorkSettings, WorkStore, focus,
};

const FILES: &str = "/projects/invoicing/files";
const TOP_ID: &str = "0197f3a2-5b8c-7d1e-9a4f-3c6b2e8d1f07";
const CHILD_ID: &str = "0197f3a2-9c4d-7e2f-8b1a-5d7c3f9e2a18";
const TITLE: &str = "Invoicing";
const TOP_GOAL: &str = "Plan the invoicing rollout";
const CHILD_GOAL: &str = "Backfill the ledger";

struct FakeSource(Vec<Project>);

impl ProjectSource for FakeSource {
    fn name(&self) -> &str {
        "fake"
    }

    fn projects(&self) -> Vec<Project> {
        self.0.clone()
    }
}

fn task(slug: &str, id: &str, goal: &str, definition: &str) -> WorkTask {
    let mut file = TaskFile::new(goal, Kind::Other);
    file.id = id.to_string();
    WorkTask {
        slug: slug.to_string(),
        dir: Path::new(FILES).join(id),
        definition: Some(PathBuf::from(definition)),
        pending: None,
        needs_conversion: false,
        done_hold: None,
        file: Some(file),
        artifacts: None,
        errors: Vec::new(),
        broken_edges: Vec::new(),
        files: Default::default(),
        hashes: Default::default(),
        children: Vec::new(),
    }
}

/// A new-format project titled "Invoicing", its top task and one child, each in a directory
/// named by its id.
fn invoicing() -> Project {
    let mut top = task("invoicing", TOP_ID, TOP_GOAL, "");
    top.children
        .push(task("backfill", CHILD_ID, CHILD_GOAL, "tasks/backfill"));
    Project {
        slug: "invoicing".to_string(),
        file: Some(ProjectFile::new(TITLE)),
        task: top,
    }
}

struct Window {
    multi: Entity<MultiWorkspace>,
    home: Entity<Workspace>,
    _temp: TempDir,
}

/// A window whose first workspace holds `/code`, over a store whose only project is `invoicing`,
/// with the id-named directories of its tasks on the window's fake file system.
async fn window(cx: &mut TestAppContext) -> (Window, &mut VisualTestContext) {
    cx.executor().allow_parking();
    let temp = TempDir::new().unwrap();
    let root = canonical(&temp).join("work");
    std::fs::create_dir_all(&root).unwrap();
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        editor::init(cx);
        command_palette_hooks::init(cx);
        WorkSettings::register(cx);
        cx.set_global(AppDatabase::test_new());
        app_state
    });
    set_enabled(cx, true);
    let real_fs = Arc::new(fs::RealFs::new(None, cx.executor()));
    let store = cx.new(|cx| WorkStore::new(real_fs, WorkDirs::for_test(root), cx));
    cx.update(|cx| {
        cx.set_global(GlobalWorkStore(store.clone()));
        ProjectSources::register(Arc::new(FakeSource(vec![invoicing()])), cx);
        init_palette(cx);
        focus::init(cx);
        cx.observe_new(|workspace: &mut Workspace, _, _| register(workspace))
            .detach();
    });

    let fs = app_state.fs.as_fake();
    fs.insert_tree("/code", json!({ "main.rs": "" })).await;
    for id in [TOP_ID, CHILD_ID] {
        fs.create_dir(&Path::new(FILES).join(id)).await.unwrap();
    }

    let project = WorkspaceProject::test(app_state.fs.clone(), [Path::new("/code")], cx).await;
    let (multi, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let home = multi.read_with(cx, |multi, _| multi.workspace().clone());
    wait_until(cx, "the project source's tasks", |cx| {
        store.read_with(cx, |store, _| {
            store
                .snapshot()
                .is_some_and(|tree| tree.task_by_id(CHILD_ID).is_some())
        })
    })
    .await;
    (
        Window {
            multi,
            home,
            _temp: temp,
        },
        cx,
    )
}

impl Window {
    fn active(&self, cx: &mut VisualTestContext) -> Entity<Workspace> {
        self.multi
            .read_with(cx, |multi, _| multi.workspace().clone())
    }

    /// The root folders of the active workspace.
    fn roots(&self, cx: &mut VisualTestContext) -> Vec<PathBuf> {
        self.active(cx).read_with(cx, |workspace, cx| {
            workspace
                .root_paths(cx)
                .iter()
                .map(|path| path.to_path_buf())
                .collect()
        })
    }

    /// What the title bar and the window title call the root of the active workspace.
    fn root_label(&self, cx: &mut VisualTestContext) -> String {
        self.active(cx).read_with(cx, |workspace, cx| {
            let worktree = workspace
                .project()
                .read(cx)
                .visible_worktrees(cx)
                .next()
                .expect("the active workspace has a folder");
            workspace::root_label(worktree.read(cx), cx).to_string()
        })
    }

    /// Dispatches `name`, picks `query` in the picker it opens, and waits until the window shows
    /// `root`.
    async fn focus(&self, cx: &mut VisualTestContext, name: &str, query: &str, root: &Path) {
        dispatch(cx, name);
        wait_until(cx, "a picker", |cx| self.picker(cx)).await;
        let picker = self.active(cx).read_with(cx, |workspace, cx| {
            workspace.active_modal::<crate::modals::ChoicePicker>(cx)
        });
        picker.unwrap().update_in(cx, |modal, window, cx| {
            modal
                .picker
                .update(cx, |picker, cx| picker.set_query(query, window, cx))
        });
        cx.run_until_parked();
        cx.dispatch_action(menu::Confirm);
        cx.run_until_parked();
        wait_until(cx, &format!("{} to be active", root.display()), |cx| {
            self.roots(cx) == [root.to_path_buf()]
        })
        .await;
        cx.run_until_parked();
    }

    fn picker(&self, cx: &mut VisualTestContext) -> bool {
        self.active(cx).read_with(cx, |workspace, cx| {
            workspace
                .active_modal::<crate::modals::ChoicePicker>(cx)
                .is_some()
        })
    }
}

fn assert_shows(window: &Window, cx: &mut VisualTestContext, expected: &str) {
    assert_eq!(window.root_label(cx), expected, "the root label");
    assert_eq!(
        cx.window_title().as_deref(),
        Some(expected),
        "the window title"
    );
}

#[gpui::test]
async fn focusing_a_project_names_the_window_after_its_title_not_its_id(cx: &mut TestAppContext) {
    let (window, cx) = window(cx).await;
    let top = Path::new(FILES).join(TOP_ID);
    window.focus(cx, "project::Focus", "invoicing", &top).await;
    assert_shows(&window, cx, TITLE);
    assert!(!cx.window_title().unwrap().contains(TOP_ID));
}

#[gpui::test]
async fn focusing_a_task_in_an_id_named_directory_names_the_window_after_its_goal(
    cx: &mut TestAppContext,
) {
    let (window, cx) = window(cx).await;
    let child = Path::new(FILES).join(CHILD_ID);
    window.focus(cx, "task::Focus", "backfill", &child).await;
    assert_shows(&window, cx, CHILD_GOAL);
    assert!(!cx.window_title().unwrap().contains(CHILD_ID));
}

#[gpui::test]
async fn an_ordinary_folder_keeps_its_folder_name_before_and_after_a_focus(
    cx: &mut TestAppContext,
) {
    let (window, cx) = window(cx).await;
    assert_eq!(window.roots(cx), [PathBuf::from("/code")]);
    assert_shows(&window, cx, "code");

    let top = Path::new(FILES).join(TOP_ID);
    window.focus(cx, "project::Focus", "invoicing", &top).await;
    dispatch(cx, "task::Unfocus");
    wait_until(cx, "the home workspace", |cx| {
        window.active(cx) == window.home
    })
    .await;
    cx.run_until_parked();
    assert_shows(&window, cx, "code");
}
