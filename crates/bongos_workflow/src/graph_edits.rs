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
use gpui::{App, Task};
use serde_json::Value;

use crate::extensions::EngineExtensions;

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
    /// For a run that lands at its end: the batches staged before this one, in the order the
    /// run-end change applies them, so this batch is checked on top of them.
    pub earlier: Vec<Value>,
    /// The node of each of `earlier`, in the same order: a batch of one that no longer applies on
    /// master is named by its node.
    pub earlier_nodes: Vec<String>,
    /// The changes the run's record names as submitted for this key since its last finish,
    /// landed or not (`RunState::graph_edits_since_finish`). A resumed submission that finds one
    /// of them landed (a crash after its landing, recorded or not, before the try's finish) gives
    /// that landing back instead of applying the batch again.
    pub submitted_since_finish: Vec<String>,
    /// Told once the change is made, before its landing is asked for, so the runtime records
    /// `GraphEditsSubmitted` first. The sink takes it.
    pub submitted: Option<oneshot::Sender<SubmittedNote>>,
}

/// What a sink tells the runtime once a field's change is made: the change, and where to answer
/// whether `GraphEditsSubmitted` is in the record (`Err` with the cause when it is not).
#[derive(Debug)]
pub struct SubmittedNote {
    pub change: SubmittedChange,
    pub recorded: oneshot::Sender<Result<(), String>>,
}

/// Why a change is not landed when nothing answered whether its submission was recorded.
pub const SUBMISSION_NOT_RECORDED: &str = "the run's record did not take the submission";

impl GraphEditRequest {
    /// The declared scope: `none` without a declaration.
    pub fn scope(&self) -> Scope {
        self.decl
            .as_ref()
            .map_or(Scope::None, |decl| decl.scope.value)
    }

    /// Tells the runtime the change is made, at once; the future ends once the record has
    /// `GraphEditsSubmitted` (`Ok`), or with the cause when it does not, so the sink lands the
    /// change only after the record names it. Told once at most: a request told already, or with
    /// no one to tell, is `Ok` at once.
    pub fn tell_submitted(
        &mut self,
        change: SubmittedChange,
    ) -> impl Future<Output = Result<(), String>> + use<> {
        let acked = self.submitted.take().map(|sender| {
            let (recorded, acked) = oneshot::channel();
            // A note that cannot be sent drops `recorded`, which answers `Err` below.
            sender.send(SubmittedNote { change, recorded }).ok();
            acked
        });
        async move {
            match acked {
                None => Ok(()),
                Some(acked) => acked
                    .await
                    .unwrap_or_else(|_| Err(SUBMISSION_NOT_RECORDED.to_string())),
            }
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
    /// A run that lands at its end: the batch applies on top of the run's earlier ones and is
    /// staged for the run-end change; `created` maps each create's ref to the id it got.
    Staged {
        project: String,
        created: BTreeMap<String, String>,
    },
}

/// One staged batch a run-end change is built from: a `graph_edits` field of the latest finished
/// try of a key, with the ids its try's creates got (`GraphEditsStaged`).
#[derive(Debug, Clone, PartialEq)]
pub struct StagedBatch {
    pub key: NodeKey,
    pub try_number: u32,
    pub field: String,
    pub batch: Value,
    pub created: BTreeMap<String, String>,
}

/// What the sink needs to land the graph edits of a run at its success end.
pub struct RunEndRequest {
    pub run_id: String,
    pub attempt: u32,
    /// The run's workflow, which names the change's author.
    pub workflow: String,
    pub run_project: Option<String>,
    /// The run's task; empty for a run with no task.
    pub run_task: String,
    pub decl: Option<GraphEditsDecl>,
    pub definition_hash: String,
    pub layer: String,
    /// The key the run's end is reached at: the last key that finished. The landing's status
    /// shows under it, and a failed landing fails the run there.
    pub last_key: Option<NodeKey>,
    /// The change of the last `Ending`, if it named one.
    pub change_id: Option<String>,
    /// Every change an `Ending` of the attempt named, oldest first.
    pub earlier_changes: Vec<String>,
    /// The batches to land, in the order they apply ([`run_end_batches`]).
    pub batches: Vec<StagedBatch>,
    /// Records `Ending { change_id: Some(id) }`, before the change's landing is asked for. An
    /// error (the event could not be written) abandons the change and fails the landing.
    pub record_change: Box<dyn FnOnce(&str, &mut App) -> Result<(), String>>,
    /// Whether the attempt is still at its end: false once it was cancelled, restarted or
    /// settled. Asked right before `Ending` is recorded and right before the landing is asked
    /// for, so a stop while the change is built lands nothing.
    pub current: Box<dyn Fn(&App) -> bool>,
    /// For a rebalancer run (a node uses `rebalance-verify`): the last result of that node, which
    /// holds the verified proposal, or `Null` when it never returned one ([`rebalance_verified`]).
    /// The change the sink lands is made from it, not from staged batches.
    pub verified: Option<Value>,
}

impl RunEndRequest {
    /// The declared scope: `none` without a declaration.
    pub fn scope(&self) -> Scope {
        self.decl
            .as_ref()
            .map_or(Scope::None, |decl| decl.scope.value)
    }
}

/// Lands the graph edits of one field. Runs on the main thread; the receipt resolves once the
/// landing ended, which may be long after (a landing waiting for approval waits as long as it
/// takes).
pub trait GraphEditSink: 'static {
    fn submit(&self, request: GraphEditRequest, cx: &mut App) -> Task<GraphEditReceipt>;

    /// Lands the staged graph edits of a run that reached its success end, before it ends.
    /// Idempotent by run id: a change that landed is not made again, a change whose landing was
    /// asked for is awaited again, and otherwise the change is built anew from the batches. `Ok`
    /// once they landed (or there were none); `Err` with the cause once the landing was refused
    /// and its change abandoned.
    fn before_end(&self, request: RunEndRequest, cx: &mut App) -> Task<Result<(), String>> {
        let _ = (request, cx);
        Task::ready(Ok(()))
    }

    /// The attempt of run `run_id` the sink served was cancelled or restarted: the changes the
    /// sink holds open for it are abandoned and their waits end.
    fn run_stopped(&self, run_id: &str, cx: &mut App) {
        let _ = (run_id, cx);
    }

    /// Run `run_id` was handed over to another process (48's handover): the sink drops its
    /// run-end landing of the run without touching the change, so only the process that loads
    /// the run lands it (it re-enters `before_end`). The dropped landing's wait ends with
    /// [`RUN_END_HANDED_OVER`].
    fn run_handed_over(&self, run_id: &str, cx: &mut App) {
        let _ = (run_id, cx);
    }
}

/// Why a run-end landing ended in a process that handed its run over: the other process lands.
pub const RUN_END_HANDED_OVER: &str = "the run was handed over to another process";

/// The note of a run that ends succeeded although it was cancelled while its graph edits landed:
/// the cancel came once the change held the landing lock, and the change landed.
pub const RUN_END_CANCEL_NOTE: &str = "cancel arrived after the graph edits landed";

/// The reason a run waiting at its end while its graph edits land shows, until the sink says how
/// the landing waits.
pub const RUN_END_LANDING: &str = "landing: the run's graph edits wait to land";

/// Why a run-end landing of an attempt that was cancelled or restarted ended with nothing landed.
pub const RUN_END_STOPPED: &str = "the run stopped before its graph edits landed";

/// The prefix of the failure detail of a run whose run-end landing failed.
pub const RUN_END_FAILED_PREFIX: &str = "graph edits did not land";

/// The failure of a run whose run-end landing failed with `cause`: at its last finished key, so a
/// `workflow: retry step` reruns that key and reaches the end again.
pub fn run_end_failure(state: &RunState, cause: &str) -> bongos_workflow_model::Failure {
    bongos_workflow_model::Failure::new(
        bongos_workflow_model::FailureReason::GraphEditRefused,
        last_key(state),
        format!("{RUN_END_FAILED_PREFIX}: {cause}"),
    )
}

/// The last key that finished.
pub fn last_key(state: &RunState) -> Option<NodeKey> {
    state.finished.last().map(|finished| finished.key.clone())
}

/// The batches a run-end change of the run is built from: every `graph_edits` field of the latest
/// finished try of each key that staged one (its `GraphEditsStaged`), in the order those tries
/// finished. A key whose latest try failed or staged nothing gives none, so no batch is applied
/// twice.
pub fn run_end_batches(definition: &Definition, state: &RunState) -> Vec<StagedBatch> {
    let mut latest: Vec<(usize, &bongos_workflow_model::record::FinishedNode)> = Vec::new();
    for (position, finished) in state.finished.iter().enumerate() {
        latest.retain(|(_, earlier)| earlier.key != finished.key);
        latest.push((position, finished));
    }
    let mut batches = Vec::new();
    for (_, finished) in latest {
        let staged: Vec<_> = state
            .graph_edits_staged
            .iter()
            .filter(|staged| staged.key == finished.key && staged.try_number == finished.try_number)
            .collect();
        let Some(result) = finished.result.as_ref().filter(|_| !staged.is_empty()) else {
            continue;
        };
        let created: BTreeMap<String, String> = staged
            .iter()
            .flat_map(|staged| staged.created.clone())
            .collect();
        for (field, batch) in graph_edit_fields(definition, &finished.key, result) {
            batches.push(StagedBatch {
                key: finished.key.clone(),
                try_number: finished.try_number,
                field,
                batch,
                created: created.clone(),
            });
        }
    }
    batches
}

/// For a run of a rebalancer (a node of `definition` uses `rebalance-verify`): the last result a
/// successful try of that node returned, `Null` when none did; `None` for any other run.
pub fn rebalance_verified(definition: &Definition, state: &RunState) -> Option<Value> {
    let verifiers: Vec<&str> = definition
        .nodes
        .iter()
        .filter(|node| {
            node.use_node
                .as_ref()
                .is_some_and(|used| used.value == bongos_graph_model::REBALANCE_VERIFY)
        })
        .map(|node| node.name.as_str())
        .collect();
    if verifiers.is_empty() {
        return None;
    }
    let last = state
        .finished
        .iter()
        .rev()
        .filter(|finished| finished.succeeded() && verifiers.contains(&finished.key.node.as_str()))
        .find_map(|finished| finished.result.clone());
    Some(last.unwrap_or(Value::Null))
}

/// The line a run waiting at its end shows while its graph edits land: the graph edits source's
/// status of its last key, when that says how the landing waits.
pub fn run_end_line<R: crate::runtime::Runner>(
    lifecycle: &crate::lifecycle::Lifecycle<R>,
    run: &str,
    cx: &App,
) -> Option<String> {
    let state = lifecycle.state(run)?;
    // An open gate is what a run whose landing ended waits on now.
    if state.ending.is_none() || !state.open_gates.is_empty() {
        return None;
    }
    let key = last_key(&state)?;
    crate::NodeStatusSources::landing(run, [&key], cx)
        .into_values()
        .next()
        .map(|status| status.line)
        .filter(|line| line.starts_with("landing:"))
}

/// The sink graph edits land through, set by `bongos_graph` while `graph_edits.enabled` is true,
/// held by [`EngineExtensions::graph_edit_sinks`].
pub struct GraphEditSinks;

impl GraphEditSinks {
    /// Lands graph edits through `sink` from now on.
    pub fn set(sink: Rc<dyn GraphEditSink>, cx: &mut App) {
        EngineExtensions::update(cx, |extensions| extensions.graph_edit_sinks.set(sink));
    }

    /// No sink: a node returning a `graph_edits` field fails [`GRAPH_EDITS_OFF`].
    pub fn clear(cx: &mut App) {
        if cx.has_global::<EngineExtensions>() {
            EngineExtensions::update(cx, |extensions| extensions.graph_edit_sinks.take());
        }
    }

    pub fn get(cx: &App) -> Option<Rc<dyn GraphEditSink>> {
        EngineExtensions::try_read(cx).and_then(|extensions| extensions.graph_edit_sinks.get())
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
