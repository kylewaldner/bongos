//! `propose_tasks`, answered by a [`ProposalSink`] that takes a proposed task tree.
//!
//! Whoever owns the task tree registers a [`ProposalSinkGlobal`] as a gpui global; with none
//! registered the call is an error and nothing is written.

use std::sync::Arc;

use bongos_mcp_model::{
    ProposeTasksInput, ProposeTasksOutput, ProposedTask, SessionIdentity, SessionKind, parse_input,
};
use gpui::{App, AppContext as _, Task};

use super::tasks_read::{collect, target_of, unknown_task};
use super::{CallOutcome, ToolContext, ToolHost, WriteCall};

/// What `propose_tasks` says when no sink is registered.
pub const NO_SINK_TEXT: &str = "the task builder is not running";

/// Saves a proposal for a task's subtree and applies it when it may.
pub trait ProposalSink: Send + Sync {
    /// Submits `input` for the session `identity` and says whether it was applied or waits.
    fn submit(
        &self,
        identity: SessionIdentity,
        input: ProposeTasksInput,
        cx: &mut App,
    ) -> Task<Result<ProposeTasksOutput, String>>;
}

/// The registered [`ProposalSink`], set with `cx.set_global`.
pub struct ProposalSinkGlobal(pub Arc<dyn ProposalSink>);

impl gpui::Global for ProposalSinkGlobal {}

/// The ids of the existing tasks `task` and its descendants name.
fn named_ids<'a>(task: &'a ProposedTask, out: &mut Vec<&'a str>) {
    out.extend(task.id.as_deref());
    for child in &task.children {
        named_ids(child, out);
    }
}

/// `propose_tasks`: hands the proposal to the registered sink for the calling session. The root
/// is the task the input names, else the session's own task. A workflow step is held to its
/// scope on that task. The sink gets the session's identity, never anything from the input.
pub fn propose_tasks(
    host: &mut ToolHost,
    call: WriteCall,
    cx: &mut gpui::Context<ToolHost>,
) -> Task<CallOutcome> {
    let prepared = (|| -> Result<_, String> {
        let mut input: ProposeTasksInput = parse_input(call.input)?;
        let task = input
            .task
            .clone()
            .or_else(|| call.identity.task.clone())
            .ok_or_else(|| {
                "this session has no task; pass `task`, an id from list_tasks".to_string()
            })?;
        if matches!(call.identity.kind, SessionKind::Step { .. }) {
            let tree = host.snapshot(cx)?;
            let context = ToolContext {
                tree: &tree,
                identity: &call.identity,
            };
            let entries = collect(&tree);
            let entry = entries
                .iter()
                .find(|entry| entry.id == task)
                .ok_or_else(|| unknown_task(&task))?;
            context.check(&target_of(&context, entry))?;
            // Every existing task the proposal names, with the tasks its `after` and
            // `stacked_on` edges join (siblings in the same tree), is held to the scope too.
            let mut named = Vec::new();
            named_ids(&input.root, &mut named);
            for id in named {
                if let Some(entry) = entries.iter().find(|entry| entry.id == id) {
                    context.check(&target_of(&context, entry))?;
                }
            }
        }
        let sink = cx
            .try_global::<ProposalSinkGlobal>()
            .map(|global| global.0.clone())
            .ok_or_else(|| NO_SINK_TEXT.to_string())?;
        input.task = Some(task);
        Ok((sink, input))
    })();
    let (sink, input) = match prepared {
        Ok(prepared) => prepared,
        Err(message) => return Task::ready(CallOutcome::plain(Err(message))),
    };
    let submitted = sink.submit(call.identity, input, cx);
    cx.background_spawn(async move {
        let result = submitted
            .await
            .and_then(|output| serde_json::to_value(output).map_err(|error| error.to_string()));
        CallOutcome::plain(result)
    })
}
