//! Lookups about projects that the sources of a project removal call from any thread. The
//! sources run on background tasks, the Work tree and the open project repositories live on the
//! main thread, so what the sources ask is answered from a copy kept up to date on the main
//! thread, or read from the record of projects on disk.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use bongos_project_repo::RepositoryLocations;
use gpui::App;

use crate::project_repos::project_repo_of;
use crate::recent_records::ProjectPaths;
use crate::remove_commands::being_removed;
use crate::{WorkStore, WorkStoreEvent};

/// Whether a task (second argument) belongs to the project of that id (first argument).
pub type TaskOfProject = Arc<dyn Fn(&str, &str) -> bool + Send + Sync>;

type Mirror = Arc<Mutex<BTreeMap<String, String>>>;

/// The project (by id) of every task of an open project repository, task id to project id.
fn projects_of_tasks(cx: &App) -> BTreeMap<String, String> {
    let Some(tree) = WorkStore::global(cx).and_then(|store| store.read(cx).snapshot()) else {
        return BTreeMap::new();
    };
    tree.tasks()
        .into_iter()
        .filter_map(|task| {
            let repo = project_repo_of(task, cx)?;
            Some((task.id()?.to_string(), repo.location().id.clone()))
        })
        .collect()
}

/// A lookup of which project a task belongs to, safe to call from any thread. A mirror of the
/// answer is kept on the main thread, refreshed whenever the Work tree changes. The tasks of a
/// project being removed stay in the mirror until its remove ended: the remove closes the project
/// (its tasks leave the Work tree) before it deletes the records about them.
pub fn task_of_project(cx: &mut App) -> TaskOfProject {
    let mirror: Mirror = Arc::default();
    let refresh = {
        let mirror = mirror.clone();
        move |cx: &App| {
            let mut fresh = projects_of_tasks(cx);
            let removing = being_removed(cx);
            let mut mirror = mirror.lock().unwrap_or_else(PoisonError::into_inner);
            for (task, owner) in mirror.iter() {
                if removing.contains(owner) && !fresh.contains_key(task) {
                    fresh.insert(task.clone(), owner.clone());
                }
            }
            *mirror = fresh;
        }
    };
    refresh(cx);
    if let Some(store) = WorkStore::global(cx) {
        cx.subscribe(&store, move |_, event: &WorkStoreEvent, cx| {
            if matches!(event, WorkStoreEvent::Changed) {
                refresh(cx);
            }
        })
        .detach();
    }
    Arc::new(move |project_id, task_id| {
        mirror
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(task_id)
            .is_some_and(|owner| owner == project_id)
    })
}

/// A lookup of the folders of a project by id, read from the record of projects at
/// `locations_path` on every call; empty for a project the record does not know.
pub fn folders_of_project(locations_path: PathBuf) -> ProjectPaths {
    Arc::new(move |project_id| {
        let Ok(locations) = RepositoryLocations::load(&locations_path) else {
            return Vec::new();
        };
        locations
            .location(project_id)
            .map(|location| {
                vec![
                    location.folder.clone(),
                    location.repository.clone(),
                    location.working_copies.clone(),
                    location.files.clone(),
                    location.state.clone(),
                ]
            })
            .unwrap_or_default()
    })
}
