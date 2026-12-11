//! `report_outcome`: a workflow step says what it produced.
//!
//! The report goes to the workflow engine, which validates it against the run (the path stays in
//! the node's worktree, the run is still going), delivers it as the run's outcome and marks the
//! node's outcome channel as reported. Only a step session may call the tool; the dispatcher
//! refuses chats before a handler runs. The engine is reached through an [`OutcomeReporter`]:
//! the app's [`WorkflowEngine`] global unless the host was given another.

use std::rc::Rc;

use bongos_mcp_model::{OutcomeKind, ReportOutcomeInput, SessionKind, parse_input};
use bongos_workflow::WorkflowEngine;
use bongos_workflow::outcomes::{Delivered, RunOutcome};
use bongos_workflow_model::record::NodeKey;
use gpui::{App, AppContext as _};
use serde_json::{Value, json};

use super::{CallOutcome, ToolHost, WriteCall};

/// Where a step's outcome report is recorded.
pub trait OutcomeReporter {
    /// Records `outcome` (`None` for kind `none`) for node `key` of `run`. Resolves to what it
    /// left on the task, or the validation error.
    fn report(
        &self,
        run: &str,
        key: &NodeKey,
        outcome: Option<RunOutcome>,
        cx: &mut App,
    ) -> gpui::Task<Result<Option<Delivered>, String>>;
}

impl OutcomeReporter for WorkflowEngine {
    fn report(
        &self,
        run: &str,
        key: &NodeKey,
        outcome: Option<RunOutcome>,
        cx: &mut App,
    ) -> gpui::Task<Result<Option<Delivered>, String>> {
        self.report_outcome(&run.to_string(), key, outcome, cx)
    }
}

/// The engine outcome of a report, or why the input is incomplete. `none` maps to no outcome.
pub(super) fn to_outcome(input: &ReportOutcomeInput) -> Result<Option<RunOutcome>, String> {
    let text = |field: &Option<String>, name: &str, kind: &str| {
        field
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .ok_or_else(|| format!("kind `{kind}` needs `{name}`"))
    };
    Ok(match input.kind {
        OutcomeKind::PullRequest => Some(RunOutcome::Pr {
            url: text(&input.url, "url", "pull_request")?,
            title: None,
            branch: None,
            draft: None,
        }),
        OutcomeKind::Document => Some(RunOutcome::Document {
            path: text(&input.path, "path", "document")?,
        }),
        OutcomeKind::Tasks => Some(RunOutcome::Tasks {
            path: text(&input.path, "path", "tasks")?,
        }),
        OutcomeKind::None => None,
    })
}

fn acknowledged(
    outcome: &Option<RunOutcome>,
    delivered: &Option<Delivered>,
    note: &Option<String>,
) -> Value {
    let reported = match outcome {
        Some(RunOutcome::Pr { url, .. }) => json!({ "kind": "pull_request", "url": url }),
        Some(RunOutcome::Document { path }) => json!({ "kind": "document", "path": path }),
        Some(RunOutcome::Tasks { path }) => json!({ "kind": "tasks", "path": path }),
        Some(RunOutcome::MergedPr { url }) => json!({ "kind": "merged_pr", "url": url }),
        None => json!({ "kind": "none" }),
    };
    let delivered = match delivered {
        Some(Delivered::Pr { url }) => json!({ "kind": "pull_request", "url": url }),
        Some(Delivered::Document { name }) => json!({ "kind": "document", "name": name }),
        Some(Delivered::Proposal { path }) => {
            json!({ "kind": "tasks", "path": path.display().to_string() })
        }
        None => Value::Null,
    };
    json!({ "acknowledged": true, "outcome": reported, "delivered": delivered, "note": note })
}

/// `report_outcome`: records what the step produced on its run and marks the node's outcome
/// channel as reported. The engine's refusal (a bad path, a finished run) is the tool error and
/// records nothing.
pub fn report_outcome(
    host: &mut ToolHost,
    call: WriteCall,
    cx: &mut gpui::Context<ToolHost>,
) -> gpui::Task<CallOutcome> {
    let prepared = (|| -> Result<_, String> {
        let input: ReportOutcomeInput = parse_input(call.input.clone())?;
        let SessionKind::Step { run, node, .. } = &call.identity.kind else {
            return Err("report_outcome is for workflow steps".to_string());
        };
        let key: NodeKey = node.parse().map_err(|error| format!("{error}"))?;
        let outcome = to_outcome(&input)?;
        let reporter: Rc<dyn OutcomeReporter> = match host.outcome_reporter() {
            Some(reporter) => reporter,
            None => Rc::new(
                cx.try_global::<WorkflowEngine>()
                    .cloned()
                    .ok_or_else(|| "workflows are not running".to_string())?,
            ),
        };
        Ok((run.clone(), key, outcome, reporter, input.note))
    })();
    let (run, key, outcome, reporter, note) = match prepared {
        Ok(prepared) => prepared,
        Err(message) => return gpui::Task::ready(CallOutcome::plain(Err(message))),
    };
    let report = reporter.report(&run, &key, outcome.clone(), cx);
    cx.background_spawn(async move {
        let result = report
            .await
            .map(|delivered| acknowledged(&outcome, &delivered, &note));
        CallOutcome::plain(result)
    })
}
