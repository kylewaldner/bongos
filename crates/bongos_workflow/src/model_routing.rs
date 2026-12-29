//! Model routing at a try's start: which tier, runner, model and effort an agent try runs on.
//!
//! The app (the unattended runs crate) sets a [`RoutingSeam`] that reads the routing table landed
//! at a commit of a project; the engine puts what it read into the runner snapshot at every tick,
//! so a table landed at a new commit reaches the next try with no restart. With no seam set there
//! is no routing: nothing is recorded and a node runs as before.

use std::rc::Rc;
use std::sync::Arc;

use bongos_project_repo::ProjectRepo;
use bongos_unattended_model::history::TryStats;
use bongos_unattended_model::routing::{self, RouteInput, RoutingTable};
use bongos_workflow_model::definition::{AgentKind, Node, StepKind};
use bongos_workflow_model::record::RoutedTry;
use bongos_workflow_model::{Definition, NodeKey, RunState};
use gpui::App;

use crate::extensions::EngineExtensions;
use crate::lifecycle::agent_of;

/// The runner name of Claude Code in a routing table.
pub const CLAUDE_RUNNER: &str = "claude";
/// The runner names of retired runtimes; a route naming one fails its try.
pub const RETIRED_RUNNERS: &[&str] = &["codex"];

/// A routing table as read at one commit of a project.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LandedRouting {
    /// `None` when the commit has no table.
    pub table: Option<Arc<RoutingTable>>,
    /// The commit the table was read at; empty when the project has none yet.
    pub commit: String,
    /// The project and app `ceiling` and `escalate`, merged.
    pub defaults: routing::Settings,
    /// What the ledger holds of the project's earlier tries, which become the routing input's
    /// history (the first-try pass rate and cost per tier and step kind, D12).
    pub tries: Arc<TryStats>,
}

/// Reads the routing table of a project; set by the app, held by
/// [`EngineExtensions::model_routing`]. Unset, nothing is routed.
pub struct RoutingSeam;

impl RoutingSeam {
    pub fn set(read: impl Fn(&ProjectRepo, &App) -> Option<LandedRouting> + 'static, cx: &mut App) {
        EngineExtensions::update(cx, |extensions| extensions.model_routing.set(Rc::new(read)));
    }

    pub fn clear(cx: &mut App) {
        EngineExtensions::update(cx, |extensions| extensions.model_routing.take());
    }

    /// Whether a seam is set.
    pub(crate) fn is_set(cx: &App) -> bool {
        EngineExtensions::try_read(cx)
            .is_some_and(|extensions| extensions.model_routing.get().is_some())
    }

    pub(crate) fn read(repo: &ProjectRepo, cx: &App) -> Option<LandedRouting> {
        let seam = EngineExtensions::try_read(cx)?.model_routing.get()?;
        seam(repo, cx)
    }
}

/// The name of `agent` in a routing table.
pub fn runner_name(agent: AgentKind) -> &'static str {
    match agent {
        AgentKind::Claude => CLAUDE_RUNNER,
    }
}

/// The agent a routed runner name stands for; `None` for any other name.
pub fn agent_named(runner: &str) -> Option<AgentKind> {
    (runner == CLAUDE_RUNNER).then_some(AgentKind::Claude)
}

/// The nodes of `definition` that declare a step kind.
fn step_kinds(definition: &Definition) -> Vec<(String, StepKind)> {
    definition
        .nodes
        .iter()
        .filter_map(|node| Some((node.name.clone(), node.step_kind.as_ref()?.value)))
        .collect()
}

/// Routes one try of the agent node `key`. `effort_supported` tells whether a runner takes an
/// effort.
pub(crate) fn route_try(
    landed: &LandedRouting,
    definition: &Definition,
    node: &Node,
    key: &NodeKey,
    state: &RunState,
    effort_supported: &dyn Fn(&str) -> bool,
) -> RoutedTry {
    let input = RouteInput {
        node: key.node.clone(),
        step_kind: node.step_kind.as_ref().map(|kind| kind.value),
        risk: node.risk.as_ref().map(|risk| risk.value),
        // Pass 1 is the first round; each later pass follows a failed fix round.
        fix_round: key.pass.saturating_sub(1),
        runner: runner_name(agent_of(definition, node)).to_string(),
        node_model: node
            .settings
            .model
            .clone()
            .or_else(|| definition.defaults.model.clone()),
        tier_hint: node.tier.as_ref().map(|tier| tier.value.clone()),
        history: landed
            .tries
            .history(&definition.name, &step_kinds(definition)),
        ..RouteInput::default()
    };
    let tier_from = |path: &str| -> Option<String> {
        let (name, field) = path.split_once('.')?;
        let finished = state
            .finished
            .iter()
            .rev()
            .find(|finished| finished.key.node == name && finished.succeeded())?;
        finished
            .result
            .as_ref()?
            .get(field)?
            .as_str()
            .map(str::to_string)
    };
    let route = routing::resolve(
        landed.table.as_deref(),
        &input,
        &tier_from,
        &landed.defaults,
    );
    let effort_dropped = route.effort.is_some() && !effort_supported(&route.runner);
    RoutedTry {
        route,
        commit: landed.commit.clone(),
        effort_dropped,
    }
}
