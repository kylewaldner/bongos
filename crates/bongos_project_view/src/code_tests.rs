//! `project: code` in a real `MultiWorkspace` window. The repositories are temporary directories
//! on disk, which the repository probe reads; the window's file system is a fake one that mirrors
//! them, so a save would show there.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use ::project::Project as WorkspaceProject;
use bongos_project_repo::ProjectRepositorySettings;
use bongos_project_view_model::CheckoutKind;
use bongos_work::{WorkDirs, WorkSettings, WorkStore, project};
use bongos_work_engine::GlobalWorkStore;
use bongos_work_engine::group_settings::TaskGroupsSettings;
use bongos_work_model::store::{Project, WorkTree};
use bongos_work_model::{ProjectFile, Status, fixtures};
use db::AppDatabase;
use editor::Editor;
use fs::{FakeFs, Fs as _};
use gpui::{AppContext as _, BorrowAppContext as _, Entity, TestAppContext, VisualTestContext};
use settings::{Settings as _, SettingsStore, WorkRepositoryContent};
use tempfile::TempDir;
use theme::LoadThemes;
use workspace::{AppState, MultiWorkspace, OpenOptions, Workspace};

use crate::code::{CheckoutStatus, LastEcho, ProjectWorkspaces, WorkspaceOpener};
use crate::{Activate, AddRepository, open_project_view, project_view_of};
use bongos_project_view_model::ViewKind;

const SAVED: &str = "fn main() {}\n";

struct Env {
    store: Entity<WorkStore>,
    fs: Arc<FakeFs>,
    multi: Entity<MultiWorkspace>,
    home: Entity<Workspace>,
    temp: TempDir,
}

/// A window whose first workspace holds `/home`, over a store tests publish trees to.
async fn env(cx: &mut TestAppContext) -> (Env, &mut VisualTestContext) {
    cx.executor().allow_parking();
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(LoadThemes::JustBase, cx);
        editor::init(cx);
        WorkSettings::register(cx);
        ProjectRepositorySettings::register(cx);
        TaskGroupsSettings::register(cx);
        cx.set_global(AppDatabase::test_new());
        bongos_buffers_core::init(cx);
        crate::init(cx);
        app_state
    });
    let store_fs = FakeFs::new(cx.executor());
    let store = cx.new(|cx| WorkStore::new(store_fs, WorkDirs::for_test("/w"), cx));
    cx.update(|cx| cx.set_global(GlobalWorkStore(store.clone())));
    let fs = app_state.fs.as_fake();
    put(&fs, Path::new("/home/notes.txt"), "home").await;
    let project = WorkspaceProject::test(app_state.fs.clone(), [Path::new("/home")], cx).await;
    let (multi, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let home = multi.read_with(cx, |multi, _| multi.workspace().clone());
    let temp = TempDir::new().unwrap();
    (
        Env {
            store,
            fs,
            multi,
            home,
            temp,
        },
        cx,
    )
}

impl Env {
    /// A git checkout `name` on disk, mirrored with a `main.rs` on the window's file system.
    async fn checkout(&self, name: &str) -> PathBuf {
        let root = std::fs::canonicalize(self.temp.path()).unwrap().join(name);
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        put(&self.fs, &root.join("main.rs"), SAVED).await;
        root
    }

    fn active(&self, cx: &mut VisualTestContext) -> Entity<Workspace> {
        self.multi
            .read_with(cx, |multi, _| multi.workspace().clone())
    }

    fn workspace_count(&self, cx: &mut VisualTestContext) -> usize {
        self.multi
            .read_with(cx, |multi, _| multi.workspaces().count())
    }

    fn roots(&self, workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<PathBuf> {
        workspace.read_with(cx, |workspace, cx| {
            workspace
                .root_paths(cx)
                .iter()
                .map(|path| path.to_path_buf())
                .collect()
        })
    }

    fn publish(&self, projects: Vec<Project>, cx: &mut VisualTestContext) {
        let tree = Arc::new(WorkTree {
            root: "/w".into(),
            projects,
            ..Default::default()
        });
        let store = self.store.clone();
        cx.update(|_, cx| store.update(cx, |store, cx| store.publish_for_test(tree, cx)));
        cx.run_until_parked();
    }

    fn open_view(&self, slug: &str, cx: &mut VisualTestContext) {
        let home = self.home.clone();
        cx.update(|window, cx| open_project_view(slug, &home, window, cx));
        cx.run_until_parked();
    }

    /// Runs `project: code` in the active workspace, picking the repository at `pick` when asked.
    fn code(&self, pick: Option<usize>, cx: &mut VisualTestContext) {
        dispatch(Box::new(project::Code::default()), cx);
        if let Some(index) = pick {
            let active = self.active(cx);
            cx.update(|window, cx| {
                assert!(
                    bongos_work::answer_pick(&active, index, window, cx),
                    "a repository is asked for"
                )
            });
            cx.run_until_parked();
        }
    }
}

/// Writes `text` to `path` on the window's file system, making its directories.
async fn put(fs: &FakeFs, path: &Path, text: &str) {
    fs.create_dir(path.parent().unwrap()).await.unwrap();
    fs.insert_file(path, text.as_bytes().to_vec()).await;
}

fn dispatch(action: Box<dyn gpui::Action>, cx: &mut VisualTestContext) {
    cx.update(|window, cx| window.dispatch_action(action, cx));
    cx.run_until_parked();
}

fn set_repositories(entries: &[(&str, &Path)], cx: &mut VisualTestContext) {
    let entries: Vec<WorkRepositoryContent> = entries
        .iter()
        .map(|(name, path)| WorkRepositoryContent {
            name: name.to_string(),
            path: path.to_string_lossy().into_owned(),
            setup_command: None,
            merge_is_ship: None,
            deployments: None,
            branch_template: None,
            worktree_root: None,
        })
        .collect();
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.work.get_or_insert_default().repositories = Some(entries);
            });
        });
    });
    cx.run_until_parked();
}

fn named_project(slug: &str, title: &str, repositories: &[&str]) -> Project {
    let mut project = fixtures::project(slug, vec![fixtures::leaf("one", Status::Open)]);
    let mut file = ProjectFile::new(title);
    file.repositories = repositories.iter().map(|name| name.to_string()).collect();
    project.file = Some(file);
    project
}

fn last_echo(cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|_, cx| cx.try_global::<LastEcho>().and_then(|echo| echo.0.clone()))
}

fn slug_of(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<String> {
    let id = workspace.entity_id();
    cx.update(|_, cx| ProjectWorkspaces::slug_of(id, cx))
}

#[gpui::test]
async fn an_unsaved_edit_survives_the_view_another_repository_and_back(cx: &mut TestAppContext) {
    let (env, cx) = env(cx).await;
    let app = env.checkout("app").await;
    let lib = env.checkout("lib").await;
    set_repositories(&[("app", &app), ("lib", &lib)], cx);
    env.publish(vec![named_project("alpha", "Alpha", &["app", "lib"])], cx);
    env.open_view("alpha", cx);

    env.code(Some(0), cx);
    let first = env.active(cx);
    assert_ne!(first, env.home);
    assert_eq!(env.roots(&first, cx), std::slice::from_ref(&app));
    assert_eq!(slug_of(&first, cx).as_deref(), Some("alpha"));

    let item = first
        .update_in(cx, |workspace, window, cx| {
            workspace.open_abs_path(app.join("main.rs"), OpenOptions::default(), window, cx)
        })
        .await
        .unwrap();
    let editor = item
        .downcast::<Editor>()
        .expect("main.rs opens in an editor");
    editor.update_in(cx, |editor, window, cx| {
        editor.insert("// not saved\n", window, cx)
    });
    cx.run_until_parked();
    let editor = editor.downgrade();

    // The view of the project is in the home workspace, which comes back.
    dispatch(Box::new(project::View), cx);
    assert_eq!(env.active(cx), env.home);
    let shown = env.home.read_with(cx, |workspace, cx| {
        workspace
            .active_item(cx)
            .and_then(|item| project_view_of(&*item, cx))
            .map(|view| view.read(cx).model().read(cx).slug().to_string())
    });
    assert_eq!(shown.as_deref(), Some("alpha"));

    env.code(Some(1), cx);
    let second = env.active(cx);
    assert_eq!(env.roots(&second, cx), std::slice::from_ref(&lib));
    assert_ne!(second, first);

    env.code(Some(0), cx);
    assert_eq!(env.active(cx), first, "the first workspace is reactivated");
    assert_eq!(env.workspace_count(cx), 3);
    let editor = editor.upgrade().expect("the editor is alive");
    editor.read_with(cx, |editor, cx| {
        assert!(editor.buffer().read(cx).is_dirty(cx), "the edit is unsaved");
        assert_eq!(editor.text(cx), format!("// not saved\n{SAVED}"));
    });
    let active_item = first.read_with(cx, |workspace, cx| workspace.active_item_as::<Editor>(cx));
    assert_eq!(active_item, Some(editor));
    assert_eq!(
        env.fs.load(&app.join("main.rs")).await.unwrap(),
        SAVED,
        "nothing was saved"
    );
    assert!(!cx.has_pending_prompt());
}

#[gpui::test]
async fn a_missing_path_opens_nothing(cx: &mut TestAppContext) {
    let (env, cx) = env(cx).await;
    let gone = std::fs::canonicalize(env.temp.path()).unwrap().join("gone");
    set_repositories(&[("gone", &gone)], cx);
    env.publish(vec![named_project("alpha", "Alpha", &["gone"])], cx);
    env.open_view("alpha", cx);

    env.code(None, cx);
    assert_eq!(
        last_echo(cx),
        Some(format!(
            "path {} is missing; fix it in Settings > Work > Repositories",
            gone.display()
        ))
    );
    assert_eq!(env.active(cx), env.home);
    assert_eq!(env.workspace_count(cx), 1);
}

#[gpui::test]
async fn a_project_with_no_repository_opens_nothing_and_says_so(cx: &mut TestAppContext) {
    let (env, cx) = env(cx).await;
    env.publish(vec![named_project("alpha", "Alpha", &[])], cx);
    env.open_view("alpha", cx);

    env.code(None, cx);
    assert_eq!(last_echo(cx).as_deref(), Some("Alpha has no repository"));
    assert_eq!(env.active(cx), env.home);
    assert_eq!(env.workspace_count(cx), 1);
}

#[gpui::test]
async fn an_open_failure_is_echoed_and_the_active_workspace_stays(cx: &mut TestAppContext) {
    let (env, cx) = env(cx).await;
    let app = env.checkout("app").await;
    set_repositories(&[("app", &app)], cx);
    env.publish(vec![named_project("alpha", "Alpha", &["app"])], cx);
    env.open_view("alpha", cx);
    cx.update(|_, cx| {
        cx.set_global(WorkspaceOpener(Rc::new(|_, _, _| {
            Box::pin(async { Err(anyhow::anyhow!("no room")) })
        })))
    });

    env.code(None, cx);
    assert_eq!(
        last_echo(cx),
        Some(format!("Could not open {}: no room", app.display()))
    );
    assert_eq!(env.active(cx), env.home);
    assert_eq!(env.workspace_count(cx), 1);
    assert_eq!(cx.update(|_, cx| ProjectWorkspaces::count(cx)), 0);
}

#[gpui::test]
async fn two_codes_of_one_repository_reach_one_workspace(cx: &mut TestAppContext) {
    let (env, cx) = env(cx).await;
    let app = env.checkout("app").await;
    set_repositories(&[("app", &app)], cx);
    env.publish(vec![named_project("alpha", "Alpha", &["app"])], cx);
    env.open_view("alpha", cx);

    env.code(None, cx);
    let first = env.active(cx);
    assert_eq!(env.roots(&first, cx), std::slice::from_ref(&app));
    dispatch(Box::new(project::View), cx);
    assert_eq!(env.active(cx), env.home);
    env.code(None, cx);
    assert_eq!(env.active(cx), first);
    // From the editor workspace itself, the project is the one it was opened from.
    env.code(None, cx);
    assert_eq!(env.active(cx), first);
    assert_eq!(env.workspace_count(cx), 2);
}

#[gpui::test]
async fn main_checkout_and_worktree_labels_differ(cx: &mut TestAppContext) {
    let (env, cx) = env(cx).await;
    let app = env.checkout("app").await;
    let worktree = std::fs::canonicalize(env.temp.path())
        .unwrap()
        .join("worktrees/fix-login");
    put(&env.fs, &worktree.join("lib.rs"), "").await;
    set_repositories(&[("app", &app)], cx);
    let mut leaf = fixtures::leaf("fix-login", Status::Open);
    fixtures::file_mut(&mut leaf).worktree = Some(worktree.to_string_lossy().into_owned());
    fixtures::file_mut(&mut leaf).repository = Some("app".to_string());
    let mut invoicing = fixtures::project("invoicing", vec![leaf]);
    let mut file = ProjectFile::new("Invoicing");
    file.repositories = vec!["app".to_string()];
    invoicing.file = Some(file);
    // A second project shares the repository; its workspace is named by the project it came from.
    env.publish(
        vec![invoicing, named_project("billing", "Billing", &["app"])],
        cx,
    );
    env.open_view("billing", cx);
    env.code(None, cx);
    let main = env.active(cx);
    assert_eq!(env.roots(&main, cx), std::slice::from_ref(&app));

    let project = WorkspaceProject::test(
        env.home
            .read_with(cx, |workspace, _| workspace.app_state().fs.clone()),
        [worktree.as_path()],
        cx,
    )
    .await;
    let worktree_workspace =
        cx.update(|window, cx| cx.new(|cx| Workspace::test_new(project, window, cx)));
    cx.run_until_parked();

    let main_status = cx.update(|_, cx| cx.new(|cx| CheckoutStatus::new(main.downgrade(), cx)));
    let worktree_status =
        cx.update(|_, cx| cx.new(|cx| CheckoutStatus::new(worktree_workspace.downgrade(), cx)));
    let main_label = main_status
        .read_with(cx, |status, cx| status.label(cx))
        .expect("the main checkout has a label");
    let worktree_label = worktree_status
        .read_with(cx, |status, cx| status.label(cx))
        .expect("the worktree has a label");
    assert_eq!(main_label.kind, CheckoutKind::MainCheckout);
    assert_eq!(main_label.text.as_ref(), "Billing / app (main checkout)");
    assert_eq!(worktree_label.kind, CheckoutKind::Worktree);
    assert_eq!(
        worktree_label.text.as_ref(),
        "Invoicing / app / task: fix-login (worktree)"
    );
    let title = main.read_with(cx, |workspace, cx| workspace::title_label(workspace, cx));
    assert_eq!(title, Some(main_label.text));
    let home_title = env
        .home
        .read_with(cx, |workspace, cx| workspace::title_label(workspace, cx));
    assert_eq!(home_title, None);
}

#[gpui::test]
async fn an_entry_goes_when_its_workspace_is_released(cx: &mut TestAppContext) {
    let (env, cx) = env(cx).await;
    let project = WorkspaceProject::test(
        env.home
            .read_with(cx, |workspace, _| workspace.app_state().fs.clone()),
        [Path::new("/home")],
        cx,
    )
    .await;
    // A window of its own, so closing it releases the workspace.
    let window = cx.add_window(|window, cx| Workspace::test_new(project, window, cx));
    let workspace = window.root(cx).expect("the window holds a workspace");
    let id = workspace.entity_id();
    cx.update(|_, cx| ProjectWorkspaces::record(&workspace, "alpha", cx));
    assert_eq!(slug_of(&workspace, cx).as_deref(), Some("alpha"));
    drop(workspace);
    window
        .update(cx, |_, window, _| window.remove_window())
        .expect("the window is open");
    cx.run_until_parked();
    assert_eq!(cx.update(|_, cx| ProjectWorkspaces::slug_of(id, cx)), None);
    assert_eq!(cx.update(|_, cx| ProjectWorkspaces::count(cx)), 0);
}

fn show_repositories_and(
    env: &Env,
    slug: &str,
    action: Box<dyn gpui::Action>,
    cx: &mut VisualTestContext,
) {
    env.open_view(slug, cx);
    let view = env.home.read_with(cx, |workspace, cx| {
        workspace
            .active_item(cx)
            .and_then(|item| project_view_of(&*item, cx))
            .expect("the view is shown")
    });
    cx.update(|_, cx| view.update(cx, |view, cx| view.show(ViewKind::Repositories, cx)));
    cx.run_until_parked();
    cx.update(|window, cx| {
        let focus = gpui::Focusable::focus_handle(view.read(cx), cx);
        window.focus(&focus, cx);
    });
    dispatch(action, cx);
}

#[gpui::test]
async fn ret_on_a_good_repository_row_opens_its_workspace(cx: &mut TestAppContext) {
    let (env, cx) = env(cx).await;
    let app = env.checkout("app").await;
    set_repositories(&[("app", &app)], cx);
    env.publish(vec![named_project("alpha", "Alpha", &["app"])], cx);

    show_repositories_and(&env, "alpha", Box::new(Activate), cx);
    let opened = env.active(cx);
    assert_ne!(opened, env.home);
    assert_eq!(env.roots(&opened, cx), std::slice::from_ref(&app));
    assert_eq!(slug_of(&opened, cx).as_deref(), Some("alpha"));
}

#[gpui::test]
async fn ret_on_a_problem_row_explains_and_opens_nothing(cx: &mut TestAppContext) {
    let (env, cx) = env(cx).await;
    let gone = std::fs::canonicalize(env.temp.path()).unwrap().join("gone");
    set_repositories(&[("gone", &gone)], cx);
    env.publish(vec![named_project("alpha", "Alpha", &["gone"])], cx);

    show_repositories_and(&env, "alpha", Box::new(Activate), cx);
    assert_eq!(
        last_echo(cx),
        Some(format!(
            "path {} is missing; fix it in Settings > Work > Repositories",
            gone.display()
        ))
    );
    assert_eq!(env.active(cx), env.home);
    assert_eq!(env.workspace_count(cx), 1);
}

#[gpui::test]
async fn add_repository_does_nothing_outside_the_repositories_view(cx: &mut TestAppContext) {
    let (env, cx) = env(cx).await;
    env.publish(vec![named_project("alpha", "Alpha", &[])], cx);
    env.open_view("alpha", cx);
    dispatch(Box::new(AddRepository), cx);
    let asked = env
        .home
        .read_with(cx, |workspace, cx| bongos_work::open_pick(workspace, cx));
    assert_eq!(asked, None);
}

#[gpui::test]
async fn project_code_for_a_worktree_uses_the_selected_task_not_another_projects_focused_one(
    cx: &mut TestAppContext,
) {
    let (env, cx) = env(cx).await;
    let app = env.checkout("app").await;
    set_repositories(&[("app", &app)], cx);
    env.publish(
        vec![named_project("alpha", "Alpha", &["app"]), {
            let mut beta = fixtures::project("beta", vec![fixtures::leaf("two", Status::Open)]);
            let mut file = ProjectFile::new("Beta");
            file.repositories = vec!["app".to_string()];
            beta.file = Some(file);
            beta
        }],
        cx,
    );
    env.open_view("alpha", cx);
    cx.update(|_, cx| {
        bongos_work::init_focus_for_test(cx);
        bongos_work::Focus::global(cx)
            .expect("focus")
            .update(cx, |focus, cx| focus.set(Some("two".to_string()), cx))
    });
    assert_eq!(env.workspace_count(cx), 1, "focusing set opened nothing");
    dispatch(Box::new(project::Code { worktree: true }), cx);
    let focused = cx.update(|_, cx| {
        bongos_work::Focus::global(cx)
            .and_then(|focus| focus.read(cx).task_id().map(str::to_string))
    });
    assert!(
        focused.is_some_and(|id| id != "two"),
        "alpha's task is focused"
    );
}
