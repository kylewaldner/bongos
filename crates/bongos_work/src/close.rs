//! Closing a project in this window, for its removal: everything the windows show of it goes
//! without saving (the items of files under its folders, the worktrees rooted under them, the
//! focus on one of its tasks, its project view), then the engine stops serving it
//! ([`close_project`]). Nothing here touches the disk: a restart opens the project again from the
//! record while it is still there.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::Result;
use bongos_buffers_core::live::{self, LiveBuffers};
use bongos_project_repo::resolve_path;
use gpui::{App, Entity, EntityId, Global, Task, WindowHandle};
use project::Project;
use util::ResultExt as _;
use workspace::{MultiWorkspace, SaveIntent, Workspace};

use crate::oneoffs_engine::{Closed, close_project};
use crate::{Focus, WorkStore};

/// What a closed project's own view does when the project leaves the window: called with the
/// project's slug. The project view installs one that drops its buffer.
pub type ProjectClosedHook = Rc<dyn Fn(&str, &mut App)>;

struct GlobalProjectClosed(ProjectClosedHook);

impl Global for GlobalProjectClosed {}

/// Installs the hook a closed project's slug is handed to, replacing any earlier one.
pub fn set_project_closed(cx: &mut App, hook: ProjectClosedHook) {
    cx.set_global(GlobalProjectClosed(hook));
}

/// Whether `path` is one of `roots` or inside one, compared in canonical form as
/// `bongos_project_repo::is_within` does; `roots` are resolved already ([`close_paths`]).
fn under(path: &Path, roots: &[PathBuf]) -> bool {
    resolve_path(path).is_ok_and(|path| roots.iter().any(|root| path.starts_with(root)))
}

/// Takes the project `id`, whose folders are `paths`, out of this window ([`close_paths`]), then
/// stops serving it ([`close_project`]).
pub fn close_project_here(id: String, paths: Vec<PathBuf>, cx: &mut App) -> Task<Result<Closed>> {
    let closing = close_paths(paths, cx);
    cx.spawn(async move |cx| {
        closing.await?;
        cx.update(|cx| close_project(&id, cx)).await
    })
}

/// Closes, without saving, everything every window shows under `paths`: the focus when the
/// focused task's folder is under one, the view of each project whose folder is under one, every
/// item whose file is under one and every buffer that holds such a file, and every worktree
/// rooted under one. Another project's focus and items stay as they are.
pub fn close_paths(paths: Vec<PathBuf>, cx: &mut App) -> Task<Result<()>> {
    // Resolved once here; a root that cannot be resolved holds nothing.
    let paths: Rc<[PathBuf]> = paths
        .iter()
        .filter_map(|path| resolve_path(path).ok())
        .collect();
    clear_focus_under(&paths, cx);
    close_project_views_under(&paths, cx);
    let mut closing = Vec::new();
    for window in multi_windows(cx) {
        let paths = paths.clone();
        let tasks = window.update(cx, |multi, window, cx| {
            let workspaces: Vec<Entity<Workspace>> = multi.workspaces().cloned().collect();
            let mut tasks = Vec::new();
            for workspace in workspaces {
                let project = workspace.read(cx).project().clone();
                let panes = workspace.read(cx).panes().to_vec();
                for pane in panes {
                    let doomed: Vec<EntityId> = pane
                        .read(cx)
                        .items()
                        .filter(|item| {
                            item.project_path(cx)
                                .and_then(|path| project.read(cx).absolute_path(&path, cx))
                                .is_some_and(|path| under(&path, &paths))
                        })
                        .map(|item| item.item_id())
                        .collect();
                    if doomed.is_empty() {
                        continue;
                    }
                    tasks.push(pane.update(cx, |pane, cx| {
                        pane.close_items(window, cx, SaveIntent::Skip, &move |id| {
                            doomed.contains(&id)
                        })
                    }));
                }
            }
            tasks
        });
        closing.extend(tasks.log_err().unwrap_or_default());
    }
    cx.spawn(async move |cx| {
        for task in closing {
            task.await.log_err();
        }
        cx.update(|cx| {
            remove_buffers_under(&paths, cx);
            remove_worktrees_under(&paths, cx);
        });
        Ok(())
    })
}

/// The files under `paths` that a buffer of any window holds with unsaved changes, sorted, each
/// once: what [`close_paths`] would lose.
pub fn unsaved_under(paths: &[PathBuf], cx: &App) -> Vec<PathBuf> {
    let roots: Vec<PathBuf> = paths
        .iter()
        .filter_map(|path| resolve_path(path).ok())
        .collect();
    let mut unsaved: Vec<PathBuf> = projects(cx)
        .iter()
        .flat_map(|project| project.read(cx).opened_buffers(cx))
        .filter_map(|buffer| {
            let buffer = buffer.read(cx);
            if !buffer.is_dirty() {
                return None;
            }
            let path = buffer.file()?.as_local()?.abs_path(cx);
            under(&path, &roots).then_some(path)
        })
        .collect();
    unsaved.sort();
    unsaved.dedup();
    unsaved
}

fn multi_windows(cx: &App) -> Vec<WindowHandle<MultiWorkspace>> {
    cx.windows()
        .into_iter()
        .filter_map(|window| window.downcast::<MultiWorkspace>())
        .collect()
}

/// The project of every workspace of every window, each once.
fn projects(cx: &App) -> Vec<Entity<Project>> {
    let mut projects: Vec<Entity<Project>> = Vec::new();
    for window in multi_windows(cx) {
        let Ok(multi) = window.read(cx) else {
            continue;
        };
        for workspace in multi.workspaces() {
            let project = workspace.read(cx).project().clone();
            if !projects.contains(&project) {
                projects.push(project);
            }
        }
    }
    projects
}

/// Clears the focus when the folder of the focused task is under `paths`.
fn clear_focus_under(paths: &[PathBuf], cx: &mut App) {
    let Some(focus) = Focus::global(cx) else {
        return;
    };
    let Some(id) = focus.read(cx).task_id().map(str::to_string) else {
        return;
    };
    let tree = WorkStore::global(cx).and_then(|store| store.read(cx).snapshot());
    let inside = tree
        .as_ref()
        .and_then(|tree| tree.task_by_id(&id))
        .is_some_and(|task| under(&task.dir, paths));
    if inside {
        focus.update(cx, |focus, cx| focus.set(None, cx));
    }
}

/// Hands the slug of every project whose folder is under `paths` to the installed
/// [`ProjectClosedHook`].
fn close_project_views_under(paths: &[PathBuf], cx: &mut App) {
    let Some(hook) = cx
        .try_global::<GlobalProjectClosed>()
        .map(|global| global.0.clone())
    else {
        return;
    };
    let Some(tree) = WorkStore::global(cx).and_then(|store| store.read(cx).snapshot()) else {
        return;
    };
    for project in &tree.projects {
        if under(&project.task.dir, paths) {
            hook(&project.slug, cx);
        }
    }
}

/// Drops every buffer of the registry that holds a file under `paths`, shown or hidden.
fn remove_buffers_under(paths: &[PathBuf], cx: &mut App) {
    let Some(registry) = LiveBuffers::global(cx) else {
        return;
    };
    let doomed: Vec<_> = live::ids_by_recency(cx)
        .into_iter()
        .filter(|id| {
            let registry = registry.read(cx);
            let Some(path) = registry.kind(*id).and_then(|kind| kind.project_path(cx)) else {
                return false;
            };
            registry
                .project(*id)
                .and_then(|project| project.upgrade())
                .and_then(|project| project.read(cx).absolute_path(&path, cx))
                .is_some_and(|path| under(&path, paths))
        })
        .collect();
    for id in doomed {
        live::remove(id, cx);
    }
}

/// Removes every worktree rooted under `paths` from the project of every workspace.
fn remove_worktrees_under(paths: &[PathBuf], cx: &mut App) {
    for project in projects(cx) {
        let doomed: Vec<_> = project
            .read(cx)
            .worktrees(cx)
            .filter(|worktree| under(&worktree.read(cx).abs_path(), paths))
            .map(|worktree| worktree.read(cx).id())
            .collect();
        for id in doomed {
            project.update(cx, |project, cx| project.remove_worktree(id, cx));
        }
    }
}
