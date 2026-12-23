//! `create_children`: a workflow step plans the children of the branch group its run is on, in one
//! call. The children and the edges between them become one graph edit batch
//! ([`bongos_graph_model::group_children::batch`]), submitted through the graph edit sink the run's
//! graph edits land through, landing at the step. One call is one landed change: the children and
//! their edges appear together or not at all.
//!
//! Each call is its own submission: its field is `create_children#<token>`, a token no other call
//! has, so the sink never takes an earlier call's landed change for this one's (the sink matches
//! a re-submission by key, attempt and field). The calls of one step land one at a time, in the
//! order they came. A call is refused once the step's try finished, and while the try's own graph
//! edit fields land (the key is still running then); this tool checks both, before it waits for
//! the step's earlier calls and again after.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use bongos_graph_model::group_children::{ChildrenRequest, batch};
use bongos_graph_model::ops::TaskRef;
use bongos_mcp_model::{CreateChildrenInput, SessionKind, parse_input};
use bongos_work::group_settings::TaskGroupsSettings;
use bongos_work_model::groups;
use bongos_workflow::graph_edits::GRAPH_EDITS_OFF;
use bongos_workflow::{GraphEditReceipt, GraphEditRequest, GraphEditSinks, live_run_index};
use bongos_workflow_model::NodeKey;
use bongos_workflow_model::definition::{GraphEditsDecl, LandAt};
use futures::FutureExt as _;
use futures::future::{LocalBoxFuture, Shared};
use serde_json::{Value, json};
use settings::Settings as _;

use super::{CallOutcome, ToolHost, WriteCall};

/// The start of the field name each call's batch carries in its request.
const FIELD: &str = "create_children";

/// The last call of each step, by run and node: its token, and a future that ends when it ends.
/// The next call of the step waits for it.
pub(crate) type ChildrenCalls =
    Rc<RefCell<BTreeMap<(String, String), (u64, Shared<LocalBoxFuture<'static, ()>>)>>>;

/// What the call needs to know about the run of the calling step.
#[derive(Clone, Debug, PartialEq)]
pub struct ChildrenRun {
    pub attempt: u32,
    pub workflow: String,
    pub run_project: Option<String>,
    pub run_task: String,
    pub decl: Option<GraphEditsDecl>,
    pub definition_hash: String,
    pub layer: String,
    /// The step's try is running: false once it finished, or the run ended.
    pub running: bool,
    /// The step's try finished and its graph edit fields are landing: the key still counts as
    /// running until they landed.
    pub landing: bool,
}

impl ChildrenRun {
    /// Why a call of the step is refused now; `None` while its try runs.
    fn refusal(&self) -> Option<String> {
        if !self.running {
            return Some(
                "this step has finished; create_children is refused once its finish started"
                    .to_string(),
            );
        }
        if self.landing {
            return Some(
                "this step has finished and its graph edits are landing; create_children is \
                 refused once its finish started"
                    .to_string(),
            );
        }
        None
    }
}

/// Where the facts of a run come from: the workflow engine's live runs unless the host was given
/// another.
pub trait ChildrenRunSource {
    fn run(&self, run: &str, key: &NodeKey) -> Option<ChildrenRun>;
}

struct LiveRuns;

impl ChildrenRunSource for LiveRuns {
    fn run(&self, run: &str, key: &NodeKey) -> Option<ChildrenRun> {
        let index = live_run_index()?;
        let live = index.live_run(run)?;
        let run_project = index.project_of(run).map(|repo| repo.location().id.clone());
        Some(ChildrenRun {
            attempt: live.attempt.n,
            workflow: live.record.workflow.clone(),
            run_project,
            run_task: live.record.task_id.clone(),
            decl: live.definition.graph_edits.clone(),
            definition_hash: live.attempt.definition_hash.clone(),
            layer: live.record.layer.clone(),
            running: live.state.running.contains_key(key)
                && live.state.ended.is_none()
                && !live.state.cancelled,
            landing: live.landing.contains(key),
        })
    }
}

/// What a landed call answers: the new task ids by ref.
fn landed_reply(receipt: GraphEditReceipt) -> Result<Value, String> {
    match receipt {
        GraphEditReceipt::Landed {
            project,
            change_id,
            commit,
            created,
        } => Ok(json!({
            "created": created,
            "project": project,
            "change": change_id,
            "commit": commit,
        })),
        GraphEditReceipt::Refused { cause, .. } => Err(format!("nothing was created: {cause}")),
        GraphEditReceipt::Staged { .. } => {
            Err("nothing was created: the change was staged instead of landed".to_string())
        }
    }
}

/// `create_children`: see the module documentation.
pub fn create_children(
    host: &mut ToolHost,
    call: WriteCall,
    cx: &mut gpui::Context<ToolHost>,
) -> gpui::Task<CallOutcome> {
    let prepared = (|| -> Result<_, String> {
        let input: CreateChildrenInput = parse_input(call.input.clone())?;
        let SessionKind::Step {
            run,
            node,
            own_subtree_edits,
            ..
        } = &call.identity.kind
        else {
            return Err("create_children is for workflow steps".to_string());
        };
        if !own_subtree_edits {
            return Err(
                "create_children is offered only to a step of a workflow that declares \
                 graph edits of scope own-subtree"
                    .to_string(),
            );
        }
        if !TaskGroupsSettings::try_get(cx).is_some_and(|groups| groups.branches) {
            return Err("task group branches are off (task_groups.branches)".to_string());
        }
        let own = call.identity.task.clone().ok_or_else(|| {
            "this run has no task, so there is no group to create children under".to_string()
        })?;
        if let Some(named) = &input.group
            && *named != own
        {
            return Err(format!(
                "create_children works on this run's own group `{own}`, not `{named}`"
            ));
        }
        let tree = host.snapshot(cx)?;
        let task = tree
            .task_by_id(&own)
            .ok_or_else(|| format!("unknown task `{own}`"))?;
        if !groups::is_branch_group(task) {
            return Err(format!(
                "`{own}` is not a branch group, so it takes no children from this tool"
            ));
        }
        let mut request = call.input.clone();
        if let Some(object) = request.as_object_mut() {
            object.remove("group");
        }
        let request: ChildrenRequest = parse_input(request)?;
        let batch =
            batch(TaskRef::Id(own.clone()), request).map_err(|refusal| refusal.to_string())?;
        let key: NodeKey = node.parse().map_err(|error| format!("{error}"))?;
        let facts: Rc<dyn ChildrenRunSource> = host
            .children_run_source()
            .unwrap_or_else(|| Rc::new(LiveRuns));
        let source = facts;
        let facts = source
            .run(run, &key)
            .ok_or_else(|| NOT_LIVE.to_string())?;
        if let Some(refusal) = facts.refusal() {
            return Err(refusal);
        }
        let sink = GraphEditSinks::get(cx).ok_or_else(|| GRAPH_EDITS_OFF.to_string())?;
        let batch = serde_json::to_value(&batch).map_err(|error| error.to_string())?;
        let token: u64 = rand::random();
        let request = GraphEditRequest {
            run_id: run.clone(),
            attempt: facts.attempt,
            node: key,
            field: format!("{FIELD}#{token:016x}"),
            workflow: facts.workflow,
            run_project: facts.run_project,
            run_task: facts.run_task,
            decl: facts.decl,
            definition_hash: facts.definition_hash,
            layer: facts.layer,
            batch,
            land_at: LandAt::Step,
            refs: Default::default(),
            earlier: Vec::new(),
            earlier_nodes: Vec::new(),
            submitted_since_finish: Vec::new(),
            submitted: None,
        };
        Ok((sink, request, source, token, (run.clone(), node.clone())))
    })();
    let (sink, request, source, token, step) = match prepared {
        Ok(prepared) => prepared,
        Err(message) => return gpui::Task::ready(CallOutcome::plain(Err(message))),
    };
    // This call is now the step's last: the next one waits for it, as it waits for the one before.
    let calls = host.children_calls();
    let (done, ended) = futures::channel::oneshot::channel::<()>();
    let ended: LocalBoxFuture<'static, ()> = async move {
        ended.await.ok();
    }
    .boxed_local();
    let earlier = calls
        .borrow_mut()
        .insert(step.clone(), (token, ended.shared()))
        .map(|(_, earlier)| earlier);
    cx.spawn(async move |_, cx| {
        if let Some(earlier) = earlier {
            earlier.await;
        }
        // The try may have finished while the earlier calls landed.
        let refusal = match source.run(&request.run_id, &request.node) {
            Some(facts) => facts.refusal(),
            None => Some(NOT_LIVE.to_string()),
        };
        let result = match refusal {
            Some(refusal) => Err(refusal),
            None => {
                let receipt = cx.update(|cx| sink.submit(request, cx));
                landed_reply(receipt.await)
            }
        };
        done.send(()).ok();
        let mut calls = calls.borrow_mut();
        if calls.get(&step).is_some_and(|(last, _)| *last == token) {
            calls.remove(&step);
        }
        CallOutcome::plain(result)
    })
}

/// Why a call of a run the engine does not hold is refused.
const NOT_LIVE: &str = "this run is not live";
