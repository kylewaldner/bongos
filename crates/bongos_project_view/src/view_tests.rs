use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use bongos_buffers_core::live::{self, LiveBuffers};
use bongos_notes::NotesSettings;
use bongos_notes::commands::PENDING_MESSAGE;
use bongos_project_repo::ProjectRepositorySettings;
use bongos_project_view_model::FixedClock;
use bongos_project_view_model::ViewKind;
use bongos_work::{WorkDirs, WorkSettings, WorkStore};
use bongos_work_engine::GlobalWorkStore;
use bongos_work_engine::group_settings::TaskGroupsSettings;
use bongos_work_model::store::{Project, WorkTree};
use bongos_work_model::{ProjectFile, Status, fixtures};
use fs::{FakeFs, Fs as _};
use gpui::{
    AnyWindowHandle, AppContext as _, BorrowAppContext as _, Entity, Focusable as _,
    TestAppContext, VisualTestContext,
};
use project::Project as WorkspaceProject;
use settings::WorkRepositoryContent;
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;
use theme::LoadThemes;
use workspace::{AppState, MinibufferRouting, Workspace};

use crate::{
    Activate, AddRepository, NewNote, Next, ProjectView, ProjectsList, RemoveProject,
    RemoveRepository, open_project_view, open_projects_list, project_view_of, projects_list,
    projects_list_of,
};

const UUID: &str = "0193e5a0-7b1c-7cc2-9d4e-5f6a7b8c9d0e";

fn init_test(cx: &mut TestAppContext) -> Entity<WorkStore> {
    init_with(cx, false)
}

fn init_with(cx: &mut TestAppContext, enabled: bool) -> Entity<WorkStore> {
    init_on(cx, enabled, FakeFs::new(cx.executor()))
}

fn init_on(cx: &mut TestAppContext, enabled: bool, fs: Arc<FakeFs>) -> Entity<WorkStore> {
    init_dirs(cx, enabled, fs, WorkDirs::for_test("/w"))
}

fn init_dirs(
    cx: &mut TestAppContext,
    enabled: bool,
    fs: Arc<FakeFs>,
    dirs: WorkDirs,
) -> Entity<WorkStore> {
    cx.executor().allow_parking();
    cx.update(|cx| {
        AppState::test(cx);
        theme_settings::init(LoadThemes::JustBase, cx);
        editor::init(cx);
        WorkSettings::register(cx);
        ProjectRepositorySettings::register(cx);
        TaskGroupsSettings::register(cx);
        bongos_buffers_core::init(cx);
        crate::init(cx);
        // The store never reads files: tests publish trees to it.
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.work.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
    let store = cx.new(|cx| WorkStore::new(fs, dirs, cx));
    cx.update(|cx| cx.set_global(GlobalWorkStore(store.clone())));
    store
}

fn named_project(slug: &str, title: &str, tasks: &[&str]) -> Project {
    let children = tasks
        .iter()
        .map(|slug| fixtures::leaf(slug, Status::Open))
        .collect();
    let mut project = fixtures::project(slug, children);
    let mut file = ProjectFile::new(title);
    file.id = Some(UUID.to_string());
    project.file = Some(file);
    project
}

fn publish(store: &Entity<WorkStore>, projects: Vec<Project>, cx: &mut TestAppContext) {
    let tree = Arc::new(WorkTree {
        root: "/w".into(),
        projects,
        ..Default::default()
    });
    cx.update(|cx| store.update(cx, |store, cx| store.publish_for_test(tree, cx)));
    cx.run_until_parked();
}

async fn open_window(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<Workspace>) {
    open_window_on(FakeFs::new(cx.executor()), cx).await
}

async fn open_window_on(
    fs: Arc<FakeFs>,
    cx: &mut TestAppContext,
) -> (AnyWindowHandle, Entity<Workspace>) {
    let project = WorkspaceProject::test(fs, None, cx).await;
    let window = cx.add_window(|window, cx| Workspace::test_new(project, window, cx));
    let workspace = window.root(cx).expect("the window holds a workspace");
    (window.into(), workspace)
}

fn open(
    slug: &str,
    workspace: &Entity<Workspace>,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) -> Entity<ProjectView> {
    cx.update_window(window, |_, window, cx| {
        open_project_view(slug, workspace, window, cx)
    })
    .expect("the window is open");
    cx.run_until_parked();
    cx.update(|cx| {
        let item = workspace
            .read(cx)
            .active_item(cx)
            .expect("the project view is active");
        project_view_of(&*item, cx).expect("the active item is a project view")
    })
}

fn text(view: &Entity<ProjectView>, cx: &mut TestAppContext) -> String {
    cx.update(|cx| view.read(cx).visible_text(cx))
}

fn rows(slug: &str, cx: &mut TestAppContext) -> usize {
    cx.update(|cx| {
        live::list(cx)
            .into_iter()
            .filter(|row| row.name == format!("{slug} (project)"))
            .count()
    })
}

#[gpui::test]
async fn opening_twice_gives_one_buffer(cx: &mut TestAppContext) {
    let store = init_test(cx);
    publish(&store, vec![named_project("alpha", "Alpha", &[])], cx);
    let (window, workspace) = open_window(cx).await;
    let first = open("alpha", &workspace, window, cx);
    let second = open("alpha", &workspace, window, cx);
    assert_eq!(first.entity_id(), second.entity_id());
    assert_eq!(rows("Alpha", cx), 1);
}

#[gpui::test]
async fn kill_then_open_makes_a_new_buffer(cx: &mut TestAppContext) {
    let store = init_test(cx);
    publish(&store, vec![named_project("alpha", "Alpha", &[])], cx);
    let (window, workspace) = open_window(cx).await;
    open("alpha", &workspace, window, cx);
    let old = cx.update(|cx| {
        live::list(cx)
            .into_iter()
            .find(|r| r.name == "Alpha (project)")
    });
    let old = old.expect("the buffer is listed").id;
    assert!(cx.update(|cx| live::remove(old, cx)));
    open("alpha", &workspace, window, cx);
    let new = cx
        .update(|cx| {
            live::list(cx)
                .into_iter()
                .find(|r| r.name == "Alpha (project)")
        })
        .expect("a new buffer is listed")
        .id;
    assert_ne!(old, new);
    assert!(cx.update(|cx| LiveBuffers::global(cx).is_some()));
}

#[gpui::test]
async fn a_killed_buffer_stops_rebuilding(cx: &mut TestAppContext) {
    let store = init_test(cx);
    publish(&store, vec![named_project("alpha", "Alpha", &[])], cx);
    let (window, workspace) = open_window(cx).await;
    let view = open("alpha", &workspace, window, cx);
    let model = cx.update(|cx| view.read(cx).model().clone());
    let id = cx
        .update(|cx| {
            live::list(cx)
                .into_iter()
                .find(|r| r.name == "Alpha (project)")
        })
        .expect("the buffer is listed")
        .id;
    let kind = cx
        .update(|cx| LiveBuffers::global(cx).and_then(|registry| registry.read(cx).kind(id)))
        .expect("the buffer has a kind");
    cx.update_window(window, |_, window, cx| {
        kind.kill(window, cx).detach();
    })
    .expect("the window is open");
    assert!(cx.update(|cx| live::remove(id, cx)));
    // The real kill closes the views the panes still show.
    let pane = cx.update(|cx| workspace.read(cx).active_pane().clone());
    cx.update_window(window, |_, window, cx| {
        pane.update(cx, |pane, cx| {
            pane.close_all_items(&workspace::CloseAllItems::default(), window, cx)
                .detach();
        })
    })
    .expect("the window is open");
    drop(view);
    drop(kind);
    cx.run_until_parked();
    let weak = model.downgrade();
    drop(model);
    publish(&store, vec![named_project("alpha", "Alpha 2", &[])], cx);
    assert!(
        weak.upgrade().is_none(),
        "the killed buffer's model is gone"
    );
}

#[gpui::test]
async fn stepping_the_selection_sets_the_selected_task(cx: &mut TestAppContext) {
    let store = init_test(cx);
    publish(
        &store,
        vec![named_project("alpha", "Alpha", &["write-docs", "ship-it"])],
        cx,
    );
    let (window, workspace) = open_window(cx).await;
    let view = open("alpha", &workspace, window, cx);
    view.update(cx, |view, cx| view.step(true, cx));
    let (selected, global) = cx.update(|cx| {
        (
            view.read(cx).selected_task(cx),
            bongos_work_model::SelectedTask::get(cx),
        )
    });
    assert!(selected.is_some());
    assert_eq!(global, selected);
}

#[gpui::test]
async fn an_empty_project_shows_its_name_and_the_empty_state_until_a_task_appears(
    cx: &mut TestAppContext,
) {
    let store = init_test(cx);
    publish(&store, vec![named_project("alpha", "Alpha", &[])], cx);
    let (window, workspace) = open_window(cx).await;
    let view = open("alpha", &workspace, window, cx);
    let shown = text(&view, cx);
    assert!(shown.starts_with("Alpha\n"), "{shown}");
    assert!(shown.contains("Alpha has no tasks yet"), "{shown}");
    assert!(
        shown.contains("press `C-c w n` to add the first task"),
        "{shown}"
    );

    publish(
        &store,
        vec![named_project("alpha", "Alpha", &["write-docs"])],
        cx,
    );
    let shown = text(&view, cx);
    assert!(!shown.contains("has no tasks yet"), "{shown}");
    assert!(shown.contains("write-docs"), "{shown}");
}

#[gpui::test]
async fn two_windows_share_the_active_view_and_both_update(cx: &mut TestAppContext) {
    let store = init_test(cx);
    publish(&store, vec![named_project("alpha", "Alpha", &[])], cx);
    let (window_a, workspace_a) = open_window(cx).await;
    let (window_b, workspace_b) = open_window(cx).await;
    let a = open("alpha", &workspace_a, window_a, cx);
    let b = open("alpha", &workspace_b, window_b, cx);
    assert_ne!(a.entity_id(), b.entity_id());

    cx.update(|cx| a.update(cx, |view, cx| view.show(ViewKind::Notes, cx)));
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(b.read(cx).model().read(cx).active(), ViewKind::Notes));
    assert!(text(&b, cx).contains("[Notes]"));

    cx.update(|cx| b.update(cx, |view, cx| view.show(ViewKind::Graph, cx)));
    publish(
        &store,
        vec![named_project("alpha", "Alpha", &["write-docs"])],
        cx,
    );
    assert!(text(&a, cx).contains("write-docs"));
    assert!(text(&b, cx).contains("write-docs"));
}

#[gpui::test]
async fn two_hundred_store_events_give_one_rebuild(cx: &mut TestAppContext) {
    let store = init_test(cx);
    publish(&store, vec![named_project("alpha", "Alpha", &["one"])], cx);
    let (window, workspace) = open_window(cx).await;
    let view = open("alpha", &workspace, window, cx);
    let model = cx.update(|cx| view.read(cx).model().clone());
    let before = cx.update(|cx| model.read(cx).rebuild_count());
    let tree = Arc::new(WorkTree {
        root: "/w".into(),
        projects: vec![named_project("alpha", "Alpha", &["one", "two"])],
        ..Default::default()
    });
    cx.update(|cx| {
        for _ in 0..200 {
            let tree = tree.clone();
            store.update(cx, |store, cx| store.publish_for_test(tree, cx));
        }
    });
    cx.run_until_parked();
    let after = cx.update(|cx| model.read(cx).rebuild_count());
    assert_eq!(after - before, 1);
    assert!(text(&view, cx).contains("two"));
}

#[gpui::test]
async fn five_hundred_tasks_lay_out_visible_lines_only(cx: &mut TestAppContext) {
    let store = init_test(cx);
    let names: Vec<String> = (0..500).map(|index| format!("task-{index:03}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    publish(&store, vec![named_project("alpha", "Alpha", &names)], cx);
    let (window, workspace) = open_window(cx).await;
    let view = open("alpha", &workspace, window, cx);
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.run_until_parked();
    let (lines, rendered) = visual.update(|_, cx| {
        let view = view.read(cx);
        (
            view.model().read(cx).level().lines.len(),
            view.rendered_rows(),
        )
    });
    assert!(lines >= 500, "{lines}");
    assert!(rendered > 0, "nothing was laid out");
    assert!(rendered < 100, "{rendered} rows laid out of {lines}");
}

#[gpui::test]
async fn no_id_appears_in_the_rendered_text(cx: &mut TestAppContext) {
    let store = init_test(cx);
    let project = named_project("alpha", "Alpha", &["write-docs"]);
    let mut ids = vec![UUID.to_string()];
    ids.extend(
        project
            .task
            .walk()
            .iter()
            .filter_map(|t| t.id().map(str::to_string)),
    );
    publish(&store, vec![project], cx);
    let (window, workspace) = open_window(cx).await;
    let view = open("alpha", &workspace, window, cx);
    for kind in ViewKind::ALL {
        cx.update(|cx| view.update(cx, |view, cx| view.show(kind, cx)));
        let shown = text(&view, cx);
        for id in &ids {
            assert!(!shown.contains(id.as_str()), "{id} in {shown}");
        }
    }
    let names = cx.update(|cx| {
        live::list(cx)
            .into_iter()
            .map(|r| r.name)
            .collect::<Vec<_>>()
    });
    assert!(names.iter().all(|name| !name.contains(UUID)), "{names:?}");
}

#[gpui::test]
async fn a_removed_project_says_it_no_longer_exists(cx: &mut TestAppContext) {
    let store = init_test(cx);
    publish(&store, vec![named_project("alpha", "Alpha", &["one"])], cx);
    let (window, workspace) = open_window(cx).await;
    let view = open("alpha", &workspace, window, cx);
    publish(&store, Vec::new(), cx);
    assert!(text(&view, cx).contains("This project no longer exists"));
}

fn set_repositories(entries: &[(&str, &Path)], cx: &mut TestAppContext) {
    let entries: Vec<(String, String)> = entries
        .iter()
        .map(|(name, path)| (name.to_string(), path.to_string_lossy().into_owned()))
        .collect();
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.work.get_or_insert_default().repositories = Some(
                    entries
                        .into_iter()
                        .map(|(name, path)| WorkRepositoryContent {
                            name,
                            path,
                            setup_command: None,
                            merge_is_ship: None,
                            deployments: None,
                            branch_template: None,
                            worktree_root: None,
                        })
                        .collect(),
                );
            });
        });
    });
    cx.run_until_parked();
}

fn with_repositories(mut project: Project, names: &[&str]) -> Project {
    let file = project.file.as_mut().expect("the project has a file");
    file.repositories = names.iter().map(|name| name.to_string()).collect();
    project
}

fn checkout(head: &str) -> TempDir {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join(".git")).unwrap();
    std::fs::write(dir.path().join(".git/HEAD"), head).unwrap();
    dir
}

#[gpui::test]
async fn the_repositories_view_shows_each_state_and_a_good_row_has_no_problem(
    cx: &mut TestAppContext,
) {
    let store = init_test(cx);
    let good = checkout("ref: refs/heads/main\n");
    let detached = checkout("0123456789abcdef0123456789abcdef01234567\n");
    let plain = TempDir::new().unwrap();
    let gone = plain.path().join("gone");
    set_repositories(
        &[
            ("good", good.path()),
            ("loose", detached.path()),
            ("plain", plain.path()),
            ("gone", &gone),
        ],
        cx,
    );
    publish(
        &store,
        vec![with_repositories(
            named_project("alpha", "Alpha", &["write-docs"]),
            &["good", "loose", "plain", "gone", "nopath"],
        )],
        cx,
    );
    let (window, workspace) = open_window(cx).await;
    let view = open("alpha", &workspace, window, cx);
    // Before the first probe result nothing is claimed about the repositories.
    cx.update(|cx| view.update(cx, |view, cx| view.show(ViewKind::Repositories, cx)));
    cx.run_until_parked();
    let shown = text(&view, cx);
    let line = |name: &str| {
        shown
            .lines()
            .find(|line| line.starts_with(name))
            .unwrap_or_else(|| panic!("no row {name} in {shown}"))
            .to_string()
    };
    let good_line = line("good");
    assert!(good_line.contains("main"), "{good_line}");
    assert!(
        good_line.contains(&good.path().display().to_string()),
        "{good_line}"
    );
    assert!(good_line.contains("0 worktrees"), "{good_line}");
    assert!(!good_line.contains("missing"), "{good_line}");
    assert!(!good_line.contains("not a git"), "{good_line}");
    assert!(!good_line.contains("Settings"), "{good_line}");
    assert!(line("loose").contains("detached 0123456"), "{shown}");
    assert!(
        line("plain").contains(&format!(
            "{} is not a git repository",
            plain.path().display()
        )),
        "{shown}"
    );
    assert!(
        line("gone").contains(&format!(
            "path {} is missing; fix it in Settings > Work > Repositories",
            gone.display()
        )),
        "{shown}"
    );
    assert!(line("nopath").contains("no path is known"), "{shown}");
    assert!(!shown.contains(UUID), "{shown}");
}

#[gpui::test]
async fn a_project_without_repositories_says_how_to_add_one(cx: &mut TestAppContext) {
    let store = init_test(cx);
    publish(&store, vec![named_project("alpha", "Alpha", &[])], cx);
    let (window, workspace) = open_window(cx).await;
    let view = open("alpha", &workspace, window, cx);
    cx.update(|cx| view.update(cx, |view, cx| view.show(ViewKind::Repositories, cx)));
    cx.run_until_parked();
    assert!(
        text(&view, cx).contains("no repository: press `a` to add one"),
        "{}",
        text(&view, cx)
    );
}

#[gpui::test]
async fn the_probe_runs_again_when_the_project_changes(cx: &mut TestAppContext) {
    let store = init_test(cx);
    let good = checkout("ref: refs/heads/main\n");
    set_repositories(&[("app", good.path())], cx);
    publish(&store, vec![named_project("alpha", "Alpha", &[])], cx);
    let (window, workspace) = open_window(cx).await;
    let view = open("alpha", &workspace, window, cx);
    cx.update(|cx| view.update(cx, |view, cx| view.show(ViewKind::Repositories, cx)));
    cx.run_until_parked();
    assert!(text(&view, cx).contains("no repository"));
    publish(
        &store,
        vec![with_repositories(
            named_project("alpha", "Alpha", &[]),
            &["app"],
        )],
        cx,
    );
    cx.run_until_parked();
    assert!(text(&view, cx).contains("app  "), "{}", text(&view, cx));
}

fn dispatch_in(
    view: &Entity<ProjectView>,
    action: &dyn gpui::Action,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) {
    let action = action.boxed_clone();
    cx.update_window(window, |_, window, cx| {
        let focus = view.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        window.dispatch_action(action, cx);
    })
    .expect("the window is open");
    cx.run_until_parked();
}

fn open_pick(
    workspace: &Entity<Workspace>,
    cx: &mut TestAppContext,
) -> Option<(String, Vec<String>)> {
    cx.update(|cx| bongos_work::open_pick(workspace.read(cx), cx))
}

#[gpui::test]
async fn add_offers_only_the_repositories_not_attached(cx: &mut TestAppContext) {
    let store = init_test(cx);
    let (app, lib, docs) = (
        checkout("ref: refs/heads/a\n"),
        checkout("ref: refs/heads/b\n"),
        checkout("ref: refs/heads/c\n"),
    );
    set_repositories(
        &[
            ("app", app.path()),
            ("lib", lib.path()),
            ("docs", docs.path()),
        ],
        cx,
    );
    publish(
        &store,
        vec![with_repositories(
            named_project("alpha", "Alpha", &[]),
            &["app"],
        )],
        cx,
    );
    let (window, workspace) = open_window(cx).await;
    let view = open("alpha", &workspace, window, cx);
    cx.update(|cx| view.update(cx, |view, cx| view.show(ViewKind::Repositories, cx)));
    cx.run_until_parked();
    dispatch_in(&view, &AddRepository, window, cx);
    let (_, choices) = open_pick(&workspace, cx).expect("a picker is open");
    assert_eq!(choices, ["lib", "docs", "Add a new repository..."]);
}

#[gpui::test]
async fn remove_asks_with_the_counts_and_cancel_changes_nothing(cx: &mut TestAppContext) {
    let store = init_with(cx, true);
    let app = checkout("ref: refs/heads/main\n");
    set_repositories(&[("app", app.path())], cx);
    cx.run_until_parked();
    let project = with_repositories(named_project("alpha", "Alpha", &["one", "two"]), &["app"]);
    let (worktrees, inherited) = bongos_work::repository_task_counts(&project, "app");
    assert!(inherited > 0, "the tasks inherit the repository");
    publish(&store, vec![project.clone()], cx);
    let before = cx
        .update(|cx| store.read(cx).snapshot())
        .expect("a snapshot");
    let writes = cx.update(|cx| store.read(cx).stats().writes);
    let (window, workspace) = open_window(cx).await;
    let view = open("alpha", &workspace, window, cx);
    cx.update(|cx| view.update(cx, |view, cx| view.show(ViewKind::Repositories, cx)));
    cx.run_until_parked();
    dispatch_in(&view, &RemoveRepository, window, cx);
    let (question, choices) = open_pick(&workspace, cx).expect("a question is asked");
    assert_eq!(
        question,
        bongos_work::detach_confirm_text("Alpha", "app", worktrees, inherited)
    );
    assert!(question.starts_with("Remove app from Alpha?"), "{question}");
    assert_eq!(choices, ["Remove", "Cancel"]);

    // Cancel is the second choice.
    cx.update_window(window, |_, window, cx| {
        assert!(bongos_work::answer_pick(&workspace, 1, window, cx));
    })
    .expect("the window is open");
    cx.run_until_parked();
    assert!(open_pick(&workspace, cx).is_none());
    let after = cx
        .update(|cx| store.read(cx).snapshot())
        .expect("a snapshot");
    assert!(Arc::ptr_eq(&before, &after));
    assert_eq!(cx.update(|cx| store.read(cx).stats().writes), writes);
    assert!(text(&view, cx).contains("app"));
}

const ALPHA: &str = "/w/projects/alpha";
const ONE: &str = "/w/projects/alpha/tasks/one";

/// Notes on or off, over a fake file system the window shares.
fn init_notes(cx: &mut TestAppContext, enabled: bool) -> (Entity<WorkStore>, Arc<FakeFs>) {
    let fs = FakeFs::new(cx.executor());
    let store = init_on(cx, false, fs.clone());
    cx.update(|cx| {
        NotesSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.notes.get_or_insert_default().enabled = Some(enabled);
            });
        });
        bongos_notes::counts::init(cx);
    });
    (store, fs)
}

/// The project `alpha` with the task `one`, whose ids are their slugs.
fn noted_project(pending: bool) -> Project {
    let mut project = named_project("alpha", "Alpha", &["one"]);
    project.task.walk_mut(&mut |task| {
        if let Some(file) = task.file.as_mut() {
            file.id = task.slug.clone();
        }
        if pending && task.slug == "one" {
            task.pending = Some(bongos_work_model::store::PendingMark {
                change_id: "c1".to_string(),
                label: "landing".to_string(),
                reason: None,
            });
        }
    });
    project
}

async fn write_note(fs: &FakeFs, dir: &str, name: &str, text: &str) {
    let path = Path::new(dir).join("notes").join(name);
    fs.create_dir(path.parent().unwrap()).await.unwrap();
    fs.insert_file(&path, text.as_bytes().to_vec()).await;
}

fn show_notes(view: &Entity<ProjectView>, cx: &mut TestAppContext) {
    cx.update(|cx| view.update(cx, |view, cx| view.show(ViewKind::Notes, cx)));
    cx.run_until_parked();
}

#[gpui::test]
async fn note_rows_follow_a_note_written_on_disk_with_no_key(cx: &mut TestAppContext) {
    let (store, fs) = init_notes(cx, true);
    fs.create_dir(Path::new(ALPHA)).await.unwrap();
    fs.create_dir(Path::new(ONE)).await.unwrap();
    publish(&store, vec![noted_project(false)], cx);
    let (window, workspace) = open_window(cx).await;
    let view = open("alpha", &workspace, window, cx);
    show_notes(&view, cx);
    let shown = text(&view, cx);
    assert!(shown.contains("Alpha  (0)"), "{shown}");
    assert!(shown.contains("no notes yet"), "{shown}");

    write_note(&fs, ONE, "idea.md", "# Big idea\n").await;
    cx.run_until_parked();
    let shown = text(&view, cx);
    assert!(shown.contains("one  (1)"), "{shown}");
    assert!(shown.contains("Big idea  text  "), "{shown}");
    assert!(!shown.contains("no notes yet"), "{shown}");
}

#[gpui::test]
async fn rows_show_their_age_by_the_models_clock(cx: &mut TestAppContext) {
    let (store, fs) = init_notes(cx, true);
    write_note(&fs, ALPHA, "project.md", "# Plan\n").await;
    publish(&store, vec![noted_project(false)], cx);
    let (window, workspace) = open_window(cx).await;
    let view = open("alpha", &workspace, window, cx);
    let model = cx.update(|cx| view.read(cx).model().clone());
    let later = "2099-01-01T00:00:00Z".parse().expect("a timestamp");
    cx.update(|cx| {
        model.update(cx, |model, cx| {
            model.set_clock(Rc::new(FixedClock(later)), cx)
        })
    });
    show_notes(&view, cx);
    let shown = text(&view, cx);
    let row = shown
        .lines()
        .find(|line| line.starts_with("Plan"))
        .unwrap_or_else(|| panic!("no row in {shown}"));
    assert!(row.ends_with('d'), "{row}");
    assert!(shown.contains("Alpha  (1)"), "{shown}");
}

#[gpui::test]
async fn new_note_on_a_refused_group_echoes_the_message_and_opens_no_prompt(
    cx: &mut TestAppContext,
) {
    let (store, fs) = init_notes(cx, true);
    // The task's folder is checked on the real disk before the pending mark is.
    let root = TempDir::new().unwrap();
    let mut project = noted_project(true);
    fixtures::place(&mut project.task, root.path());
    std::fs::create_dir_all(root.path().join("alpha/tasks/one")).unwrap();
    publish(&store, vec![project], cx);
    let messages = Rc::new(RefCell::new(Vec::new()));
    cx.update(|cx| {
        let messages = messages.clone();
        cx.default_global::<MinibufferRouting>()
            .set_message_hook(Some(Rc::new(move |_, _, text, _| {
                messages.borrow_mut().push(text.to_string());
                true
            })));
    });
    let (window, workspace) = open_window_on(fs.clone(), cx).await;
    let view = open("alpha", &workspace, window, cx);
    show_notes(&view, cx);
    let shown = text(&view, cx);
    assert!(shown.contains("one  (0)"), "{shown}");
    assert!(
        shown.contains("new notes wait until this task's changes land"),
        "{shown}"
    );
    // Point moves from the project's header to the refused task's header.
    dispatch_in(&view, &Next, window, cx);
    dispatch_in(&view, &NewNote, window, cx);
    assert_eq!(*messages.borrow(), [PENDING_MESSAGE.to_string()]);
    let prompt = cx.update(|cx| {
        workspace
            .read(cx)
            .active_modal::<bongos_minibuffer::SessionView>(cx)
            .is_some()
    });
    assert!(!prompt, "no prompt opens for a refused task");
}

#[gpui::test]
async fn return_opens_the_note_at_point(cx: &mut TestAppContext) {
    let (store, fs) = init_notes(cx, true);
    write_note(&fs, ALPHA, "project.md", "# Plan\n").await;
    publish(&store, vec![noted_project(false)], cx);
    let (window, workspace) = open_window_on(fs.clone(), cx).await;
    let view = open("alpha", &workspace, window, cx);
    show_notes(&view, cx);
    // The header is first; the note is the next line.
    dispatch_in(&view, &Next, window, cx);
    dispatch_in(&view, &Activate, window, cx);
    let opened = cx.update(|cx| {
        let workspace = workspace.read(cx);
        let item = workspace.active_item(cx)?;
        let path = item.project_path(cx)?;
        workspace.project().read(cx).absolute_path(&path, cx)
    });
    assert_eq!(opened, Some(Path::new(ALPHA).join("notes/project.md")));
}

#[gpui::test]
async fn the_notes_view_says_when_notes_are_off(cx: &mut TestAppContext) {
    let (store, _fs) = init_notes(cx, false);
    publish(&store, vec![noted_project(false)], cx);
    let (window, workspace) = open_window(cx).await;
    let view = open("alpha", &workspace, window, cx);
    show_notes(&view, cx);
    let shown = text(&view, cx);
    assert!(shown.contains("notes are off"), "{shown}");
    assert!(!shown.contains("no notes yet"), "{shown}");
}

fn open_list(
    filter: Option<&str>,
    workspace: &Entity<Workspace>,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) -> Entity<ProjectsList> {
    let filter = filter.map(str::to_string);
    cx.update_window(window, |_, window, cx| {
        open_projects_list(filter, workspace, window, cx)
    })
    .expect("the window is open");
    cx.run_until_parked();
    cx.update(|cx| {
        let item = workspace
            .read(cx)
            .active_item(cx)
            .expect("the list is active");
        projects_list_of(&*item, cx).expect("the active item is the projects list")
    })
}

fn list_text(list: &Entity<ProjectsList>, cx: &mut TestAppContext) -> String {
    cx.update(|cx| list.read(cx).visible_text(cx))
}

fn dispatch_list(
    list: &Entity<ProjectsList>,
    action: &dyn gpui::Action,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) {
    let action = action.boxed_clone();
    cx.update_window(window, |_, window, cx| {
        let focus = list.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        window.dispatch_action(action, cx);
    })
    .expect("the window is open");
    cx.run_until_parked();
}

fn active_project_slug(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> Option<String> {
    cx.update(|cx| {
        let item = workspace.read(cx).active_item(cx)?;
        let view = project_view_of(&*item, cx)?;
        Some(view.read(cx).model().read(cx).slug().to_string())
    })
}

fn archived(mut project: Project) -> Project {
    project.file.as_mut().expect("a project file").archived = true;
    project
}

#[gpui::test]
async fn projects_list_activate_opens_the_selected_projects_view(cx: &mut TestAppContext) {
    let store = init_test(cx);
    publish(
        &store,
        vec![
            named_project("alpha", "Alpha", &[]),
            named_project("beta", "Beta", &[]),
        ],
        cx,
    );
    let (window, workspace) = open_window(cx).await;
    let list = open_list(None, &workspace, window, cx);
    assert!(list_text(&list, cx).starts_with("Alpha"));
    dispatch_list(&list, &projects_list::Next, window, cx);
    dispatch_list(&list, &projects_list::Activate, window, cx);
    assert_eq!(active_project_slug(&workspace, cx).as_deref(), Some("beta"));
    assert_eq!(rows("Beta", cx), 1);
}

#[gpui::test]
async fn projects_list_is_one_buffer_however_often_it_is_opened(cx: &mut TestAppContext) {
    let store = init_test(cx);
    publish(&store, vec![named_project("alpha", "Alpha", &[])], cx);
    let (window, workspace) = open_window(cx).await;
    let first = open_list(None, &workspace, window, cx);
    let second = open_list(None, &workspace, window, cx);
    assert_eq!(first.entity_id(), second.entity_id());
    let count = cx.update(|cx| {
        live::list(cx)
            .into_iter()
            .filter(|row| row.name == "*Projects*")
            .count()
    });
    assert_eq!(count, 1);
}

#[gpui::test]
async fn the_project_made_by_new_lands_on_its_view(cx: &mut TestAppContext) {
    let store = init_test(cx);
    publish(&store, vec![named_project("alpha", "Alpha", &[])], cx);
    let (window, workspace) = open_window(cx).await;
    open_list(None, &workspace, window, cx);
    publish(
        &store,
        vec![
            named_project("alpha", "Alpha", &[]),
            named_project("gamma", "Gamma", &[]),
        ],
        cx,
    );
    let created = bongos_work::ProjectRef {
        slug: "gamma".into(),
        title: "Gamma".into(),
        notes_dir: "/w/projects/gamma/notes".into(),
    };
    cx.update_window(window, |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            crate::list::open_created(created, workspace, window, cx)
        })
    })
    .expect("the window is open");
    cx.run_until_parked();
    assert_eq!(
        active_project_slug(&workspace, cx).as_deref(),
        Some("gamma")
    );
}

#[gpui::test]
async fn archiving_a_project_hides_its_row_until_archived_rows_are_shown(cx: &mut TestAppContext) {
    let store = init_test(cx);
    let alpha = named_project("alpha", "Alpha", &[]);
    publish(
        &store,
        vec![alpha.clone(), named_project("beta", "Beta", &[])],
        cx,
    );
    let tree = cx
        .update(|cx| store.read(cx).snapshot())
        .expect("a snapshot");
    // The command the key runs changes the project's file to archived.
    let change = crate::list::archive_command("alpha".into(), true)(
        &tree,
        &bongos_work_model::commands::Context::new("test", bongos_work_model::now()),
    )
    .expect("the project can be archived");
    assert!(!change.writes.is_empty());

    let (window, workspace) = open_window(cx).await;
    let list = open_list(None, &workspace, window, cx);
    // The store is off in tests: the key reports it, and the tree stays as it is.
    dispatch_list(&list, &projects_list::Archive, window, cx);
    assert!(list_text(&list, cx).contains("Alpha"));

    publish(
        &store,
        vec![archived(alpha), named_project("beta", "Beta", &[])],
        cx,
    );
    assert_eq!(list_text(&list, cx), "Beta  0/0");
    dispatch_list(&list, &projects_list::ToggleArchived, window, cx);
    let shown = list_text(&list, cx);
    assert!(shown.contains("Alpha  archived"), "{shown}");
    dispatch_list(&list, &projects_list::ToggleArchived, window, cx);
    assert_eq!(list_text(&list, cx), "Beta  0/0");
}

#[gpui::test]
async fn open_from_picker_carries_the_pickers_text_into_the_list_filter(cx: &mut TestAppContext) {
    let store = init_test(cx);
    cx.update(bongos_minibuffer::init);
    publish(
        &store,
        vec![
            named_project("alpha", "Alpha", &[]),
            named_project("beta", "Beta", &[]),
        ],
        cx,
    );
    // Workspace actions are handled by the multi-workspace root.
    let fs = FakeFs::new(cx.executor());
    let project = WorkspaceProject::test(fs, None, cx).await;
    let multi =
        cx.add_window(|window, cx| workspace::MultiWorkspace::test_new(project, window, cx));
    let workspace = multi
        .read_with(cx, |multi, _| multi.workspace().clone())
        .expect("the window holds a workspace");
    let window: AnyWindowHandle = multi.into();
    let list = open_list(None, &workspace, window, cx);
    dispatch_list(&list, &bongos_work::project::Open, window, cx);
    let handle = cx
        .update(|cx| crate::list::open_picker_handle(cx))
        .expect("the picker is open");
    cx.update_window(window, |_, window, cx| handle.set_input("bet", window, cx))
        .expect("the window is open");
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        window.dispatch_action(Box::new(projects_list::OpenFromPicker), cx);
    })
    .expect("the window is open");
    cx.run_until_parked();
    assert!(!handle.is_open());
    let list = cx.update(|cx| {
        let item = workspace.read(cx).active_item(cx).expect("an active item");
        projects_list_of(&*item, cx).expect("the list is active")
    });
    assert_eq!(
        cx.update(|cx| list.read(cx).model().read(cx).filter().to_string()),
        "bet"
    );
    assert_eq!(list_text(&list, cx), "Beta  0/0");
}

/// A store that is on, once its own first load (of an empty root) is done, so the trees tests
/// publish are not replaced by it.
fn init_loaded(cx: &mut TestAppContext) -> Entity<WorkStore> {
    let store = init_with(cx, true);
    cx.run_until_parked();
    assert!(
        cx.update(|cx| store.read(cx).snapshot().is_some()),
        "the first load is done"
    );
    store
}

/// A project whose top task has the id `top-<slug>`.
fn top_project(slug: &str, title: &str) -> Project {
    let mut project = named_project(slug, title, &["one"]);
    fixtures::file_mut(&mut project.task).id = format!("top-{slug}");
    project
}

/// A window as the app opens one: a multi-workspace holding one workspace with no folder.
async fn open_multi(
    cx: &mut TestAppContext,
) -> (
    gpui::WindowHandle<workspace::MultiWorkspace>,
    AnyWindowHandle,
    Entity<Workspace>,
) {
    let project = WorkspaceProject::test(FakeFs::new(cx.executor()), None, cx).await;
    let multi =
        cx.add_window(|window, cx| workspace::MultiWorkspace::test_new(project, window, cx));
    let workspace = multi
        .read_with(cx, |multi, _| multi.workspace().clone())
        .expect("the window holds a workspace");
    (multi, multi.into(), workspace)
}

fn workspace_count(
    multi: gpui::WindowHandle<workspace::MultiWorkspace>,
    cx: &TestAppContext,
) -> usize {
    multi
        .read_with(cx, |multi, _| multi.workspaces().count())
        .expect("the window is open")
}

fn root_count(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> usize {
    cx.update(|cx| workspace.read(cx).root_paths(cx).len())
}

/// Dispatches `action` from the active pane of `workspace`.
fn dispatch_from_pane(
    action: Box<dyn gpui::Action>,
    workspace: &Entity<Workspace>,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) {
    cx.update_window(window, |_, window, cx| {
        let focus = workspace.read(cx).active_pane().read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        window.dispatch_action(action, cx);
    })
    .expect("the window is open");
    cx.run_until_parked();
}

fn focus_task_in(
    id: &str,
    workspace: &Entity<Workspace>,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) {
    cx.update_window(window, |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            bongos_work::focus_task(id, workspace, window, cx)
        })
    })
    .expect("the window is open");
    cx.run_until_parked();
}

fn has_work_toast(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> bool {
    cx.update(|cx| {
        workspace.read(cx).notification_ids().contains(
            &workspace::notifications::NotificationId::unique::<bongos_work::WorkToast>(),
        )
    })
}

#[gpui::test]
async fn project_focus_is_the_open_picker_and_lands_on_the_view(cx: &mut TestAppContext) {
    let store = init_loaded(cx);
    cx.update(bongos_minibuffer::init);
    publish(
        &store,
        vec![top_project("alpha", "Alpha"), top_project("beta", "Beta")],
        cx,
    );
    let (multi, window, workspace) = open_multi(cx).await;
    dispatch_from_pane(
        Box::new(bongos_work::project::Focus),
        &workspace,
        window,
        cx,
    );
    let handle = cx
        .update(|cx| crate::list::open_picker_handle(cx))
        .expect("project: focus opens the project: open picker");
    assert!(handle.is_open());
    cx.update_window(window, |_, window, cx| handle.set_input("beta", window, cx))
        .expect("the window is open");
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        let confirm = cx
            .build_action("minibuffer::Confirm", None)
            .expect("the confirm action exists");
        window.dispatch_action(confirm, cx);
    })
    .expect("the window is open");
    cx.run_until_parked();
    assert_eq!(active_project_slug(&workspace, cx).as_deref(), Some("beta"));
    assert_eq!(workspace_count(multi, cx), 1, "no workspace opened");
    assert_eq!(root_count(&workspace, cx), 0, "no folder opened");
}

#[gpui::test]
async fn focusing_a_project_top_shows_its_view_and_opens_no_workspace(cx: &mut TestAppContext) {
    let store = init_loaded(cx);
    publish(&store, vec![top_project("alpha", "Alpha")], cx);
    let (multi, window, workspace) = open_multi(cx).await;
    focus_task_in("top-alpha", &workspace, window, cx);
    assert_eq!(
        active_project_slug(&workspace, cx).as_deref(),
        Some("alpha")
    );
    assert_eq!(rows("Alpha", cx), 1);
    assert_eq!(workspace_count(multi, cx), 1, "no workspace opened");
    assert_eq!(
        root_count(&workspace, cx),
        0,
        "the bare project directory never opens"
    );
    assert!(!has_work_toast(&workspace, cx), "nothing went wrong");
}

#[gpui::test]
async fn focusing_a_project_top_from_two_windows_shows_the_one_buffer_in_each(
    cx: &mut TestAppContext,
) {
    let store = init_loaded(cx);
    publish(&store, vec![top_project("alpha", "Alpha")], cx);
    let (one, one_window, one_workspace) = open_multi(cx).await;
    let (two, two_window, two_workspace) = open_multi(cx).await;
    focus_task_in("top-alpha", &one_workspace, one_window, cx);
    focus_task_in("top-alpha", &two_workspace, two_window, cx);
    let view_of = |workspace: &Entity<Workspace>, cx: &mut TestAppContext| {
        cx.update(|cx| {
            let item = workspace.read(cx).active_item(cx).expect("an active item");
            project_view_of(&*item, cx).expect("the project view is active")
        })
    };
    let first = view_of(&one_workspace, cx);
    let second = view_of(&two_workspace, cx);
    assert_ne!(
        first.entity_id(),
        second.entity_id(),
        "a view in each window"
    );
    let (first_model, second_model) = cx.update(|cx| {
        (
            first.read(cx).model().entity_id(),
            second.read(cx).model().entity_id(),
        )
    });
    assert_eq!(first_model, second_model, "one buffer behind both");
    assert_eq!(rows("Alpha", cx), 1);
    assert_eq!(workspace_count(one, cx), 1);
    assert_eq!(workspace_count(two, cx), 1);
}

#[gpui::test]
async fn project_focus_with_no_projects_says_so_and_opens_nothing(cx: &mut TestAppContext) {
    let store = init_loaded(cx);
    cx.update(bongos_minibuffer::init);
    let messages = Rc::new(RefCell::new(Vec::new()));
    cx.update(|cx| {
        let messages = messages.clone();
        cx.default_global::<MinibufferRouting>()
            .set_message_hook(Some(Rc::new(move |_, _, text, _| {
                messages.borrow_mut().push(text.to_string());
                true
            })));
    });
    publish(&store, Vec::new(), cx);
    let (multi, window, workspace) = open_multi(cx).await;
    dispatch_from_pane(
        Box::new(bongos_work::project::Focus),
        &workspace,
        window,
        cx,
    );
    assert!(
        cx.update(|cx| crate::list::open_picker_handle(cx))
            .is_none()
    );
    assert_eq!(*messages.borrow(), [crate::list::NO_OPEN_PROJECTS]);
    assert_eq!(workspace_count(multi, cx), 1);
    assert!(cx.update(|cx| workspace.read(cx).active_item(cx)).is_none());
}

#[gpui::test]
async fn project_focus_without_a_loaded_tree_says_why(cx: &mut TestAppContext) {
    // The store is off and has no snapshot: the toast every work command shows.
    init_test(cx);
    cx.update(bongos_minibuffer::init);
    let (multi, window, workspace) = open_multi(cx).await;
    dispatch_from_pane(
        Box::new(bongos_work::project::Focus),
        &workspace,
        window,
        cx,
    );
    assert!(
        cx.update(|cx| crate::list::open_picker_handle(cx))
            .is_none()
    );
    assert!(has_work_toast(&workspace, cx));
    assert_eq!(workspace_count(multi, cx), 1);
}

/// A project "alpha" shown in a store whose record of locations is in a temporary folder, with its
/// folders made there.
struct Recorded {
    store: Entity<WorkStore>,
    location: bongos_project_repo::Location,
    record: std::path::PathBuf,
    _temp: TempDir,
}

impl Recorded {
    /// Writes the project to the record of locations.
    fn record(&self) {
        bongos_project_repo::RepositoryLocations::load(&self.record)
            .unwrap()
            .record(self.location.clone())
            .unwrap();
    }

    /// Shows the project in the store's tree, once the store has made its first load (which would
    /// replace the tree).
    async fn publish(&self, cx: &mut TestAppContext) {
        let store = self.store.clone();
        wait_for(cx, "the first load of the store", |cx| {
            cx.update(|cx| store.read(cx).stats().loads) > 0
        })
        .await;
        let mut project = named_project("alpha", "Alpha", &["one"]);
        project.task.dir = self.location.folder.clone();
        let tree = Arc::new(WorkTree {
            root: "/w".into(),
            projects: vec![project],
            ..Default::default()
        });
        cx.update(|cx| {
            self.store
                .update(cx, |store, cx| store.publish_for_test(tree, cx))
        });
        cx.run_until_parked();
    }
}

// Blocking is fine here: the fixture is made before the test starts its steps.
#[allow(clippy::disallowed_methods)]
fn init_git(dir: &Path) {
    let status = std::process::Command::new("git")
        .args(["init", "--quiet"])
        .arg(dir)
        .status()
        .expect("git runs");
    assert!(status.success());
}

fn init_recorded(cx: &mut TestAppContext) -> Recorded {
    let temp = TempDir::new().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let dirs = WorkDirs {
        locations: Some(base.join("record.toml")),
        ..WorkDirs::for_test("/w")
    };
    let record = dirs.locations.clone().expect("a record path");
    let store = init_dirs(cx, true, FakeFs::new(cx.executor()), dirs);
    let folder = base.join("alpha");
    let part = |name: &str| {
        let path = folder.join(name);
        std::fs::create_dir_all(&path).unwrap();
        path
    };
    let repository = part("repository");
    // The removal prunes the working copies out of the repository, which needs a real one.
    init_git(&repository);
    let location = bongos_project_repo::Location {
        id: UUID.to_string(),
        repository,
        working_copies: part("working-copies"),
        state: part("state"),
        files: part("files"),
        folder,
        remote: None,
        converted_from: None,
    };
    Recorded {
        store,
        location,
        record,
        _temp: temp,
    }
}

async fn wait_for(cx: &mut TestAppContext, what: &str, done: impl Fn(&mut TestAppContext) -> bool) {
    for _ in 0..200 {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        cx.executor()
            .timer(std::time::Duration::from_millis(50))
            .await;
    }
    panic!("timed out waiting for {what}");
}

fn recorded(record: &Path, cx: &mut TestAppContext) -> bool {
    let _ = cx;
    bongos_project_repo::RepositoryLocations::load(record)
        .unwrap()
        .location(UUID)
        .is_some()
}

/// Dispatches `RemoveProject` on the view of alpha, waits for the list of the removal, and picks
/// Remove.
async fn remove_shown(
    view: &Entity<ProjectView>,
    workspace: &Entity<Workspace>,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) -> String {
    dispatch_in(view, &RemoveProject, window, cx);
    wait_for(cx, "the list of the removal", |cx| {
        open_pick(workspace, cx)
            .is_some_and(|(_, choices)| choices.first().is_some_and(|c| c == "Cancel"))
    })
    .await;
    let (question, choices) = open_pick(workspace, cx).expect("the list is open");
    let remove = choices
        .iter()
        .position(|choice| choice == "Remove")
        .unwrap();
    cx.update_window(window, |_, window, cx| {
        assert!(bongos_work::answer_pick(workspace, remove, window, cx));
    })
    .expect("the window is open");
    question
}

#[gpui::test]
async fn the_remove_action_removes_the_project_the_view_shows(cx: &mut TestAppContext) {
    let shown = init_recorded(cx);
    let (window, workspace) = open_window(cx).await;
    shown.publish(cx).await;
    let view = open("alpha", &workspace, window, cx);
    shown.record();
    let question = remove_shown(&view, &workspace, window, cx).await;
    assert!(question.starts_with("Remove "), "{question}");
    assert!(question.contains(UUID), "{question}");
    wait_for(cx, "the record to forget the project", |cx| {
        !recorded(&shown.record, cx)
    })
    .await;
    assert!(!shown.location.state.exists());
}

fn active_is_project_view(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> bool {
    cx.update(|cx| {
        workspace
            .read(cx)
            .active_item(cx)
            .is_some_and(|item| project_view_of(&*item, cx).is_some())
    })
}

#[gpui::test]
async fn the_view_closes_after_the_project_is_removed(cx: &mut TestAppContext) {
    let shown = init_recorded(cx);
    let (window, workspace) = open_window(cx).await;
    shown.publish(cx).await;
    let view = open("alpha", &workspace, window, cx);
    assert!(active_is_project_view(&workspace, cx));
    shown.record();
    remove_shown(&view, &workspace, window, cx).await;
    wait_for(cx, "the view to close", |cx| {
        !cx.update(|cx| {
            live::list(cx)
                .iter()
                .any(|row| row.name.starts_with("alpha"))
        })
    })
    .await;
    assert!(!cx.update(|cx| {
        workspace.read(cx).panes().iter().any(|pane| {
            pane.read(cx)
                .items()
                .any(|item| project_view_of(&**item, cx).is_some())
        })
    }));
    let _ = &shown.store;
}

#[test]
fn no_default_keymap_binds_remove_project() {
    for (name, text) in [
        (
            "specific-overrides.json",
            include_str!("../../../assets/keymaps/specific-overrides.json"),
        ),
        (
            "specific-overrides-macos.json",
            include_str!("../../../assets/keymaps/specific-overrides-macos.json"),
        ),
        (
            "default-linux.json",
            include_str!("../../../assets/keymaps/default-linux.json"),
        ),
        (
            "default-macos.json",
            include_str!("../../../assets/keymaps/default-macos.json"),
        ),
        (
            "default-windows.json",
            include_str!("../../../assets/keymaps/default-windows.json"),
        ),
    ] {
        assert!(
            !text.contains("project_view::RemoveProject"),
            "{name} binds project_view::RemoveProject"
        );
    }
}

#[test]
fn expand_home_trims_and_collapses_the_slashes_after_the_tilde() {
    use crate::view::expand_home_in;
    let home = Path::new("/home/someone");
    assert_eq!(expand_home_in("  ~  ", home), home);
    assert_eq!(expand_home_in(" ~/code/app ", home), home.join("code/app"));
    assert_eq!(expand_home_in("~///code/app", home), home.join("code/app"));
    assert_eq!(expand_home_in("~user/code", home), Path::new("~user/code"));
    assert_eq!(expand_home_in(" /abs/path ", home), Path::new("/abs/path"));
}
