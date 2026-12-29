//! `create_quick` and `project: set up`, driven in a workspace over a temporary Work tree with the
//! real file system, as in `command_tests`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use bongos_work_model::Status;
use bongos_work_model::commands::{self as model, NewProject};
use bongos_work_model::fixtures::{self, file_mut, leaf};
use bongos_work_model::layout;
use bongos_work_model::store::Task;
use gpui::{UpdateGlobal as _, VisualTestContext};
use settings::SettingsStore;

use crate::command_tests::{Harness, Input, dispatch, harness};
use crate::commands::{LastWorkToast, queue};
use crate::projects::{
    ProjectRef, create_quick, detach_confirm_text, repository_task_counts, wait_for_project,
};

pub(crate) fn quick(
    harness: &Harness,
    cx: &mut VisualTestContext,
    title: &str,
) -> gpui::Task<anyhow::Result<ProjectRef>> {
    let title = title.to_string();
    harness.workspace.update_in(cx, |workspace, window, cx| {
        create_quick(title, workspace, window, cx)
    })
}

/// Every file and directory under `dir`, with the bytes of each file.
fn contents(dir: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut found = BTreeMap::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).unwrap() {
            let path = entry.unwrap().path();
            let relative = path.strip_prefix(dir).unwrap().to_path_buf();
            if path.is_dir() {
                found.insert(relative, None);
                pending.push(path);
            } else {
                found.insert(relative, Some(std::fs::read(&path).unwrap()));
            }
        }
    }
    found
}

fn last_toast(cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|_, cx| {
        cx.try_global::<LastWorkToast>()
            .map(|toast| toast.0.clone())
    })
}

/// Turns project repositories on, with project folders going under `projects` and, when given,
/// the state part of each at `state`.
pub(crate) fn enable_repositories(
    cx: &mut VisualTestContext,
    projects: &Path,
    state: Option<String>,
) {
    let projects = projects.to_string_lossy().to_string();
    cx.update(|_, cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                let settings = content.project_repository.get_or_insert_default();
                settings.enabled = Some(true);
                settings.projects_dir = Some(projects);
                if let Some(state) = state {
                    settings.layout.get_or_insert_default().state = Some(state);
                }
            });
        });
    });
    cx.run_until_parked();
}

pub(crate) fn projects_folder(harness: &Harness) -> PathBuf {
    harness.root.with_file_name("central-projects")
}

fn assert_shown(harness: &Harness, cx: &mut VisualTestContext, project: &ProjectRef) {
    let tree = harness.tree(cx);
    let shown = tree
        .projects
        .iter()
        .find(|shown| shown.slug == project.slug)
        .unwrap_or_else(|| panic!("{} is not in the tree", project.slug));
    assert_eq!(shown.task.dir.join(layout::NOTES_DIR), project.notes_dir);
    assert!(shown.task.dir.is_dir());
}

#[gpui::test]
async fn create_quick_makes_an_old_format_project_listed_like_any_other(
    cx: &mut gpui::TestAppContext,
) {
    let (harness, cx) = harness(cx, true, false).await;
    let project = quick(&harness, cx, "project-1").await.unwrap();
    assert_eq!(project.slug, "project-1");
    assert_eq!(project.title, "project-1");
    assert_eq!(
        project.notes_dir,
        layout::project_dir(&harness.root, "project-1").join(layout::NOTES_DIR)
    );
    assert_shown(&harness, cx, &project);
    assert_eq!(harness.tree(cx).projects.len(), 1);

    dispatch(cx, "project::OpenFolder");
    assert_eq!(harness.choices(cx), ["project-1 (project-1)"]);
    cx.dispatch_action(menu::Cancel);
    cx.run_until_parked();
}

#[gpui::test]
async fn create_quick_makes_a_project_repository_while_they_are_on(cx: &mut gpui::TestAppContext) {
    let (harness, cx) = harness(cx, true, false).await;
    let projects = projects_folder(&harness);
    enable_repositories(cx, &projects, None);
    let project = quick(&harness, cx, "project-1").await.unwrap();
    assert_eq!(project.title, "project-1");
    assert!(projects.join("project-1").join("repository").is_dir());
    assert_shown(&harness, cx, &project);
    assert_eq!(harness.tree(cx).projects.len(), 1);
}

#[gpui::test]
async fn create_quick_refuses_a_title_a_project_has(cx: &mut gpui::TestAppContext) {
    let (harness, cx) = harness(cx, true, false).await;
    quick(&harness, cx, "Billing").await.unwrap();
    let before = contents(&harness.root);
    let writes = harness.writes(cx);

    let error = quick(&harness, cx, "billing").await.unwrap_err();
    assert!(error.to_string().contains("already exists"), "{error:#}");
    assert_eq!(harness.writes(cx), writes);
    assert_eq!(contents(&harness.root), before);
    assert_eq!(harness.tree(cx).projects.len(), 1);
}

#[gpui::test]
async fn create_quick_refuses_a_title_whose_slug_a_project_has(cx: &mut gpui::TestAppContext) {
    let (harness, cx) = harness(cx, true, false).await;
    quick(&harness, cx, "Big Plan").await.unwrap();
    let before = contents(&harness.root);
    let writes = harness.writes(cx);

    // A different title that makes the same slug.
    let error = quick(&harness, cx, "big-plan").await.unwrap_err();
    assert!(error.to_string().contains("already exists"), "{error:#}");
    assert!(error.to_string().contains("big-plan"), "{error:#}");
    assert_eq!(harness.writes(cx), writes);
    assert_eq!(contents(&harness.root), before);
    assert_eq!(harness.tree(cx).projects.len(), 1);
}

#[gpui::test]
async fn a_failed_create_leaves_no_folder_and_returns_the_error(cx: &mut gpui::TestAppContext) {
    let (harness, cx) = harness(cx, true, false).await;
    let projects = projects_folder(&harness);
    std::fs::create_dir_all(&projects).unwrap();
    // The state part is asked for under a plain file, so the create fails after it made the
    // project folder and its first parts.
    std::fs::write(projects.join("blocker"), "not a folder").unwrap();
    enable_repositories(cx, &projects, Some("{folder}/../blocker/state".to_string()));

    let error = quick(&harness, cx, "project-1").await.unwrap_err();
    assert!(error.to_string().contains("creating"), "{error:#}");
    assert!(!projects.join("project-1").exists());
    assert_eq!(
        std::fs::read_to_string(projects.join("blocker")).unwrap(),
        "not a folder"
    );
    assert!(harness.tree(cx).projects.is_empty());
}

#[gpui::test]
async fn a_name_taken_after_the_check_is_refused_by_the_create(cx: &mut gpui::TestAppContext) {
    let (harness, cx) = harness(cx, true, false).await;
    let (other, quick_task) = harness.workspace.update_in(cx, |workspace, window, cx| {
        // Queued first, so it is written after `create_quick` checked the tree and before its
        // own write runs.
        let other = queue(workspace, window, cx, |tree, ctx| {
            model::project_new(
                tree,
                ctx,
                NewProject {
                    title: "project-1".to_string(),
                    ..NewProject::default()
                },
            )
        })
        .unwrap();
        let quick_task = create_quick("project-1".to_string(), workspace, window, cx);
        (other, quick_task)
    });
    let other = other.await.unwrap();
    let error = quick_task.await.unwrap_err();
    assert!(error.to_string().contains("already exists"), "{error:#}");

    let tree = harness.tree(cx);
    assert_eq!(tree.projects.len(), 1);
    assert_eq!(tree.projects[0].task.dir, other.dir);
    let history = &tree.projects[0].task.file.as_ref().unwrap().history;
    assert_eq!(history.len(), 1, "{history:?}");
}

#[gpui::test]
async fn set_up_twice_leaves_one_project_and_its_notes_as_they_were(cx: &mut gpui::TestAppContext) {
    let (harness, cx) = harness(cx, true, false).await;

    // A set-up that fails writes nothing.
    dispatch(cx, "project::SetUp");
    assert_eq!(last_toast(cx).as_deref(), Some("There is no project"));
    assert_eq!(harness.writes(cx), 0);
    assert!(!layout::project_dir(&harness.root, "project-1").exists());

    let project = quick(&harness, cx, "project-1").await.unwrap();
    std::fs::create_dir_all(&project.notes_dir).unwrap();
    std::fs::write(project.notes_dir.join("plan.md"), b"keep\0these bytes\n").unwrap();
    let dir = layout::project_dir(&harness.root, "project-1");
    let before = contents(&dir);
    let writes = harness.writes(cx);

    for _ in 0..2 {
        harness.clear_toasts(cx);
        harness
            .run(cx, "project::SetUp", &[Input::Pick("project-1")])
            .await;
        assert_eq!(
            last_toast(cx).as_deref(),
            Some("Project project-1 has nothing more to set up")
        );
    }
    // Cancelled at the picker.
    dispatch(cx, "project::SetUp");
    cx.dispatch_action(menu::Cancel);
    cx.run_until_parked();

    assert_eq!(harness.writes(cx), writes);
    assert_eq!(harness.tree(cx).projects.len(), 1);
    assert_eq!(contents(&dir), before);
}

#[gpui::test]
async fn a_wait_for_a_project_ends_with_an_error_when_work_is_turned_off(
    cx: &mut gpui::TestAppContext,
) {
    let (harness, cx) = harness(cx, true, false).await;
    let waiting = harness.workspace.update_in(cx, |_, _, cx| {
        cx.spawn(async move |_, cx| wait_for_project(cx, |_| false).await)
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.work.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    let error = waiting.await.unwrap_err();
    assert!(error.to_string().contains("Work is off"), "{error:#}");
}

#[gpui::test]
async fn create_quick_refuses_a_folder_a_project_repository_has(cx: &mut gpui::TestAppContext) {
    let (harness, cx) = harness(cx, true, false).await;
    let projects = projects_folder(&harness);
    enable_repositories(cx, &projects, None);
    std::fs::create_dir_all(projects.join("taken")).unwrap();
    let before = contents(&projects);

    let error = quick(&harness, cx, "taken").await.unwrap_err();
    assert!(!error.to_string().is_empty());
    assert_eq!(contents(&projects), before);
    assert!(harness.tree(cx).projects.is_empty());
}

#[gpui::test]
async fn set_up_with_one_project_and_no_focus_offers_it_and_writes_nothing(
    cx: &mut gpui::TestAppContext,
) {
    let (harness, cx) = harness(cx, true, false).await;
    quick(&harness, cx, "project-1").await.unwrap();
    let writes = harness.writes(cx);
    harness.clear_toasts(cx);
    dispatch(cx, "project::SetUp");
    assert_eq!(harness.choices(cx), ["project-1 (project-1)"]);
    cx.dispatch_action(menu::Cancel);
    cx.run_until_parked();
    assert_eq!(harness.writes(cx), writes);
    assert_eq!(harness.tree(cx).projects.len(), 1);
}

fn naming(repository: Option<&str>, repositories: &[&str], worktree: Option<&str>) -> Task {
    let mut task = leaf("t", Status::Open);
    let file = file_mut(&mut task);
    file.repository = repository.map(str::to_string);
    file.repositories = repositories.iter().map(|name| name.to_string()).collect();
    file.worktree = worktree.map(str::to_string);
    task
}

#[test]
fn repository_task_counts_split_worktrees_from_inheriting_tasks() {
    let mut project = fixtures::project(
        "p",
        vec![
            naming(Some("app"), &[], Some("w1")),
            naming(None, &["lib", "app"], Some("w2")),
            naming(Some("app"), &[], None),
            naming(Some("lib"), &[], Some("w3")),
            naming(None, &[], None),
            naming(None, &[], Some("w4")),
        ],
    );
    project.file.as_mut().unwrap().repositories = vec!["app".to_string(), "lib".to_string()];
    // The top group names nothing, so it inherits too.
    // An inheriting task with a worktree counts under both.
    assert_eq!(repository_task_counts(&project, "app"), (3, 3));
    assert_eq!(repository_task_counts(&project, "lib"), (3, 3));
    // A repository the project does not list is inherited by nobody.
    assert_eq!(repository_task_counts(&project, "docs"), (0, 0));
}

#[test]
fn detach_confirm_text_counts_tasks() {
    assert_eq!(
        detach_confirm_text("invoicing", "app", 3, 0),
        "Remove app from invoicing? 3 tasks have worktrees there; they keep them. Files are not deleted."
    );
    assert_eq!(
        detach_confirm_text("invoicing", "app", 1, 0),
        "Remove app from invoicing? 1 task has a worktree there; it keeps it. Files are not deleted."
    );
    assert_eq!(
        detach_confirm_text("invoicing", "app", 0, 0),
        "Remove app from invoicing? Files are not deleted."
    );
    assert_eq!(
        detach_confirm_text("invoicing", "app", 0, 2),
        "Remove app from invoicing? 2 tasks inherit it from the project. Files are not deleted."
    );
    assert_eq!(
        detach_confirm_text("invoicing", "app", 2, 1),
        "Remove app from invoicing? 2 tasks have worktrees there; they keep them. 1 task inherits it from the project. Files are not deleted."
    );
}
