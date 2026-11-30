//! Graph edits in the app (feature 52): the `graph_edits` settings, the sink through which a
//! workflow step's graph edits land ([`GraphEdits`]), what a held step shows while they land, the
//! `graph` needs-you source, and the `workflow: validate` check of a `projects` scope. While
//! `graph_edits.enabled` is false nothing is registered: no sink, no source, no check, and a step
//! that returns graph edits fails "graph edits are off (graph_edits.enabled)".

pub mod edits;
pub mod facts;
pub mod ops_writer;
pub mod settings;
pub mod status;
pub mod validate_hook;

use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use ::settings::Settings as _;
use bongos_work::NeedsYouRegistry;
use bongos_workflow::{GraphEditSinks, NodeStatusSources, ValidationHooks};
use gpui::App;

pub use edits::{GraphEdits, OpenProject, PendingLanding, ProjectList, app_projects};
pub use settings::GraphEditsSettings;

/// Whether graph edits are registered now; the validation check reads it.
static ON: AtomicBool = AtomicBool::new(false);

/// Registers the `graph_edits` settings and, while `graph_edits.enabled` is true, everything of
/// graph edits; follows the setting from then on. Call after `bongos_lanes::init`.
pub fn init(cx: &mut App) {
    GraphEditsSettings::register(cx);
    follow_enabled(cx);
    cx.observe_global::<::settings::SettingsStore>(follow_enabled)
        .detach();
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
mod edits_tests;
#[cfg(test)]
mod run_end_tests;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod validate_hook_tests;
