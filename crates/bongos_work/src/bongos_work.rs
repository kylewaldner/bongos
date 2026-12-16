//! The app side of bongos projects and tasks: the `work` settings and [`WorkStore`], the global
//! entity that loads the tree under `~/.bongos` on the background executor, watches it for edits
//! made by agents and editors, and writes every change through one serial writer. The rules and
//! file formats live in `bongos_work_model`, which has no UI dependency.

pub mod actions;
mod approval_key_commands;
mod approval_rows;
mod artifacts;
mod attention;
#[cfg(test)]
mod authority_command_tests;
mod authority_commands;
mod backup_commands;
mod blockers;
mod changes;
mod changes_engine;
mod code_root;
mod commands;
mod convert_commands;
mod detail;
mod engine;
mod filters;
mod focus;
mod landing_commands;
mod landing_view;
mod links;
mod master_files;
mod modals;
mod modes;
mod move_commands;
mod oneoffs;
mod open;
mod overview;
mod panel;
mod project_repos;
mod projects;
mod rebase;
mod rebase_engine;
mod ref_watch;
mod registry;
mod registry_engine;
mod repositories;
mod repositories_engine;
mod restore_commands;
mod seams;
mod status;
mod store;
mod structure;
mod text_views;
mod verify_commands;
mod view;
mod wait_explain;
mod working_copy_commands;
mod worktrees;

use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(crate) use bongos_work_engine::{opening, root_resolvers, settings, start_hooks, wait_arrival};

use ::settings::Settings as _;
pub use bongos_work_model as model;
use fs::Fs;
use gpui::{App, AppContext as _, Entity, Global};

pub use actions::{artifact, project, task, task_detail, todo, work};
pub use artifacts::focused;
pub use attention::NeedsYouPill;
pub use authority_commands::this_engine;
pub use blockers::{
    BLOCKERS_TITLE, BlockerSource, BlockerSources, Standing, blockers_text, blockers_text_with,
};
pub use bongos_setup_model::RepositoryHealth;
pub use changes::CHANGES_INTERVAL;
pub use code_root::code_root;
pub use commands::{DEFAULT_ACTIVITY, WorkToast, action_types, init_palette, register};
pub use commands::{ready, set_new_task_todos, show_toast, with_task};
pub use detail::{
    DetailLine, LineKind, SectionFocus, SectionRow, SectionTone, TaskDetailView, TaskSection,
    TaskSectionSource, TaskSectionsRegistry, lines as detail_lines, show_details,
    show_details_with_sources,
};
pub use focus::{FOCUS_KEY, Focus, KVP_NAMESPACE, Target, focus_task, is_project_top, target};
pub use links::blockers_message;
pub use master_files::{MASTER_SUFFIX, MasterFile, master_file, master_file_at};
pub use modals::{Check, MINIBUFFER_NAME, Then, ask, ask_checked, pick};
pub use oneoffs::{ensure_oneoffs_project_headless, oneoffs_project_top};
pub use opening::{OpenedProject, ProjectOpener, ProjectOpening, ProjectServed};
pub use overview::{
    OldRootTask, RepositoryRow, RootLayer, RootLayerSource, RootLayers, RootProblem, RootSource,
    old_root_tasks,
};
pub use panel::{WorkPanel, init_panel, task_at_point};
pub use project_repos::{
    LandingVerdict, LandingWatch, OpenProjectRepos, abandon_proposal, approve_and_watch,
    approve_proposal, project_repo_of, register_project_repo, register_project_repo_following,
    watch_landings,
};
pub use projects::{
    OldFormatCreateError, create_old_format_project, create_request, locations_path,
    named_repositories, open_created_project,
};
pub use rebase::RebaseState;
pub use ref_watch::{REF_WATCH_LATENCY, SLOW_POLL_INTERVAL};
pub use registry::{
    ActiveRun, ChatStartHook, ChatStartHooks, ChatStarted, DoneHoldRefresher, DoneHoldSource,
    DoneHolds, LiveModes, LiveModesRegistry, LiveModesSource, NeedsYou, NeedsYouRegistry,
    NeedsYouSource, RowChipsRegistry, RowChipsSource, RunStart, observe_view_opened,
};
pub use repositories::{default_kind, find_repository, merge_is_ship, resolve_repository};
pub use root_resolvers::{WorktreeRootResolver, WorktreeRootResolvers};
pub use seams::{
    ChangeId, DefinitionWriter, DefinitionWriters, ProjectSource, ProjectSources, WriteOutcome,
};
pub use settings::{DEFAULT_BRANCH_TEMPLATE, Repository, WorkSettings};
pub use start_hooks::{
    StartHookFailure, TaskStartHook, TaskStartHooks, TaskStarted, failure_message,
};
pub use status::{FocusStatus, SourceNoteStatus, breadcrumb};
pub use store::{
    CONVERSION_EXPLANATION, CONVERSION_NOTICE_KEY, ConversionNotice, ConvertedOld, ECHO_TTL,
    MAX_RETRIES, OLD_WORKTREE_NOTICE_KEY, Stats, WATCH_LATENCY, WorkCommand, WorkStore,
    WorkStoreEvent, WriteError,
};
pub use text_views::{open_file_at_line, open_following_text, open_read_only_text};
pub use wait_arrival::{ItemArrival, item_arrival, task_arrival};
pub use working_copy_commands::{
    change_at_point, edit_in_working_copy, land_with_mark, working_copy_open_path,
    working_copy_to_edit,
};
pub use worktrees::{
    BranchStart, REVIEW_HEAD_FILE, StartRecord, exclude_for, expand_home, github_repository,
    make_branch, plan_branch_start, probe_writable, pull_request, start_task, start_task_headless,
};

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

/// The central worktrees directory of the global store, once [`init`] has run.
pub fn central_worktrees_dir(cx: &App) -> Option<PathBuf> {
    WorkStore::global(cx).map(|store| store.read(cx).worktrees().to_path_buf())
}

struct GlobalWorkStore(Entity<WorkStore>);

impl Global for GlobalWorkStore {}

/// Registers the `work` settings and creates the global [`WorkStore`] and [`Focus`]. The store
/// reads nothing until `work.enabled` is true.
pub fn init(fs: Arc<dyn Fs>, dirs: WorkDirs, cx: &mut App) {
    WorkSettings::register(cx);
    bongos_project_repo::init(cx);
    clean_stale_conversions(dirs.projects.clone(), cx);
    master_files::init(cx);
    project_repos::follow_authority(cx);
    let locations = dirs.locations.clone();
    let store = cx.new(|cx| WorkStore::new(fs, dirs, cx));
    cx.set_global(GlobalWorkStore(store));
    focus::init(cx);
    authority_commands::init(cx);
    rebase::observe_focus(cx);
    if let Some(locations) = locations {
        cx.spawn(async move |cx| oneoffs::open_known_projects(locations, cx).await)
            .detach();
    }
}

/// Removes, once at startup, what conversions killed halfway left in the projects folder. A
/// conversion still running in another process is left alone.
fn clean_stale_conversions(projects: Option<PathBuf>, cx: &mut App) {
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
    /// The global store, once [`init`] has run.
    pub fn global(cx: &App) -> Option<Entity<WorkStore>> {
        cx.try_global::<GlobalWorkStore>()
            .map(|global| global.0.clone())
    }
}

#[cfg(test)]
mod approval_rows_tests;
#[cfg(test)]
mod approval_wiring_tests;
#[cfg(test)]
mod artifact_tests;
#[cfg(test)]
mod attention_tests;
#[cfg(test)]
mod blockers_tests;
#[cfg(test)]
mod branch_start_tests;
#[cfg(test)]
mod code_root_tests;
#[cfg(test)]
mod command_tests;
#[cfg(test)]
mod command_tests_more;
#[cfg(test)]
mod convert_command_tests;
#[cfg(test)]
mod cross_edge_command_tests;
#[cfg(test)]
mod detail_tests;
#[cfg(test)]
mod done_hold_tests;
#[cfg(test)]
mod engine_seam_tests;
#[cfg(test)]
mod focus_tests;
#[cfg(test)]
mod landing_view_tests;
#[cfg(test)]
mod modal_route_tests;
#[cfg(test)]
mod mode_tests;
#[cfg(test)]
mod move_command_tests;
#[cfg(test)]
mod overview_tests;
#[cfg(test)]
mod panel_marks_tests;
#[cfg(test)]
mod panel_tests;
#[cfg(test)]
mod person_marker_tests;
#[cfg(test)]
mod privacy_tests;
#[cfg(test)]
mod rebase_tests;
#[cfg(test)]
mod ref_watch_tests;
#[cfg(test)]
mod registry_tests;
#[cfg(test)]
mod repository_tests;
#[cfg(test)]
mod restore_command_tests;
#[cfg(test)]
mod seam_tests;
#[cfg(test)]
mod store_tests;
#[cfg(test)]
mod structure_tests;
#[cfg(test)]
mod top_level_tests;
#[cfg(test)]
mod view_marks_tests;
#[cfg(test)]
mod working_copy_tests;
#[cfg(test)]
mod worktree_root_tests;
#[cfg(test)]
mod worktree_tests;
