//! `create_children`: a workflow step plans the children of the branch group its run is on, in one
//! call. The children and the edges between them become one graph edit batch
//! ([`bongos_graph_model::group_children::batch`]), submitted through the graph edit sink the run's
//! graph edits land through, landing at the step. One call is one landed change: the children and
//! their edges appear together or not at all. The tool holds no lock and no marker; a call after
//! the group's finish started is refused by the landing, not here.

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
use gpui::AppContext as _;
use serde_json::{Value, json};
use settings::Settings as _;

use super::{CallOutcome, ToolHost, WriteCall};

/// The field name the call's batch carries in its request.
const FIELD: &str = "create_children";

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
                "create_children is offered only to a workflow step that declares \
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
        let facts = facts
            .run(run, &key)
            .ok_or_else(|| "this run is not live".to_string())?;
        if !facts.running {
            return Err(
                "this step has finished; create_children is refused once its finish \
                        started"
                    .to_string(),
            );
        }
        let sink = GraphEditSinks::get(cx).ok_or_else(|| GRAPH_EDITS_OFF.to_string())?;
        let batch = serde_json::to_value(&batch).map_err(|error| error.to_string())?;
        let request = GraphEditRequest {
            run_id: run.clone(),
            attempt: facts.attempt,
            node: key,
            field: FIELD.to_string(),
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
        Ok((sink, request))
    })();
    let (sink, request) = match prepared {
        Ok(prepared) => prepared,
        Err(message) => return gpui::Task::ready(CallOutcome::plain(Err(message))),
    };
    let receipt = sink.submit(request, cx);
    cx.background_spawn(async move { CallOutcome::plain(landed_reply(receipt.await)) })
}
