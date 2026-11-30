//! The seam through which a node's graph edits land (feature 52, D4, per-step path).
//!
//! A node may return `graph_edits` output fields. At the node's end, after its typed result is
//! validated and before the scheduler routes on it, the runtime holds the key
//! ([`crate::runtime::Runtime::take_graph_edit_submissions`]): the try stays running, holds no
//! session slot and shows "landing graph edits" in the run view, while the engine hands each
//! field, one at a time, to the [`GraphEditSink`] set here. The sink makes the change and lands it
//! through the project repository; its [`GraphEditReceipt`] ends the hold. On `Landed` the
//! runtime appends `GraphEditsLanded`, then the key's finish, and the run routes; on a refusal the
//! key fails with `FailureReason::GraphEditRefused`, which is never retried automatically.
//!
//! With no sink set (the feature is off) a node returning a `graph_edits` field fails "graph edits
//! are off (graph_edits.enabled)" and nothing is submitted.

use std::collections::BTreeMap;
use std::rc::Rc;

use bongos_workflow_model::definition::{FieldType, GraphEditsDecl, LandAt, Scope};
use bongos_workflow_model::{Definition, NodeKey, RunState};
use futures::channel::oneshot;
use gpui::{App, Global, Task};
use serde_json::Value;

/// Why a node returning a `graph_edits` field fails while no sink is set.
pub const GRAPH_EDITS_OFF: &str = "graph edits are off (graph_edits.enabled)";

/// The status line of a key whose graph edits are landing.
pub const LANDING_GRAPH_EDITS: &str = "landing graph edits";

/// The prefix of a refused key's failure detail.
pub const REFUSED_PREFIX: &str = "graph edit refused";

/// The detail of the failure of a key whose graph edits were refused for `cause`.
pub fn refused_detail(cause: &str) -> String {
    format!("{REFUSED_PREFIX}: {cause}")
}

/// The change a sink made for one field: its project and change id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmittedChange {
    pub project: String,
    pub change_id: String,
}

/// One `graph_edits` field of a finished try, with what the sink needs about its run.
#[derive(Debug)]
pub struct GraphEditRequest {
    pub run_id: String,
    pub attempt: u32,
    pub node: NodeKey,
    /// The output field the batch came in.
    pub field: String,
    /// The run's workflow, which names the change's author.
    pub workflow: String,
    /// The id of the run's project; `None` for a run whose project is not a project repository.
    pub run_project: Option<String>,
    /// The run's task; empty for a run with no task.
    pub run_task: String,
    /// The declaration of the attempt's pinned definition; `None` means scope `none`.
    pub decl: Option<GraphEditsDecl>,
    /// The attempt's definition hash.
    pub definition_hash: String,
    /// The layer the run's definition came from (`shipped`, `profile` or `project`).
    pub layer: String,
    /// The field's value: `{ "project"?, "ops": [...] }`.
    pub batch: Value,
    pub land_at: LandAt,
    /// The refs the run's other nodes created, with the ids they got: what `@<ref>` names.
    pub refs: BTreeMap<String, String>,
    /// Told once the change is made and its landing asked for, so the runtime records
    /// `GraphEditsSubmitted` while the landing waits. The sink takes it.
    pub submitted: Option<oneshot::Sender<SubmittedChange>>,
}

impl GraphEditRequest {
    /// The declared scope: `none` without a declaration.
    pub fn scope(&self) -> Scope {
        self.decl
            .as_ref()
            .map_or(Scope::None, |decl| decl.scope.value)
    }

    /// Tells the runtime the change is made and its landing asked for. Once at most.
    pub fn tell_submitted(&mut self, change: SubmittedChange) {
        if let Some(sender) = self.submitted.take() {
            sender.send(change).ok();
        }
    }
}

/// How the landing of one field ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphEditReceipt {
    /// The change landed as `commit`; `created` maps each create's ref to its id.
    Landed {
        project: String,
        change_id: String,
        commit: String,
        created: BTreeMap<String, String>,
    },
    /// Nothing landed: refused before a change was made (`change` is `None`), or the change was
    /// refused, conflicted or failed a check and was abandoned first.
    Refused {
        change: Option<SubmittedChange>,
        cause: String,
    },
}

/// Lands the graph edits of one field. Runs on the main thread; the receipt resolves once the
/// landing ended, which may be long after (a landing waiting for approval waits as long as it
/// takes).
pub trait GraphEditSink: 'static {
    fn submit(&self, request: GraphEditRequest, cx: &mut App) -> Task<GraphEditReceipt>;
}

/// The sink graph edits land through, set by `bongos_graph` while `graph_edits.enabled` is true.
#[derive(Default)]
pub struct GraphEditSinks(Option<Rc<dyn GraphEditSink>>);

impl Global for GraphEditSinks {}

impl GraphEditSinks {
    /// Lands graph edits through `sink` from now on.
    pub fn set(sink: Rc<dyn GraphEditSink>, cx: &mut App) {
        cx.default_global::<Self>().0 = Some(sink);
    }

    /// No sink: a node returning a `graph_edits` field fails [`GRAPH_EDITS_OFF`].
    pub fn clear(cx: &mut App) {
        if cx.has_global::<Self>() {
            cx.global_mut::<Self>().0 = None;
        }
    }

    pub fn get(cx: &App) -> Option<Rc<dyn GraphEditSink>> {
        cx.try_global::<Self>().and_then(|sinks| sinks.0.clone())
    }

    pub fn is_set(cx: &App) -> bool {
        Self::get(cx).is_some()
    }
}

/// The `graph_edits` fields of `key`'s result that hold a batch, in the order the node declares
/// them. An optional field left out (or `null`) holds none. A result that fails the node's schema
/// holds none either: it is not a typed result, and the scheduler fails the key `node output
/// invalid` without anything landing.
pub fn graph_edit_fields(
    definition: &Definition,
    key: &NodeKey,
    result: &Value,
) -> Vec<(String, Value)> {
    let Some(node) = definition.node(&key.node) else {
        return Vec::new();
    };
    if !node
        .output
        .iter()
        .any(|field| field.field_type == FieldType::GraphEdits)
        || bongos_workflow_model::schema::check(&node.schema, result).is_err()
    {
        return Vec::new();
    }
    node.output
        .iter()
        .filter(|field| field.field_type == FieldType::GraphEdits)
        .filter_map(|field| {
            result
                .get(&field.name)
                .filter(|value| !value.is_null())
                .map(|value| (field.name.clone(), value.clone()))
        })
        .collect()
}

/// The refs the nodes of the run other than `node` created, by ref: what a batch of `node` may
/// name as `@<ref>`.
pub fn refs_of_others(state: &RunState, node: &str) -> BTreeMap<String, String> {
    state
        .graph_edits
        .iter()
        .filter(|(name, _)| name.as_str() != node)
        .flat_map(|(_, landed)| landed.created.clone())
        .collect()
}

/// `nodes.<node>.graph_edits.project`, `.commit` and `.created.<ref>` for each node whose graph
/// edits landed: what a later node's prompt may name.
pub fn add_to_scope(scope: &mut bongos_workflow_model::template::Scope, state: &RunState) {
    for (node, landed) in &state.graph_edits {
        let prefix = format!("nodes.{node}.graph_edits");
        scope.set(format!("{prefix}.project"), landed.project.clone());
        scope.set(format!("{prefix}.commit"), landed.commit.clone());
        for (name, id) in &landed.created {
            scope.set(format!("{prefix}.created.{name}"), id.clone());
        }
    }
}
