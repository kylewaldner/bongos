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
pub mod close;
mod commands;
mod convert_commands;
mod detail;
mod filters;
mod focus;
pub mod graph;
mod group_branch_commands;
mod landing_commands;
mod landing_view;
mod links;
mod master_files;
mod modals;
mod modes;
mod move_commands;
mod oneoffs;
mod open;
mod panel;
mod project_lookups;
mod projects;
mod rebase;
pub mod recent_records;
mod registry;
mod remove_commands;
mod repositories;
mod restore_commands;
mod status;
mod structure;
mod surface;
mod text_views;
mod verify_commands;
mod view;
mod wait_explain;
mod working_copy_commands;
mod worktrees;

use std::sync::Arc;

pub(crate) use bongos_work_engine::{
    changes_engine, engine, move_commands_engine, oneoffs_engine, opening, overview, project_repos,
    projects_engine, rebase_engine, ref_watch, registry_engine, repositories_engine, root_engine,
    root_resolvers, seams, settings, start_hooks, store, wait_arrival, worktrees_engine,
};

pub use bongos_work_model as model;
use fs::Fs;
use gpui::App;

pub use actions::{artifact, project, task, task_detail, todo, work};
pub use artifacts::focused;
pub use attention::NeedsYouPill;
pub use authority_commands::this_engine;
pub use blockers::{
    BLOCKERS_TITLE, BlockerSource, BlockerSources, Standing, blockers_text, blockers_text_with,
};
pub use bongos_setup_model::RepositoryHealth;
pub use bongos_work_engine::code_root;
pub use bongos_work_engine::repositories_engine::RepositorySource;
pub use changes::CHANGES_INTERVAL;
pub use close::{ProjectClosedHook, close_paths, close_project_here, set_project_closed};
pub use commands::{DEFAULT_ACTIVITY, WorkToast, action_types, init_palette, register};
pub use commands::{ready, set_new_task_todos, show_toast, with_task};
pub use detail::{
    DetailLine, LineKind, SectionFocus, SectionRow, SectionTone, TaskDetailView, TaskSection,
    TaskSectionSource, TaskSectionsRegistry, lines as detail_lines, show_details,
    show_details_with_sources,
};
#[cfg(feature = "test-support")]
pub use focus::init as init_focus_for_test;
pub use focus::{
    FOCUS_KEY, Focus, KVP_NAMESPACE, Target, activate_paths, focus_task, is_project_top, target,
};
pub use focus::{ProjectLandingHook, project_landing, set_project_landing};
pub use group_branch_commands::{
    FinishStarted, FinishStarter, GroupBranchSeams, GroupRecords, RemoteBranches,
    install_production_seams, install_seams,
};
pub use links::blockers_message;
pub use master_files::{MASTER_SUFFIX, MasterFile, master_file, master_file_at};
pub use modals::{Check, MINIBUFFER_NAME, Then, ask, ask_checked, pick};
#[cfg(feature = "test-support")]
pub use modals::{answer_pick, open_pick};
pub use oneoffs::{
    Closed, close_project, ensure_oneoffs_project_headless, oneoffs_project_top, reopen_project,
};
pub use opening::{
    OpenCheck, OpenedProject, ProjectClosed, ProjectOpenCheck, ProjectOpenCheckFn, ProjectOpener,
    ProjectOpening, ProjectServed,
};
pub use overview::{
    OldRootTask, RepositoryRow, RootLayer, RootLayerSource, RootLayers, RootProblem, RootSource,
    old_root_tasks,
};
pub use panel::{
    TaskAtPointProvider, WorkPanel, init_surface, set_task_at_point_provider, task_at_point,
};
pub use project_lookups::{TaskOfProject, folders_of_project, task_of_project};
pub use project_repos::{
    LandingVerdict, LandingWatch, OpenProjectRepos, abandon_proposal, approve_and_watch,
    approve_proposal, project_repo_of, watch_landings,
};
pub use projects::{
    OldFormatCreateError, create_old_format_project, create_request, locations_path,
    named_repositories, open_created_project,
};
pub use projects::{ProjectRef, create_quick, new_project_then};
pub use projects::{
    attach_repository, detach_confirm_text, detach_repository, repository_task_counts,
};
pub use rebase::RebaseState;
pub use ref_watch::{REF_WATCH_LATENCY, SLOW_POLL_INTERVAL};
pub use registry::{
    ActiveRun, ChatStartHook, ChatStartHooks, ChatStarted, DoneHoldRefresher, DoneHoldSource,
    DoneHolds, GroupRecordCache, LiveModes, LiveModesRegistry, LiveModesSource, NeedsYou,
    NeedsYouRegistry, NeedsYouSource, RowChipsRegistry, RowChipsSource, RunStart,
    observe_view_opened, register_project_repo, register_project_repo_following,
};
pub use remove_commands::start as remove_project;
pub use repositories::{
    add_repository_then, default_kind, find_repository, merge_is_ship, resolve_repository,
};
#[cfg(test)]
pub(crate) use root_engine::GlobalWorkStore;
pub use root_engine::{WorkDirs, central_worktrees_dir};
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

/// Registers the `work` settings and creates the global [`WorkStore`] and [`Focus`]. The store
/// reads nothing until `work.enabled` is true. The window-free part is
/// [`bongos_work_engine::init`]; the view hooks are installed before it, so the projects it opens
/// see them.
pub fn init(fs: Arc<dyn Fs>, dirs: WorkDirs, cx: &mut App) {
    install_view_hooks(cx);
    bongos_work_engine::init(fs, dirs, cx);
    master_files::init(cx);
    focus::init(cx);
    authority_commands::init(cx);
    rebase::observe_focus(cx);
    init_palette(cx);
}

/// Installs the hooks through which engine code reaches the views: the built-in row chips a
/// project repository registers when it opens, and the changed-file count of a worktree an open
/// window has. `init` and `init_palette` run it, so a workspace built without `init` (in a test)
/// has them too.
pub(crate) fn install_view_hooks(cx: &mut App) {
    registry::install_builtin_chips(cx);
    changes::install_open_repository_count(cx);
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
mod close_tests;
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
mod focus_title_tests;
#[cfg(test)]
mod group_branch_commands_tests;
#[cfg(test)]
mod group_branch_seams_tests;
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
mod palette_gate_tests;
#[cfg(test)]
mod panel_marks_tests;
#[cfg(test)]
mod panel_tests;
#[cfg(test)]
mod person_marker_tests;
#[cfg(test)]
mod privacy_tests;
#[cfg(test)]
mod projects_tests;
#[cfg(test)]
mod rebase_tests;
#[cfg(test)]
mod ref_watch_tests;
#[cfg(test)]
mod registry_tests;
#[cfg(test)]
mod remove_command_tests;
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
mod surface_tests;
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
