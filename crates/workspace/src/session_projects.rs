//! Local projects shared by every window open on the same folders.
//!
//! When the registry is enabled, opening a window on folders that already have
//! a live project reuses that project instead of creating a second one, so
//! both windows see the same buffers, language servers and worktrees. Only the
//! project is shared: every window keeps its own `Workspace`, panes, views and
//! database row. The registry holds its projects strongly, so they outlive the
//! windows that show them, until they are removed or the registry is disabled.
//!
//! When disabled (the default), `local_project` is exactly `Project::local`.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use collections::HashMap;
use gpui::{App, Entity, EntityId, Global, WeakEntity};
use language::Buffer;
use project::Project;

use crate::{AppState, PathList, Workspace, WorkspaceId, item::ItemHandle};

/// Buffers with unsaved edits that stopped a session change: dropping them
/// would lose the edits.
#[derive(Debug, Clone, PartialEq)]
pub struct UnsavedBuffers(pub Vec<Entity<Buffer>>);

impl std::fmt::Display for UnsavedBuffers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0.len() {
            1 => write!(f, "a kept buffer has unsaved changes"),
            count => write!(f, "{count} kept buffers have unsaved changes"),
        }
    }
}

impl std::error::Error for UnsavedBuffers {}

#[derive(Default)]
pub struct SessionProjects {
    enabled: bool,
    projects: HashMap<PathList, Entity<Project>>,
    /// Database rows in use by workspaces of each registered project, keyed by
    /// the project's entity id. A row claimed before its workspace exists has
    /// no workspace handle yet and counts as in use.
    rows: HashMap<EntityId, HashMap<WorkspaceId, Option<WeakEntity<Workspace>>>>,
    /// Dirty buffers whose last view was closed with its window. The session
    /// keeps them alive so their unsaved edits are not dropped.
    kept_buffers: HashMap<EntityId, Vec<Entity<Buffer>>>,
}

impl Global for SessionProjects {}

impl SessionProjects {
    /// Whether windows opened on the same folders share one project.
    pub fn enabled(cx: &App) -> bool {
        cx.try_global::<Self>()
            .is_some_and(|session_projects| session_projects.enabled)
    }

    /// Turns sharing on or off. Turning it off drops every registry entry, so
    /// projects no longer shown by any window are released. Turning it off is
    /// refused, and the registry left as it was, while a buffer it keeps has
    /// unsaved edits: dropping it would lose them.
    pub fn set_enabled(enabled: bool, cx: &mut App) -> Result<(), UnsavedBuffers> {
        if !enabled {
            let dirty = Self::dirty_kept_buffers(cx);
            if !dirty.is_empty() {
                return Err(UnsavedBuffers(dirty));
            }
        }
        let session_projects = cx.default_global::<Self>();
        session_projects.enabled = enabled;
        if !enabled {
            session_projects.projects.clear();
            session_projects.rows.clear();
            session_projects.kept_buffers.clear();
        }
        Ok(())
    }

    /// Every buffer the registry keeps, of any project, that has unsaved edits.
    pub fn dirty_kept_buffers(cx: &App) -> Vec<Entity<Buffer>> {
        cx.try_global::<Self>()
            .map(|session_projects| {
                session_projects
                    .kept_buffers
                    .values()
                    .flatten()
                    .filter(|buffer| buffer.read(cx).is_dirty())
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Stops keeping `buffers`, after the user chose to discard their edits.
    pub fn forget_kept_buffers(buffers: &[Entity<Buffer>], cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        for kept in cx.global_mut::<Self>().kept_buffers.values_mut() {
            kept.retain(|buffer| !buffers.contains(buffer));
        }
    }

    /// The live project registered for these folders, if any.
    pub fn project_for_paths(paths: &[PathBuf], cx: &App) -> Option<Entity<Project>> {
        if !Self::enabled(cx) {
            return None;
        }
        cx.global::<Self>()
            .projects
            .get(&registry_key(paths))
            .cloned()
    }

    /// The live projects in the registry.
    pub fn projects(cx: &App) -> Vec<Entity<Project>> {
        cx.try_global::<Self>()
            .map(|session_projects| session_projects.projects.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Drops the registry entry for these folders, returning its project.
    /// Refused, with the entry kept, while a buffer the registry keeps for that
    /// project has unsaved edits.
    pub fn remove(
        paths: &[PathBuf],
        cx: &mut App,
    ) -> Result<Option<Entity<Project>>, UnsavedBuffers> {
        let Some(session_projects) = cx.try_global::<Self>() else {
            return Ok(None);
        };
        let Some(project) = session_projects.projects.get(&registry_key(paths)).cloned() else {
            return Ok(None);
        };
        let dirty = session_projects
            .kept_buffers
            .get(&project.entity_id())
            .into_iter()
            .flatten()
            .filter(|buffer| buffer.read(cx).is_dirty())
            .cloned()
            .collect::<Vec<_>>();
        if !dirty.is_empty() {
            return Err(UnsavedBuffers(dirty));
        }
        let session_projects = cx.global_mut::<Self>();
        session_projects.projects.remove(&registry_key(paths));
        session_projects.rows.remove(&project.entity_id());
        session_projects.kept_buffers.remove(&project.entity_id());
        Ok(Some(project))
    }

    /// Whether the session keeps this project alive after its windows close.
    pub fn retains(project: &Entity<Project>, cx: &App) -> bool {
        Self::enabled(cx)
            && cx
                .global::<Self>()
                .projects
                .values()
                .any(|registered| registered == project)
    }

    /// Dirty buffers the session holds for this project after the windows
    /// showing them closed.
    pub fn kept_buffers(project: &Entity<Project>, cx: &App) -> Vec<Entity<Buffer>> {
        cx.try_global::<Self>()
            .and_then(|session_projects| session_projects.kept_buffers.get(&project.entity_id()))
            .cloned()
            .unwrap_or_default()
    }

    /// Claims a database row for a workspace about to open on `project`.
    /// Returns false when another live workspace of the same shared project
    /// already uses that row; the caller must then take a fresh row.
    pub(crate) fn claim_row(project: &Entity<Project>, id: WorkspaceId, cx: &mut App) -> bool {
        if !Self::retains(project, cx) {
            return true;
        }
        let rows = cx
            .global_mut::<Self>()
            .rows
            .entry(project.entity_id())
            .or_default();
        rows.retain(|_, workspace| {
            workspace
                .as_ref()
                .is_none_or(|workspace| workspace.upgrade().is_some())
        });
        if rows.contains_key(&id) {
            return false;
        }
        rows.insert(id, None);
        true
    }

    /// Records which workspace holds a claimed row, so the row is free again
    /// once that workspace is released.
    pub(crate) fn bind_row(
        project: &Entity<Project>,
        id: WorkspaceId,
        workspace: WeakEntity<Workspace>,
        cx: &mut App,
    ) {
        if !Self::retains(project, cx) {
            return;
        }
        if let Some(rows) = cx.global_mut::<Self>().rows.get_mut(&project.entity_id()) {
            rows.insert(id, Some(workspace));
        }
    }

    /// Takes over the dirty items of a window that is closing, when every one
    /// of them is a buffer of a retained project. Returns false (and keeps
    /// nothing) when any dirty item holds state the session could not keep,
    /// in which case the caller must go through the usual save prompt.
    pub(crate) fn keep_dirty_items(
        project: &Entity<Project>,
        dirty_items: &[Box<dyn ItemHandle>],
        cx: &mut App,
    ) -> bool {
        if !Self::retains(project, cx) {
            return false;
        }
        let buffers = project.read(cx).opened_buffers(cx);
        let mut kept = Vec::new();
        for item in dirty_items {
            let ids = item.project_item_model_ids(cx);
            if ids.is_empty() {
                return false;
            }
            for id in ids {
                let Some(buffer) = buffers.iter().find(|buffer| buffer.entity_id() == id) else {
                    return false;
                };
                kept.push(buffer.clone());
            }
        }
        let held = cx
            .global_mut::<Self>()
            .kept_buffers
            .entry(project.entity_id())
            .or_default();
        for buffer in kept {
            if !held.contains(&buffer) {
                held.push(buffer);
            }
        }
        true
    }
}

/// Returns the project for a window opening on `paths`. With sharing enabled,
/// a live project for the same folders, or else one whose folders already hold
/// every path, is reused, and otherwise a new one is registered
/// before this returns, so two opens in one frame share the first project.
/// Disabled, or with no folders, this is exactly `Project::local`.
pub fn local_project(
    paths: &[PathBuf],
    app_state: &Arc<AppState>,
    env: Option<HashMap<String, String>>,
    cx: &mut App,
) -> Entity<Project> {
    local_project_with_flags(paths, app_state, env, Default::default(), cx)
}

pub(crate) fn local_project_with_flags(
    paths: &[PathBuf],
    app_state: &Arc<AppState>,
    env: Option<HashMap<String, String>>,
    flags: project::LocalProjectFlags,
    cx: &mut App,
) -> Entity<Project> {
    let shared = SessionProjects::enabled(cx) && !paths.is_empty();
    let key = shared.then(|| registry_key(paths));
    if let Some(key) = &key {
        if let Some(project) = cx.global::<SessionProjects>().projects.get(key) {
            return project.clone();
        }
        if let Some(project) = project_covering(paths, cx) {
            return project;
        }
    }

    let project = Project::local(
        app_state.client.clone(),
        app_state.node_runtime.clone(),
        app_state.user_store.clone(),
        app_state.languages.clone(),
        app_state.fs.clone(),
        env,
        flags,
        cx,
    );
    if let Some(key) = key {
        cx.global_mut::<SessionProjects>()
            .projects
            .insert(key, project.clone());
    }
    project
}

/// A live project of the registry whose visible worktrees already hold every one of `paths` (a
/// file inside one of its folders, or a folder it is open on, never a subfolder), so a window
/// opened on a file of a project the session keeps shows that project's buffer, with its unsaved
/// edits, instead of a second buffer of the same file. When several do, the first in the order
/// of their folders.
fn project_covering(paths: &[PathBuf], cx: &App) -> Option<Entity<Project>> {
    let mut registered = cx
        .global::<SessionProjects>()
        .projects
        .iter()
        .collect::<Vec<_>>();
    registered.sort_by(|(left, _), (right, _)| left.paths().cmp(right.paths()));
    registered
        .into_iter()
        .map(|(_, project)| project)
        .find(|project| {
            let project = project.read(cx);
            paths
                .iter()
                .all(|path| project.visibility_for_path(path, true, cx) == Some(true))
        })
        .cloned()
}

/// The registry key for a set of folders: the paths without `.` segments or
/// trailing separators, sorted, so the same folders map to one entry however
/// they were spelled or ordered.
fn registry_key(paths: &[PathBuf]) -> PathList {
    let mut normalized: Vec<PathBuf> = paths
        .iter()
        .map(|path| Path::new(path).components().collect())
        .collect();
    normalized.sort();
    normalized.dedup();
    PathList::new(&normalized)
}

#[cfg(test)]
#[path = "session_projects_tests.rs"]
mod tests;
