//! Closing a project in this window: the engine stops serving it and lets its writer go, a
//! reopen serves it again, and the windows drop what they show under its folders (items without
//! saving, worktrees, the focus on one of its tasks, its recent workspaces).

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use bongos_project_repo::{Location, MachineRecordSource as _, OpenError, StateStore, is_within};
use editor::Editor;
use gpui::VisualTestContext;
use tempfile::TempDir;
use util::path_list::PathList;
use workspace::{OpenOptions, WorkspaceDb};

use crate::command_tests::{Harness, dispatch, harness, wait_until};
use crate::projects_tests::{enable_repositories, projects_folder, quick};
use crate::recent_records::RecentWorkspaces;
use crate::store_tests::canonical;
use crate::{
    Focus, OpenProjectRepos, OpenedProject, ProjectOpening, close_paths, close_project,
    reopen_project,
};

/// The location of the open project repository whose folder holds `inside`.
fn location_of(inside: &Path, cx: &mut VisualTestContext) -> Location {
    cx.update(|_, cx| {
        OpenProjectRepos::listed(cx)
            .into_iter()
            .map(|loaded| loaded.repo().location().clone())
            .find(|location| is_within(inside, &location.folder))
            .expect("the project is open")
    })
}

fn shows(harness: &Harness, cx: &mut VisualTestContext, slug: &str) -> bool {
    harness
        .store
        .read_with(cx, |store, _| store.snapshot())
        .is_some_and(|tree| tree.projects.iter().any(|project| project.slug == slug))
}

/// A store with project repositories on and the open projects `billing` and `payroll`.
async fn two_projects(
    cx: &mut gpui::TestAppContext,
) -> (Harness, &mut VisualTestContext, Location) {
    let (harness, cx) = harness(cx, true, false).await;
    enable_repositories(cx, &projects_folder(&harness), None);
    let billing = quick(&harness, cx, "billing").await.unwrap();
    quick(&harness, cx, "payroll").await.unwrap();
    let location = location_of(&billing.notes_dir, cx);
    (harness, cx, location)
}

async fn close(id: &str, cx: &mut VisualTestContext) -> Option<Location> {
    let id = id.to_string();
    cx.update(|_, cx| close_project(&id, cx))
        .await
        .unwrap()
        .location
}

#[gpui::test]
async fn a_closed_project_leaves_the_store_and_the_pickers(cx: &mut gpui::TestAppContext) {
    let (harness, cx, location) = two_projects(cx).await;
    assert!(shows(&harness, cx, "billing"));

    let closed = close(&location.id, cx).await.expect("billing was open");
    assert_eq!(closed.id, location.id);
    wait_until(cx, "billing to leave the store", |cx| {
        !shows(&harness, cx, "billing")
    })
    .await;
    assert!(shows(&harness, cx, "payroll"), "the other project stays");
    let open = cx.update(|_, cx| OpenProjectRepos::listed(cx));
    assert!(
        open.iter()
            .all(|loaded| loaded.repo().location().id != location.id)
    );

    dispatch(cx, "project::OpenFolder");
    let choices = harness.choices(cx);
    assert!(
        choices.iter().all(|choice| !choice.contains("billing")),
        "{choices:?}"
    );
    assert!(
        choices.iter().any(|choice| choice.contains("payroll")),
        "{choices:?}"
    );
    cx.dispatch_action(menu::Cancel);
    cx.run_until_parked();
}

#[gpui::test]
async fn the_host_lock_is_free_after_a_close(cx: &mut gpui::TestAppContext) {
    let (_harness, cx, location) = two_projects(cx).await;
    assert!(matches!(
        StateStore::open_writer_with_hooks(&location, &bongos_project_repo::StateApplyHooks::new()),
        Err(OpenError::HeldBy { .. })
    ));

    close(&location.id, cx).await.expect("billing was open");
    let next =
        StateStore::open_writer_with_hooks(&location, &bongos_project_repo::StateApplyHooks::new());
    assert!(
        next.is_ok(),
        "another writer takes the lock after the close"
    );
}

#[gpui::test]
async fn the_closed_hook_runs_while_the_writer_is_still_held(cx: &mut gpui::TestAppContext) {
    let (_harness, cx, location) = two_projects(cx).await;
    let seen: Rc<RefCell<Vec<(String, bool)>>> = Rc::default();
    let record = seen.clone();
    let hook_location = location.clone();
    cx.update(|_, cx| {
        let opener = |location: &Location| -> anyhow::Result<OpenedProject> {
            Ok(OpenedProject::Writer(Arc::new(
                StateStore::open_writer_with_hooks(
                    location,
                    &bongos_project_repo::StateApplyHooks::new(),
                )?,
            )))
        };
        ProjectOpening::install(Arc::new(opener), None, cx);
        ProjectOpening::install_closed(
            Rc::new(move |id: &str, _cx: &mut gpui::App| {
                let held = matches!(
                    StateStore::open_writer_with_hooks(
                        &hook_location,
                        &bongos_project_repo::StateApplyHooks::new()
                    ),
                    Err(OpenError::HeldBy { .. })
                );
                record.borrow_mut().push((id.to_string(), held));
            }),
            cx,
        );
    });

    close(&location.id, cx).await.expect("billing was open");
    assert_eq!(*seen.borrow(), [(location.id.clone(), true)]);
    assert!(
        StateStore::open_writer_with_hooks(&location, &bongos_project_repo::StateApplyHooks::new())
            .is_ok()
    );
}

#[gpui::test]
async fn a_reopen_serves_a_closed_project_again(cx: &mut gpui::TestAppContext) {
    let (harness, cx, location) = two_projects(cx).await;
    let closed = close(&location.id, cx).await.expect("billing was open");
    wait_until(cx, "billing to leave the store", |cx| {
        !shows(&harness, cx, "billing")
    })
    .await;

    cx.update(|_, cx| reopen_project(closed, cx)).await.unwrap();
    wait_until(cx, "billing to come back", |cx| {
        shows(&harness, cx, "billing")
    })
    .await;
    let open = cx.update(|_, cx| OpenProjectRepos::listed(cx));
    assert!(
        open.iter()
            .any(|loaded| loaded.repo().location().id == location.id)
    );
}

#[gpui::test]
async fn closing_a_project_that_is_not_open_changes_nothing(cx: &mut gpui::TestAppContext) {
    let closed = cx
        .update(|cx| close_project("no-such-project", cx))
        .await
        .unwrap();
    assert!(closed.location.is_none());
}

/// A real empty folder, named in the workspace's fake file system with `files` under it.
async fn fake_folder(
    harness: &Harness,
    temp: &TempDir,
    name: &str,
    files: serde_json::Value,
    cx: &mut VisualTestContext,
) -> PathBuf {
    let folder = canonical(temp).join(name);
    std::fs::create_dir_all(&folder).unwrap();
    let fs = harness
        .workspace
        .read_with(cx, |workspace, _| workspace.app_state().fs.as_fake());
    fs.insert_tree(&folder, files).await;
    folder
}

#[gpui::test]
async fn an_open_buffer_under_a_closed_path_is_closed_without_saving(
    cx: &mut gpui::TestAppContext,
) {
    let (harness, cx) = harness(cx, false, false).await;
    let temp = TempDir::new().unwrap();
    let removed = fake_folder(
        &harness,
        &temp,
        "removed",
        serde_json::json!({ "notes.md": "saved\n" }),
        cx,
    )
    .await;
    let kept = fake_folder(
        &harness,
        &temp,
        "kept",
        serde_json::json!({ "other.md": "other\n" }),
        cx,
    )
    .await;
    let open = |path: PathBuf, cx: &mut VisualTestContext| {
        harness.workspace.update_in(cx, |workspace, window, cx| {
            workspace.open_abs_path(path, OpenOptions::default(), window, cx)
        })
    };
    open(kept.join("other.md"), cx).await.unwrap();
    let item = open(removed.join("notes.md"), cx).await.unwrap();
    let editor = item.downcast::<Editor>().expect("notes open in an editor");
    editor.update_in(cx, |editor, window, cx| {
        editor.insert("not saved\n", window, cx)
    });
    cx.run_until_parked();

    cx.update(|_, cx| close_paths(vec![removed.clone()], cx))
        .await
        .unwrap();
    cx.run_until_parked();

    let shown: Vec<PathBuf> = harness.workspace.read_with(cx, |workspace, cx| {
        let project = workspace.project().read(cx);
        workspace
            .items(cx)
            .filter_map(|item| item.project_path(cx))
            .filter_map(|path| project.absolute_path(&path, cx))
            .collect()
    });
    assert_eq!(shown, vec![kept.join("other.md")]);
    assert!(!cx.has_pending_prompt(), "nothing asked to save");
    let fs = harness
        .workspace
        .read_with(cx, |workspace, _| workspace.app_state().fs.clone());
    assert_eq!(fs.load(&removed.join("notes.md")).await.unwrap(), "saved\n");
}

#[gpui::test]
async fn a_worktree_rooted_under_a_closed_path_is_removed(cx: &mut gpui::TestAppContext) {
    let (harness, cx) = harness(cx, false, false).await;
    let temp = TempDir::new().unwrap();
    let removed = fake_folder(
        &harness,
        &temp,
        "removed",
        serde_json::json!({ "repository": { "README.md": "readme\n" } }),
        cx,
    )
    .await;
    let kept = fake_folder(
        &harness,
        &temp,
        "kept",
        serde_json::json!({ "README.md": "kept\n" }),
        cx,
    )
    .await;
    for root in [removed.join("repository"), kept.clone()] {
        harness
            .project
            .update(cx, |project, cx| {
                project.find_or_create_worktree(root, true, cx)
            })
            .await
            .unwrap();
    }
    cx.run_until_parked();

    cx.update(|_, cx| close_paths(vec![removed.clone()], cx))
        .await
        .unwrap();
    cx.run_until_parked();

    let roots: Vec<PathBuf> = harness.project.read_with(cx, |project, cx| {
        project
            .worktrees(cx)
            .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
            .collect()
    });
    assert_eq!(roots, vec![kept]);
}

#[gpui::test]
async fn the_focus_on_a_closed_project_is_cleared_and_another_kept(cx: &mut gpui::TestAppContext) {
    let (harness, cx) = harness(cx, true, true).await;
    quick(&harness, cx, "payroll").await.unwrap();
    let payroll_top = harness
        .tree(cx)
        .projects
        .iter()
        .find(|project| project.slug == "payroll")
        .and_then(|project| project.task.id().map(str::to_string))
        .expect("payroll has a top task");
    let closed = Rc::new(RefCell::new(Vec::new()));
    let focus = cx.update(|_, cx| {
        crate::focus::init(cx);
        let seen = closed.clone();
        crate::set_project_closed(
            cx,
            Rc::new(move |slug, _| seen.borrow_mut().push(slug.to_string())),
        );
        Focus::global(cx).unwrap()
    });
    let invoicing = harness.task_dir(&[]);
    let focus_on = |id: &str, cx: &mut VisualTestContext| {
        let id = id.to_string();
        focus.update(cx, |focus, cx| focus.set(Some(id), cx));
    };
    let focused = |cx: &mut VisualTestContext| {
        focus.read_with(cx, |focus, _| focus.task_id().map(str::to_string))
    };

    focus_on("l1", cx);
    cx.update(|_, cx| close_paths(vec![invoicing.clone()], cx))
        .await
        .unwrap();
    assert_eq!(
        focused(cx),
        None,
        "the focus on a task of invoicing is cleared"
    );
    assert_eq!(*closed.borrow(), vec!["invoicing".to_string()]);

    focus_on(&payroll_top, cx);
    cx.update(|_, cx| close_paths(vec![invoicing.clone()], cx))
        .await
        .unwrap();
    assert_eq!(focused(cx), Some(payroll_top), "payroll's focus is kept");
}

#[gpui::test]
async fn recent_workspaces_under_the_project_are_dropped(cx: &mut gpui::TestAppContext) {
    let temp = TempDir::new().unwrap();
    let project = canonical(&temp).join("project");
    let elsewhere = canonical(&temp).join("elsewhere");
    for dir in [
        project.join("repository"),
        project.join("files"),
        elsewhere.clone(),
    ] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let db = WorkspaceDb::open_test_db("recent_workspaces_under_the_project_are_dropped").await;
    for paths in [
        vec![project.join("repository")],
        vec![project.join("files"), elsewhere.clone()],
        vec![elsewhere.clone()],
    ] {
        let serialized = PathList::new(&paths).serialize();
        db.write(move |connection| {
            connection.exec_bound::<(String, String)>(
                "INSERT INTO workspaces(paths, paths_order) VALUES (?, ?)",
            )?((serialized.paths, serialized.order))
        })
        .await
        .unwrap();
    }
    let folder = project.clone();
    let source = RecentWorkspaces::new(
        db.clone(),
        Arc::new(move |id| {
            if id == "project-1" {
                vec![folder.clone()]
            } else {
                Vec::new()
            }
        }),
    );

    assert_eq!(
        source.count("project-1"),
        vec![("recent workspaces".to_string(), 2)]
    );
    assert_eq!(
        source.count("another"),
        vec![("recent workspaces".to_string(), 0)]
    );
    source.forget("project-1").unwrap();
    let left: Vec<Vec<PathBuf>> = db
        .local_recent_workspace_paths()
        .unwrap()
        .into_iter()
        .map(|(_, paths)| paths.paths().to_vec())
        .collect();
    assert_eq!(left, vec![vec![elsewhere]]);
    cx.run_until_parked();
}
