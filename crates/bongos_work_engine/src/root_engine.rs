//! The engine items of the crate root: where the work tree lives ([`WorkDirs`]), the global
//! [`WorkStore`] that `init` creates, and the cleanup of halfway conversions it runs at startup.
//! The crate root re-exports them and keeps `init`, which also wires up the views.

use std::path::{Path, PathBuf};

use ::settings::Settings as _;
use gpui::{App, AppContext as _, Entity, Global};

use crate::WorkStore;

/// Where the work tree lives. The app passes `~/.bongos`; tests pass a temporary directory, so no
/// test touches the real home.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkDirs {
    pub root: PathBuf,
    /// The central directory for worktrees: `<data_dir>/worktrees`.
    pub worktrees: PathBuf,
    /// The record of where this machine's project repositories are, which says which old-format
    /// projects were converted. `None` reads no record: nothing counts as converted.
    pub locations: Option<PathBuf>,
    /// The folder project folders go in. `None` uses the `project_repository.projects_dir`
    /// setting, else the data directory's `projects`.
    pub projects: Option<PathBuf>,
}

impl WorkDirs {
    /// `<home>/.bongos` and `<data_dir>/worktrees`.
    pub fn new(home: &Path, data_dir: &Path) -> Self {
        Self {
            root: home.join(".bongos"),
            worktrees: data_dir.join("worktrees"),
            locations: Some(bongos_project_repo::RepositoryLocations::default_path()),
            projects: None,
        }
    }

    /// Dirs for a test: `worktrees`, `projects` and the `locations` record are siblings of `root`
    /// (`central-worktrees`, `central-projects`, `central-locations.toml`), so nothing leaves the
    /// temporary directory.
    pub fn for_test(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let worktrees = root.with_file_name("central-worktrees");
        let projects = Some(root.with_file_name("central-projects"));
        let locations = Some(root.with_file_name("central-locations.toml"));
        Self {
            root,
            worktrees,
            locations,
            projects,
        }
    }
}

/// The central worktrees directory of the global store, once `init` has run.
pub fn central_worktrees_dir(cx: &App) -> Option<PathBuf> {
    WorkStore::global(cx).map(|store| store.read(cx).worktrees().to_path_buf())
}

#[doc(hidden)]
pub struct GlobalWorkStore(pub Entity<WorkStore>);

impl Global for GlobalWorkStore {}

/// Removes, once at startup, what conversions killed halfway left in the projects folder. A
/// conversion still running in another process is left alone.
#[doc(hidden)]
pub fn clean_stale_conversions(projects: Option<PathBuf>, cx: &mut App) {
    let settings = bongos_project_repo::ProjectRepositorySettings::get_global(cx);
    if !settings.enabled {
        return;
    }
    let projects = projects.unwrap_or_else(|| settings.projects_folder());
    cx.background_spawn(async move {
        for removed in bongos_project_repo::clean_stale_conversions(&projects) {
            log::info!(
                "removed what a stopped conversion left: {}",
                removed.display()
            );
        }
    })
    .detach();
}

impl WorkStore {
    /// The global store, once `init` has run.
    pub fn global(cx: &App) -> Option<Entity<WorkStore>> {
        cx.try_global::<GlobalWorkStore>()
            .map(|global| global.0.clone())
    }
}
