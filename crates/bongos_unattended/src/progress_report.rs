//! `supervision: progress report`: a plain summary of the ledger, answered in at most ten lines by
//! the shipped workflow `progress report`, and shown in a read-only buffer.
//!
//! The summary is built from ledger rows only ([`bongos_unattended_model::progress`]); the
//! workflow's one node has no tools and its prompt is the summary and one sentence, so no log
//! path, stream or transcript reaches the agent. The run is a project run of the process that
//! holds the project's writer; a window that is not the writer sends the command to it
//! (`WaitCommand::ProgressReport`) and gets the answer back. The agent's step is a ledger step row
//! of kind `Report` (the ledger builds it from the run).
//!
//! The action is hidden from the command palette while `unattended_runs.enabled` is false.

use std::any::TypeId;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use anyhow::{Result, anyhow};
use bongos_emacs::prefix_arg::{self, Meaning};
use bongos_engine_host::EngineAccesses;
use bongos_project_repo::StateRead;
use bongos_unattended_model::progress::{self, SummaryInput};
use bongos_workflow::{RunStatus, StartRequest, WorkflowEngine, WorkflowEvent};
use bongos_workflow_model::InputValue;
use chrono::{DateTime, Utc};
use futures::channel::oneshot;
use gpui::{Action as _, App, AppContext as _, Context, Global, Task, Window, actions};
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

use crate::decisions::read_all;
use crate::ledger::{jobs_in, lane_rows_in, ledger_of};
use crate::throughput_command::ONE_PROJECT_MESSAGE;
use crate::wait_command::{OFF_MESSAGE, WaitCommand, send};
use crate::waiting::waiting_in;

actions!(
    supervision,
    [
        /// Says in at most ten lines where the unattended runs stand: jobs, waits, pending
        /// decisions, lane states and failures, from the ledger. A prefix argument of n covers
        /// the last n hours; with none, the time since the last report (12 hours at first).
        ProgressReport,
    ]
);

/// The title of the report's buffer.
pub const TITLE: &str = "Progress report";

/// The file `supervision: progress report` writes in the logs directory of a debug build.
#[cfg(debug_assertions)]
pub const DUMP_FILE: &str = "progress-report.txt";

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

/// The actions of this file, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    vec![TypeId::of::<ProgressReport>()]
}

/// Declares what the action does with a prefix argument.
pub fn declare_prefix(cx: &mut App) {
    prefix_arg::declare(cx, ProgressReport::name_for_type(), Meaning::Reads);
}

/// Registers the action on a workspace.
pub fn register(workspace: &mut Workspace) {
    workspace.register_action(progress_action);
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
    let state = engine.lifecycle().shown_state(run)?;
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
                .lifecycle()
                .state(run)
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
    if let Some(status) = engine.lifecycle().status(&run).filter(|status| {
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

fn show_toast(workspace: &mut Workspace, message: &str, cx: &mut Context<Workspace>) {
    struct ProgressToast;
    workspace.show_toast(
        Toast::new(
            NotificationId::unique::<ProgressToast>(),
            message.to_string(),
        ),
        cx,
    );
}

#[cfg(debug_assertions)]
fn dump(text: &str) {
    let dir = paths::logs_dir();
    if let Err(error) =
        std::fs::create_dir_all(dir).and_then(|()| std::fs::write(dir.join(DUMP_FILE), text))
    {
        log::warn!("progress report: writing {DUMP_FILE}: {error}");
    }
}

fn progress_action(
    workspace: &mut Workspace,
    _: &ProgressReport,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let prefix = prefix_arg::take(window, cx);
    if !crate::is_enabled(cx) {
        show_toast(workspace, OFF_MESSAGE, cx);
        return;
    }
    let Some(access) = EngineAccesses::only(cx) else {
        show_toast(workspace, ONE_PROJECT_MESSAGE, cx);
        return;
    };
    let hours = prefix
        .map(|prefix| i64::from(prefix.value()))
        .filter(|hours| *hours > 0);
    let sending = send(&access, &WaitCommand::ProgressReport { hours }, cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let answer = sending.await;
        workspace
            .update_in(cx, |workspace, window, cx| match answer {
                Ok(text) => {
                    #[cfg(debug_assertions)]
                    dump(&text);
                    bongos_lanes_ui::open_text_buffer(
                        TITLE.to_string(),
                        text,
                        workspace,
                        window,
                        cx,
                    );
                }
                Err(error) => show_toast(workspace, &format!("{error:#}"), cx),
            })
            .ok();
    })
    .detach();
}
