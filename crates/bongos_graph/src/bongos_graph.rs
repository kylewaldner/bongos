//! Graph edits in the app (feature 52): the `graph_edits` settings, the sink through which a
//! workflow step's graph edits land ([`GraphEdits`]), what a held step shows while they land, the
//! `graph` needs-you source, the `workflow: validate` check of a `projects` scope, the
//! `graph-edits-scope` approval hook ([`scope_hook`]) and the summary lines a person confirms a
//! definition's graph edits with ([`confirm`]), and the `graph-review` and `graph-settings`
//! landing checks a project's `[graph]` table configures ([`review_checks`]), and the `rebalance`
//! amending check that keeps the lane stamp of a landing change current ([`rebalance_check`]), with
//! the rebalancer's built-in nodes ([`rebalance_nodes`]) and the validation of a project's own
//! rebalancer ([`validate_hook::check_rebalancer`]).
//! While `graph_edits.enabled` is false nothing is registered but the hook, the summary lines and
//! the landing checks; the hook and the lines then judge and show nothing: no sink, no source, no
//! validation check, and a step that returns graph edits fails "graph edits are off
//! (graph_edits.enabled)".
//!
//! Whatever the setting says, a task with several code repositories is started in each
//! ([`repos_start`]), a lane job on it gets a tree of each ([`repos_jobs`]), the repositories
//! tasks name are checked at landing ([`repos_check`]), and the work in them is exported with a
//! project's state ([`repos_export`]). The `repos` row chip says when a task landed only some of
//! its repositories ([`repos_chip`]), and `repository: show trees` lists a task's trees
//! ([`trees_view`]).

pub mod confirm;
pub mod edge_scope;
pub mod edits;
pub mod edits_view;
pub mod facts;
pub mod graph_dump;
pub mod lane_rules;
pub mod ops_writer;
pub mod rebalance_action;
pub mod rebalance_check;
pub mod rebalance_land;
pub mod rebalance_nodes;
pub mod rebalance_run;
pub mod repos_check;
pub mod repos_chip;
pub mod repos_export;
pub mod repos_jobs;
pub mod repos_start;
pub mod repository;
pub mod review_checks;
pub mod scope_hook;
pub mod settings;
pub mod status;
pub mod trees_view;
pub mod validate_hook;

use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ::settings::Settings as _;
use bongos_lanes::{JobRepositories, SummarySections};
use bongos_project_repo::{ApprovalHooks, LandingChecks, StateExporters};
use bongos_work::{NeedsYouRegistry, TaskStartHooks};
use bongos_workflow::{GraphEditSinks, NodeStatusSources, SummaryLines, ValidationHooks};
use gpui::App;

pub use edits::{GraphEdits, OpenProject, PendingLanding, ProjectList, app_projects};
pub use rebalance_action::{Rebalance, init_palette, register};
pub use rebalance_run::{GraphRebalance, RebalanceBy, RebalanceOutcome};
pub use repos_check::{MachineRepositories, RepositoriesValid};
pub use scope_hook::{EngineRuns, GraphEditsScope, GraphRun, RunLookup};
pub use settings::GraphEditsSettings;

/// Whether graph edits are registered now; the validation check, the approval hook and the
/// summary lines read it.
static ON: AtomicBool = AtomicBool::new(false);

/// Whether graph edits are on now.
pub fn is_on() -> bool {
    ON.load(Ordering::SeqCst)
}

/// Registers the `graph_edits` settings, the approval hook of graph edits and the summary lines
/// that confirm them, and, while `graph_edits.enabled` is true, everything else of graph edits;
/// follows the setting from then on. Call after `bongos_lanes::init`.
pub fn init(cx: &mut App) {
    GraphEditsSettings::register(cx);
    edge_scope::follow(cx);
    register_approval(cx);
    register_landing_checks(cx);
    register_rebalancer(cx);
    rebalance_action::register_host_command(cx);
    LandingChecks::register(
        Arc::new(RepositoriesValid::new(machine_repositories(cx))),
        cx,
    );
    TaskStartHooks::register(Arc::new(repos_start::ExtraRepositories::default()), cx);
    JobRepositories::register(repos_jobs::job_repositories, cx);
    StateExporters::global().register(Arc::new(repos_export::ReposExporter));
    repos_chip::install(cx);
    follow_enabled(cx);
    cx.observe_global::<::settings::SettingsStore>(follow_enabled)
        .detach();
}

/// The `graph-edits-scope` hook over this process's engine, and the lines of the `workflow: run`
/// and `lanes: start` summaries whose Enter confirms a definition's graph edits. Each has no
/// opinion and shows nothing while graph edits are off.
fn register_approval(cx: &mut App) {
    ApprovalHooks::register(
        Arc::new(GraphEditsScope::new(Arc::new(EngineRuns), is_on)),
        cx,
    );
    SummaryLines::register(Arc::new(confirm::RunSummaryLines), cx);
    SummarySections::register(Arc::new(confirm::LanesSummarySection), cx);
}

/// The `graph-review` and `graph-settings` landing checks and the `rebalance` amending check,
/// once, whatever `graph_edits.enabled` says: they judge by the project's own `[graph]` and
/// `[rebalance]` tables and lane table, the same in every app ([`review_checks`],
/// [`rebalance_check`]).
fn register_landing_checks(cx: &mut App) {
    LandingChecks::register(Arc::new(review_checks::GraphReview), cx);
    LandingChecks::register(Arc::new(review_checks::GraphSettingsCheck), cx);
    let projects = bongos_work::OpenProjectRepos::global(cx);
    LandingChecks::register_amending(
        Arc::new(rebalance_check::RebalanceCheck::over(projects)),
        cx,
    );
}

/// The rebalancer's built-in nodes and the check that a workflow named `rebalance` keeps its
/// `rebalance-verify` node, whatever `graph_edits.enabled` says: the `rebalance` amending check
/// runs the rebalancer in every app.
fn register_rebalancer(cx: &mut App) {
    rebalance_nodes::register(bongos_work::OpenProjectRepos::global(cx), cx);
    ValidationHooks::register(validate_hook::check_rebalancer);
}

/// The names of this machine's `work.repositories`, following the settings.
fn machine_repositories(cx: &mut App) -> MachineRepositories {
    fn names(cx: &App) -> Vec<String> {
        bongos_work::WorkSettings::get_global(cx)
            .repositories
            .iter()
            .map(|repository| repository.name.clone())
            .collect()
    }
    let machine = MachineRepositories::new(names(cx));
    let following = machine.clone();
    cx.observe_global::<::settings::SettingsStore>(move |cx| following.set(names(cx)))
        .detach();
    machine
}

fn follow_enabled(cx: &mut App) {
    let enabled = GraphEditsSettings::get_global(cx).enabled;
    if enabled == ON.load(Ordering::SeqCst) && (!enabled || GraphEditSinks::is_set(cx)) {
        return;
    }
    if enabled {
        enable(GraphEdits::new(app_projects()), cx);
    } else {
        disable(cx);
    }
}

/// Registers `sink` as the graph edit sink with its sources and the validation check.
pub fn enable(sink: GraphEdits, cx: &mut App) {
    let pending = sink.pending();
    GraphEditSinks::set(Rc::new(sink), cx);
    NodeStatusSources::register_graph_edits(Rc::new(status::LandingStatus(pending.clone())), cx);
    NeedsYouRegistry::add_source(
        status::NEEDS_YOU_SOURCE,
        Rc::new(status::GraphNeedsYou(pending)),
        cx,
    );
    validate_hook::set_open_projects(bongos_work::OpenProjectRepos::global(cx));
    ValidationHooks::register(check_projects_when_on);
    ON.store(true, Ordering::SeqCst);
}

/// Unregisters the sink and the needs-you source; the validation check reports nothing.
pub fn disable(cx: &mut App) {
    ON.store(false, Ordering::SeqCst);
    GraphEditSinks::clear(cx);
    NeedsYouRegistry::remove_source(status::NEEDS_YOU_SOURCE, cx);
}

fn check_projects_when_on(
    definition: &bongos_workflow_model::Definition,
    dir: &std::path::Path,
) -> Vec<bongos_workflow_model::Diagnostic> {
    if !ON.load(Ordering::SeqCst) {
        return Vec::new();
    }
    validate_hook::check_projects(definition, dir)
}

#[cfg(test)]
mod confirm_tests;
#[cfg(test)]
mod edge_scope_tests;
#[cfg(test)]
mod edits_tests;
#[cfg(test)]
mod edits_view_tests;
#[cfg(test)]
mod graph_dump_tests;
#[cfg(test)]
mod rebalance_action_tests;
#[cfg(test)]
mod rebalance_agent_tests;
#[cfg(test)]
mod rebalance_check_tests;
#[cfg(test)]
mod rebalance_land_tests;
#[cfg(test)]
mod rebalance_run_tests;
#[cfg(test)]
mod repos_chip_tests;
#[cfg(test)]
mod repos_jobs_tests;
#[cfg(test)]
mod repos_tests;
#[cfg(test)]
mod review_checks_tests;
#[cfg(test)]
mod run_end_tests;
#[cfg(test)]
mod scope_hook_tests;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod trees_view_tests;
#[cfg(test)]
mod validate_hook_tests;
