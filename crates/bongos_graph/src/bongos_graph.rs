//! Graph edits in the app (feature 52): the `graph_edits` settings, the sink through which a
//! workflow step's graph edits land ([`GraphEdits`]), what a held step shows while they land, the
//! `graph` needs-you source, the `workflow: validate` check of a `projects` scope, the
//! `graph-edits-scope` approval hook ([`scope_hook`]) and the summary lines a person confirms a
//! definition's graph edits with ([`confirm`]), and the `graph-review` and `graph-settings`
//! landing checks a project's `[graph]` table configures ([`review_checks`]), and the `rebalance`
//! amending check that keeps the lane stamp of a landing change current ([`rebalance_check`]), with
//! the rebalancer's built-in nodes ([`rebalance_nodes`]) and the validation of a project's own
//! rebalancer ([`validate_hook::check_rebalancer`]), and the sink through which a workflow node's
//! documents land in the project repository ([`documents`], set while `workflows.project_writes`
//! is true), and the sink through which it appends record lines ([`records`], set while
//! `workflows.records` is true).
//! While `graph_edits.enabled` is false nothing is registered but the hook, the summary lines and
//! the landing checks; the hook and the lines then judge and show nothing: no sink, no source, no
//! validation check, and a step that returns graph edits fails "graph edits are off
//! (graph_edits.enabled)".
//!
//! Whatever the setting says, a task with several code repositories is started in each
//! ([`repos_start`]), a lane job on it gets a tree of each ([`repos_jobs`]), the repositories
//! tasks name are checked at landing ([`repos_check`]), and the work in them is exported with a
//! project's state ([`repos_export`]). The views (`graph: show edits`, `repository: show trees`,
//! `graph: dump`, the `graph: rebalance` action and the `repos` row chip) are in
//! `bongos_graph_ui`; nothing here depends on a UI crate, and the `graph` host command is served
//! from [`rebalance_host`].

pub mod confirm;
pub mod documents;
pub mod edge_scope;
pub mod edits;
pub mod facts;
pub mod lane_rules;
pub mod ops_writer;
pub mod rebalance_check;
pub mod rebalance_host;
pub mod rebalance_land;
pub mod rebalance_nodes;
pub mod rebalance_run;
pub mod records;
pub mod repos_check;
pub mod repos_export;
pub mod repos_jobs;
pub mod repos_start;
pub mod review_checks;
pub mod scope_hook;
pub mod settings;
pub mod status;
pub mod switch;
pub mod validate_hook;

use std::rc::Rc;
use std::sync::Arc;

use ::settings::Settings as _;
use bongos_lanes::{JobRepositories, SummarySections};
use bongos_project_repo::{
    ApprovalHooks, Contributor, DefinitionRuleSet, LandingChecks, RuleContext, install_contributor,
    project_hooks_or_install, refusal_diagnostics,
};
use bongos_work_engine::TaskStartHooks;
use bongos_work_engine::registry_engine::NeedsYouRegistry;
use bongos_workflow::{GraphEditSinks, NodeStatusSources, SummaryLines};
use gpui::App;

pub use documents::Documents;
pub use edits::{GraphEdits, OpenProject, PendingLanding, ProjectList, app_projects};
pub use rebalance_run::{GraphRebalance, RebalanceBy, RebalanceOutcome};
pub use records::Records;
pub use repos_check::{MachineRepositories, RepositoriesValid};
pub use scope_hook::{EngineRuns, GraphEditsScope, GraphRun, RunLookup};
pub use settings::GraphEditsSettings;
pub use switch::is_on;

/// The setting that turns graph edits on.
const GRAPH_EDITS_ENABLED_KEY: &str = "graph_edits.enabled";

/// The rules of graph edits as an installable contributor.
pub const RULES: Contributor = Contributor {
    name: "graph",
    contribute,
};

/// Adds the rebalancer check of workflow validation, the check of a `projects` scope (while
/// `graph_edits.enabled` is on in the context's settings and the context holds the open
/// projects), the names of the landing checks this crate registers and the `rebalance` amending check
/// with its stamp path to `set`, whatever the settings say: they are registered in every app.
pub fn contribute(set: &mut DefinitionRuleSet, context: &RuleContext) {
    set.add_fn_hook(validate_hook::check_rebalancer);
    if context.settings().bool_at(GRAPH_EDITS_ENABLED_KEY, false) {
        if let Some(open) = context.open_projects() {
            set.add_hook(validate_hook::projects_hook(open.clone()));
        }
    }
    set.add_check_name(review_checks::GRAPH_REVIEW_CHECK);
    set.add_check_name(review_checks::GRAPH_SETTINGS_CHECK);
    set.add_tree_rule(review_checks::GRAPH_SETTINGS_CHECK, |files, _| {
        let Some(project) = files.definitions().and_then(|tree| tree.project) else {
            return Vec::new();
        };
        refusal_diagnostics(
            review_checks::GRAPH_SETTINGS_CHECK,
            review_checks::settings_problems(&project),
        )
    });
    set.add_check_name(repos_check::REPOSITORIES_CHECK);
    let stamp = bongos_project_repo_model::RelPath::new(rebalance_check::stamp_path());
    set.add_amending(
        rebalance_check::REBALANCE_CHECK,
        &stamp.into_iter().collect::<Vec<_>>(),
    );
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
    rebalance_host::register_host_command(cx);
    LandingChecks::register(
        Arc::new(RepositoriesValid::new(machine_repositories(cx))),
        cx,
    );
    TaskStartHooks::register(Arc::new(repos_start::ExtraRepositories::default()), cx);
    JobRepositories::register(repos_jobs::job_repositories, cx);
    project_hooks_or_install(cx)
        .state_exporters
        .push(Arc::new(repos_export::ReposExporter));
    set_open_projects(cx);
    follow_enabled(cx);
    cx.observe_global::<::settings::SettingsStore>(follow_enabled)
        .detach();
    follow_project_writes(cx);
    cx.observe_global::<::settings::SettingsStore>(follow_project_writes)
        .detach();
    follow_records(cx);
    cx.observe_global::<::settings::SettingsStore>(follow_records)
        .detach();
}

/// Appends the records a workflow writes ([`Records`]) and reads them back
/// ([`records::LocalRecordsSource`]) while `workflows.records` is true, and sets no sink and no
/// source while it is false: an append or a read is then refused "records are off
/// (workflows.records)".
fn follow_records(cx: &mut App) {
    use bongos_workflow::project_writes as writes;
    // A hosted job (a write filter is set) installs its own sink and source, which may refuse
    // every append and read; toggling the setting must not replace them with the local ones.
    if writes::write_filter(cx).is_some() {
        return;
    }
    let on = records::records_on(cx);
    let sink_set = writes::record_sink(cx).is_some();
    if on && !sink_set {
        // The global holds sinks as `Arc`s; this one is built from the app's own (single
        // threaded) project list and is only called from the app's thread.
        #[allow(clippy::arc_with_non_send_sync)]
        let sink = Arc::new(Records::new(app_projects()));
        writes::set_record_sink(sink, cx);
    } else if !on && sink_set {
        writes::clear_record_sink(cx);
    }
    let source_set = writes::records_source(cx).is_some();
    if on && !source_set {
        // As the sink: built from the app's project list, only called from the app's thread.
        #[allow(clippy::arc_with_non_send_sync)]
        let source = Arc::new(records::LocalRecordsSource::new(app_projects()));
        writes::set_records_source(source, cx);
    } else if !on && source_set {
        writes::clear_records_source(cx);
    }
}

/// Lands documents a workflow writes ([`Documents`]) while `workflows.project_writes` is true, and
/// sets no sink while it is false: a write is then refused "project writes are off".
fn follow_project_writes(cx: &mut App) {
    let on = documents::project_writes_on(cx);
    let set = bongos_workflow::project_writes::document_sink(cx).is_some();
    if on && !set {
        let sink = Documents::new(app_projects(), Arc::new(EngineRuns));
        // The global holds sinks as `Arc`s; this one is built from the app's own (single
        // threaded) project list and is only called from the app's thread.
        #[allow(clippy::arc_with_non_send_sync)]
        let sink = Arc::new(sink);
        bongos_workflow::project_writes::set_document_sink(sink, cx);
    } else if !on && set {
        bongos_workflow::project_writes::clear_document_sink(cx);
    }
}

/// The `graph-edits-scope` hook over this process's engine, and the lines of the `workflow: run`
/// and `lanes: start` summaries whose Enter confirms a definition's graph edits. Each has no
/// opinion and shows nothing while graph edits are off.
fn register_approval(cx: &mut App) {
    ApprovalHooks::register(
        Arc::new(
            GraphEditsScope::new(Arc::new(EngineRuns), is_on)
                .leaving_runless(&[bongos_checks::flaky_writer::WRITER]),
        ),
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
    let wiring =
        bongos_workflow::EngineExtensions::update(cx, |extensions| extensions.wiring.clone());
    LandingChecks::register(
        Arc::new(review_checks::GraphReview::new(wiring.clone())),
        cx,
    );
    LandingChecks::register(Arc::new(review_checks::GraphSettingsCheck), cx);
    let projects = bongos_work_engine::project_repos::OpenProjectRepos::global(cx);
    LandingChecks::register_amending(
        Arc::new(rebalance_check::RebalanceCheck::over(projects).with_wiring(wiring)),
        cx,
    );
}

/// The rebalancer's built-in nodes and the check that a workflow named `rebalance` keeps its
/// `rebalance-verify` node, whatever `graph_edits.enabled` says: the `rebalance` amending check
/// runs the rebalancer in every app.
fn register_rebalancer(cx: &mut App) {
    rebalance_nodes::register(
        bongos_work_engine::project_repos::OpenProjectRepos::global(cx),
        cx,
    );
    install_contributor(RULES, cx);
}

/// The names of this machine's `work.repositories`, following the settings.
fn machine_repositories(cx: &mut App) -> MachineRepositories {
    fn names(cx: &App) -> Vec<String> {
        bongos_work_engine::repositories_engine::RepositorySource::all(cx)
            .into_iter()
            .map(|repository| repository.name)
            .collect()
    }
    let machine = MachineRepositories::new(names(cx));
    let following = machine.clone();
    cx.observe_global::<::settings::SettingsStore>(move |cx| following.set(names(cx)))
        .detach();
    machine
}

/// Gives the rules the open projects of this machine, read from the app's list each time a hook
/// asks.
fn set_open_projects(cx: &mut App) {
    let projects = bongos_work_engine::project_repos::OpenProjectRepos::global(cx);
    bongos_project_repo::set_open_projects(validate_hook::open_projects_of(projects), cx);
}

fn follow_enabled(cx: &mut App) {
    let enabled = GraphEditsSettings::get_global(cx).enabled;
    if enabled == is_on() && (!enabled || GraphEditSinks::is_set(cx)) {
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
    switch::set_on(true);
}

/// Unregisters the sink and the needs-you source; the validation check reports nothing.
pub fn disable(cx: &mut App) {
    switch::set_on(false);
    GraphEditSinks::clear(cx);
    NeedsYouRegistry::remove_source(status::NEEDS_YOU_SOURCE, cx);
}

#[cfg(test)]
mod confirm_tests;
#[cfg(test)]
mod documents_tests;
#[cfg(test)]
mod edge_scope_tests;
#[cfg(test)]
mod edits_tests;
#[cfg(test)]
mod rebalance_agent_tests;
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(not(test), allow(unused))]
pub mod rebalance_check_tests;
#[cfg(test)]
mod rebalance_host_tests;
#[cfg(test)]
mod rebalance_land_tests;
#[cfg(test)]
mod rebalance_run_tests;
#[cfg(test)]
mod records_tests;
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
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(not(test), allow(unused))]
pub mod test_support;
#[cfg(test)]
mod validate_hook_tests;
