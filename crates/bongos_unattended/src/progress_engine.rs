//! The engine half of the progress report: the summary of a project's ledger, and the run of the
//! shipped workflow `progress report` on it in the process that holds the project's writer. The
//! command is in `progress_report`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use anyhow::{Result, anyhow};
use bongos_project_repo::StateRead;
use bongos_unattended_model::progress::{self, SummaryInput};
use bongos_workflow::{RunStatus, StartRequest, WorkflowEngine, WorkflowEvent};
use bongos_workflow_model::InputValue;
use chrono::{DateTime, Utc};
use futures::channel::oneshot;
use gpui::{App, AppContext as _, Global, Task};

use crate::decisions::read_all;
use crate::ledger::{jobs_in, lane_rows_in, ledger_of};
use crate::waiting::waiting_in;

/// A function another feature registers to add plain lines to the summary from the project's
/// state (its watcher reports, its heal log); `None` adds nothing.
pub type ProgressInput = fn(&StateRead) -> Option<String>;

/// The inputs other features add to the progress report's summary.
#[derive(Default)]
pub struct ProgressInputs(Vec<ProgressInput>);

impl Global for ProgressInputs {}

impl ProgressInputs {
    /// Adds `input` to the summary of every report.
    pub fn register(input: ProgressInput, cx: &mut App) {
        cx.default_global::<Self>().0.push(input);
    }

    fn lines(read: &StateRead, cx: &App) -> Vec<String> {
        cx.try_global::<Self>()
            .map(|inputs| inputs.0.iter().filter_map(|input| input(read)).collect())
            .unwrap_or_default()
    }
}

/// The summary of `read`'s ledger and when it starts. `hours` is the window asked for.
pub fn build_summary(
    read: &StateRead,
    hours: Option<i64>,
    extra: &[String],
    now: DateTime<Utc>,
) -> Result<String> {
    let jobs = jobs_in(read, None)?;
    let last_report = jobs
        .iter()
        .filter(|job| progress::is_report(job))
        .filter_map(|job| DateTime::parse_from_rfc3339(&job.started).ok())
        .map(|started| started.with_timezone(&Utc))
        .max();
    Ok(progress::summary(&SummaryInput {
        jobs: &jobs,
        waiting: &waiting_in(read)?,
        decisions: &read_all(read)?,
        lanes: &lane_rows_in(read)?,
        extra,
        since: progress::since(hours, last_report, now),
        now,
    }))
}

/// How a report's run ended.
enum Ended {
    Answer(String),
    Failed(String),
}

/// The report runs waiting to end, by run id.
#[derive(Default)]
struct Pending {
    waiting: Rc<RefCell<HashMap<String, oneshot::Sender<Ended>>>>,
    observing: bool,
}

impl Global for Pending {}

/// The answer of a finished run's one node: its `answer` output.
fn answer_of(engine: &WorkflowEngine, run: &str) -> Option<String> {
    let state = engine.read(|view| view.shown(run).map(|shown| shown.into_state()))?;
    let result = state
        .finished
        .iter()
        .rev()
        .find(|finished| finished.key.node == "report" && finished.result.is_some())?
        .result
        .clone()?;
    match result.get("answer").unwrap_or(&result) {
        serde_json::Value::String(text) => Some(text.clone()),
        other => Some(other.to_string()),
    }
}

fn ended(engine: &WorkflowEngine, run: &str, status: RunStatus) -> Ended {
    match status {
        RunStatus::Succeeded => match answer_of(engine, run) {
            Some(answer) => Ended::Answer(answer),
            None => Ended::Failed("the report's step gave no answer".to_string()),
        },
        RunStatus::Cancelled => Ended::Failed("the report's run was cancelled".to_string()),
        _ => {
            let detail = engine
                .read(|view| view.state(run))
                .and_then(|state| state.ended)
                .and_then(|(_, failure)| failure)
                .map(|failure| failure.detail)
                .unwrap_or_default();
            Ended::Failed(format!("the report's run failed: {detail}"))
        }
    }
}

fn observe(cx: &mut App) -> Rc<RefCell<HashMap<String, oneshot::Sender<Ended>>>> {
    let pending = cx.default_global::<Pending>();
    let waiting = pending.waiting.clone();
    if pending.observing {
        return waiting;
    }
    pending.observing = true;
    let table = waiting.clone();
    WorkflowEngine::observe(cx, move |event, cx| {
        let WorkflowEvent::Changed { run, state, .. } = event;
        if !matches!(
            state,
            RunStatus::Succeeded | RunStatus::Failed | RunStatus::Cancelled
        ) {
            return;
        }
        let Some(sender) = table.borrow_mut().remove(run) else {
            return;
        };
        if let Some(engine) = cx.try_global::<WorkflowEngine>().cloned() {
            sender.send(ended(&engine, run, *state)).ok();
        }
    });
    waiting
}

/// Builds the summary of `project`'s ledger, runs the shipped workflow `progress report` on it
/// and answers with the answer cut to ten lines. Only the process that holds the project's writer
/// can: it reads the ledger there and runs the workflow in its engine.
pub fn run_report(project: &str, hours: Option<i64>, cx: &mut App) -> Task<Result<String>> {
    let Some(ledger) = ledger_of(project, cx) else {
        return Task::ready(Err(anyhow!(
            "this process does not hold the ledger of the project"
        )));
    };
    let Some(engine) = cx.try_global::<WorkflowEngine>().cloned() else {
        return Task::ready(Err(anyhow!("this process runs no workflow engine")));
    };
    let summary = match ledger
        .writer()
        .read(|read| build_summary(read, hours, &ProgressInputs::lines(read, cx), Utc::now()))
    {
        Ok(summary) => summary,
        Err(error) => return Task::ready(Err(error)),
    };
    let request = StartRequest {
        workflow: Some(progress::WORKFLOW.to_string()),
        overrides: [("summary".to_string(), InputValue::Text(summary))].into(),
        ..StartRequest::project(engine.landing_project(project, cx))
    };
    let waiting = observe(cx);
    let run = match engine.start(request, cx) {
        Ok(run) => run,
        Err(refusal) => return Task::ready(Err(anyhow!("{refusal}"))),
    };
    let (sender, receiver) = oneshot::channel();
    waiting.borrow_mut().insert(run.clone(), sender);
    // A run that ended before it was waited for.
    if let Some(status) = engine.read(|view| view.status(&run)).filter(|status| {
        matches!(
            status,
            RunStatus::Succeeded | RunStatus::Failed | RunStatus::Cancelled
        )
    }) && let Some(sender) = waiting.borrow_mut().remove(&run)
    {
        sender.send(ended(&engine, &run, status)).ok();
    }
    cx.background_spawn(async move {
        match receiver
            .await
            .map_err(|_| anyhow!("the report's run ended without an answer"))?
        {
            Ended::Answer(answer) => Ok(progress::cut(&answer)),
            Ended::Failed(reason) => Err(anyhow!(reason)),
        }
    })
}
