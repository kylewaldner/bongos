//! The UI-free half of the work app: the `work` settings, [`WorkStore`] and what it needs (the
//! seams, the ref watches, the repository overview, the project repositories, the worktree,
//! move, one-off and project engines), the project opening seam, the worktree root resolvers, the
//! task start hooks and the wait arrival lookups. Nothing here depends on a UI crate.

pub mod branch_sync;
pub mod changes_engine;
pub mod code_root;
pub mod engine;
pub mod forward_merge;
pub mod group_branch;
pub mod group_forward;
pub mod group_landing;
pub mod group_live;
pub mod group_settings;
pub mod group_store;
pub mod group_update;
pub mod move_commands_engine;
pub mod oneoffs_engine;
pub mod opening;
pub mod overview;
pub mod pr_watch;
pub mod project_repos;
pub mod projects_engine;
pub mod rebase_engine;
pub mod ref_watch;
pub mod registry_engine;
pub mod repositories_engine;
pub mod root_engine;
pub mod seam_types;
pub mod settings;
pub mod store;
pub mod wait_arrival;
pub mod worktrees_engine;

#[cfg(test)]
mod group_settings_tests;
#[cfg(test)]
mod headless_tests;
#[cfg(test)]
mod hostile_fixture;
#[cfg(test)]
mod pr_watch_tests;

use std::sync::Arc;

use ::settings::Settings as _;
use fs::Fs;
use gpui::{App, AppContext as _};

pub use code_root::code_root;
pub use engine::KVP_NAMESPACE;
pub use oneoffs_engine::{ensure_oneoffs_project_headless, oneoffs_project_top};
pub use opening::{
    OpenCheck, OpenedProject, ProjectClosed, ProjectOpenCheck, ProjectOpenCheckFn, ProjectOpener,
    ProjectOpening, ProjectServed,
};
pub use project_repos::{
    LandingVerdict, LandingWatch, OpenProjectRepos, project_repo_of, watch_landings,
};
pub use registry_engine::{
    BlockerSources, DefinitionWriters, ProjectSources, TaskStartHooks, WorkEngineExtensions,
    WorktreeRootResolvers,
};
pub use root_engine::{GlobalWorkStore, WorkDirs, central_worktrees_dir};
pub use seam_types::{
    BlockerSource, ChangeId, DefinitionWriter, ProjectSource, Standing, StartHookFailure,
    TaskStartHook, TaskStarted, WorktreeRootResolver, WriteOutcome, failure_message,
};
pub use settings::WorkSettings;
pub use store::{Stats, WorkStore, WorkStoreEvent, WriteError};
pub use worktrees_engine::start_task_headless;

/// The window-free part of starting work: registers the `work` settings, starts the project
/// repositories and the following of `project_authority.enabled`, creates the global
/// [`WorkStore`] (it reads nothing until `work.enabled` is true), and opens the projects the
/// record of locations names. A process with windows installs its view hooks before calling it,
/// so the projects it opens see them.
pub fn init(fs: Arc<dyn Fs>, dirs: WorkDirs, cx: &mut App) {
    WorkSettings::register(cx);
    cx.set_global(repositories_engine::RepositorySource::new(
        std::env::var("BONGOS_RUNNER_LABEL")
            .ok()
            .map(|label| label.trim().to_string())
            .filter(|label| !label.is_empty()),
        paths::state_dir().clone(),
    ));
    bongos_project_repo::init(cx);
    root_engine::clean_stale_conversions(dirs.projects.clone(), cx);
    project_repos::follow_authority(cx);
    let locations = dirs.locations.clone();
    let store = cx.new(|cx| WorkStore::new(fs, dirs, cx));
    cx.set_global(GlobalWorkStore(store));
    if let Some(locations) = locations {
        cx.spawn(async move |cx| oneoffs_engine::open_known_projects(locations, cx).await)
            .detach();
    }
}

/// This machine's engine id, kept in the state directory (made there the first time).
pub fn this_engine() -> anyhow::Result<bongos_project_repo_model::authority::EngineId> {
    bongos_authority::engine_id::load_or_create(paths::state_dir(), |name| std::env::var(name).ok())
}
