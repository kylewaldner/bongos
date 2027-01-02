//! The workflow commands as they travel between processes. The engine runs only in the process
//! that holds a project's writer; a window that does not hold it sends the command there as a
//! [`WorkflowVerb`] with a [`WorkflowPayload`] (through the [`WorkflowRemote`] the app installs),
//! and the writer runs it with [`execute`], answering with the text to show.

use gpui::App;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use settings::Settings as _;
use std::rc::Rc;

use crate::SummaryChoices;
use crate::WorkflowsSettings;
use crate::actions::OFF_MESSAGE;
use crate::engine::WorkflowEngine;
use crate::extensions::EngineExtensions;
use crate::lifecycle::{BY_PERSON, Refusal, RunId, StartRequest};
use bongos_workflow_model::{FailureReason, UnattendedChoice, UnattendedSource};

/// The commands of the workflow engine a window (or the command line) sends to the writer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorkflowVerb {
    Start,
    Pause,
    Halt,
    Resume,
    Cancel,
    Retry,
    Restart,
    Approve,
    Revise,
    /// Cancels a built-in's start gate: its step fails with `GateCancelled` and is not retried.
    CancelGate,
    ClearFinished,
    /// Answers the run's pending sandbox ask with "run this once without a sandbox".
    AllowUnsandboxedOnce,
    /// Answers the run's pending sandbox ask with "stop".
    RefuseUnsandboxed,
}

/// The refusal of an allow from a peer that cannot attest a person.
pub const ALLOW_NEEDS_PERSON: &str =
    "allowing a run without a sandbox needs a person at a bongos window";

/// Who answered a sandbox ask from a peer that cannot attest a person (a refusal only).
pub const BY_PEER: &str = "command line";

/// What a command acts on and with. A field the sender leaves out is the default, so the command
/// line can send only the fields it has.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkflowPayload {
    /// The task at point in the sending window.
    pub task_id: Option<String>,
    /// The run asked about; else the writer takes the active run of the task, or the only one.
    pub run: Option<String>,
    /// The workflow `Start` runs; `None` is the one the task's todo names.
    pub workflow: Option<String>,
    /// `Retry` reads the definition again.
    pub fresh: bool,
    /// `Approve` with one field edited: its name and new value.
    pub edit: Option<(String, Value)>,
    /// What `Revise` asks to change.
    pub comment: Option<String>,
    /// `Start` runs unattended (`on`) or attended (`off`) by the starter's choice: the
    /// `--unattended` flag of `bongos run`. `None` is the project's setting.
    pub unattended: Option<OnOff>,
    /// Why a `Cancel` is asked: `job-time-limit` for the hosted job's deadline, `usage-limit` for
    /// a trigger run the job's usage limit cut. `None` is a person's cancel.
    pub end: Option<String>,
}

/// The `end` word of a cancel at the hosted job's deadline.
pub const END_JOB_TIME_LIMIT: &str = "job-time-limit";

/// The `end` word of a cancel of a trigger run cut by the hosted job's usage limit.
pub const END_USAGE_LIMIT: &str = "usage-limit";

/// A yes or no flag as the command line writes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnOff {
    On,
    Off,
}

impl OnOff {
    pub fn value(self) -> bool {
        self == Self::On
    }
}

/// The name of the pre-run summary's unattended choice ([`crate::SummaryChoices`]).
pub const UNATTENDED_CHOICE: &str = "unattended";

/// How this process reaches the writer of the projects it does not hold.
pub trait WorkflowRemote {
    /// Whether a command on `task_id` (or on the only run) is the business of another process's
    /// writer: this process does not run the engine for it.
    fn is_remote(&self, task_id: Option<&str>, cx: &App) -> bool;

    /// Sends the command to the writer; resolves with the text to show.
    fn send(
        &self,
        verb: WorkflowVerb,
        payload: WorkflowPayload,
        cx: &mut App,
    ) -> gpui::Task<anyhow::Result<String>>;
}

/// The installed [`WorkflowRemote`], if the app has one, held by
/// [`EngineExtensions::workflow_remote`].
pub struct InstalledWorkflowRemote;

impl InstalledWorkflowRemote {
    pub fn install(remote: Rc<dyn WorkflowRemote>, cx: &mut App) {
        EngineExtensions::update(cx, |extensions| extensions.workflow_remote.set(remote));
    }

    pub fn get(cx: &App) -> Option<Rc<dyn WorkflowRemote>> {
        EngineExtensions::try_read(cx)?.workflow_remote.get()
    }
}

/// What a window that does not hold the writer sends for a `workflow: resume` of a run its judge
/// halted: the run, the task at point and the person at its keyboard. 48's resume carries no
/// person, so unattended runs install their own command for it ([`InstalledJudgePass`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JudgePass {
    pub run: RunId,
    pub task_id: Option<String>,
    pub person: String,
}

/// Sends a [`JudgePass`] to the writer; resolves with the text to show.
pub type JudgePassSender = Rc<JudgePassFn>;

/// The function behind a [`JudgePassSender`].
pub type JudgePassFn = dyn Fn(JudgePass, &mut App) -> gpui::Task<anyhow::Result<String>>;

/// The installed [`JudgePassSender`], if unattended runs installed one, held by
/// [`EngineExtensions::judge_pass`].
pub struct InstalledJudgePass;

impl InstalledJudgePass {
    pub fn install(sender: JudgePassSender, cx: &mut App) {
        EngineExtensions::update(cx, |extensions| extensions.judge_pass.set(sender));
    }

    pub fn get(cx: &App) -> Option<JudgePassSender> {
        EngineExtensions::try_read(cx)?.judge_pass.get()
    }
}

/// The run `payload` asks about: the one it names, else the active run of its task, else the only
/// active run.
fn run_of(engine: &WorkflowEngine, payload: &WorkflowPayload) -> Result<RunId, String> {
    if let Some(run) = &payload.run {
        return Ok(run.clone());
    }
    if let Some(run) = payload
        .task_id
        .as_deref()
        .and_then(|task| engine.active_run_id(task))
    {
        return Ok(run);
    }
    match engine.active_runs().as_slice() {
        [only] => Ok(only.clone()),
        _ => Err(crate::commands::NO_RUN.to_string()),
    }
}

fn refused(refusal: Refusal) -> String {
    refusal.to_string()
}

/// Starts the run a `Start` asks for. The `unattended` flag is the starter's choice (source
/// `Start`); with none the engine records the project's. Returns the run and the pre-run summary's
/// choice lines (`unattended: on (your choice)`), which a headless start prints before the run id.
fn start_run(
    engine: &WorkflowEngine,
    payload: WorkflowPayload,
    cx: &mut App,
) -> Result<(crate::RunId, Vec<String>), String> {
    let task = payload
        .task_id
        .clone()
        .ok_or_else(|| crate::commands::NO_TASK.to_string())?;
    let mut request = StartRequest {
        workflow: payload.workflow,
        ..StartRequest::new(task)
    };
    let mut toggled = std::collections::BTreeMap::new();
    if let Some(flag) = payload.unattended {
        request.unattended = Some(UnattendedChoice {
            value: flag.value(),
            source: UnattendedSource::Start,
        });
        toggled.insert(UNATTENDED_CHOICE.to_string(), flag.value());
    }
    let run = engine.start(request, cx).map_err(refused)?;
    let project = engine
        .live_run_index()
        .project_of(&run)
        .map(|repo| repo.location().id.clone());
    let lines = SummaryChoices::read(project.as_deref(), &toggled, cx)
        .into_iter()
        .map(|(_, choice)| choice.line())
        .collect();
    Ok((run, lines))
}

/// The answer to a start: the summary's choice lines, then `text`.
fn start_answer(lines: &[String], text: String) -> String {
    lines
        .iter()
        .cloned()
        .chain(std::iter::once(text))
        .collect::<Vec<_>>()
        .join("\n")
}

/// [`execute`] for a command that waits for the engine's answer: a start resolves only once the
/// run's start preflight answered, with the refusal when it refused (the problems, one per
/// line), or "run <id> is waiting on the environment: <first problem>" when the refused run waits
/// instead of ending; every other verb resolves at once.
pub fn execute_awaited(
    verb: WorkflowVerb,
    payload: WorkflowPayload,
    person: bool,
    cx: &mut App,
) -> gpui::Task<Result<String, String>> {
    if verb != WorkflowVerb::Start || !WorkflowsSettings::get_global(cx).enabled {
        return gpui::Task::ready(execute(verb, payload, person, cx));
    }
    let Some(engine) = WorkflowEngine::ensure(cx) else {
        return gpui::Task::ready(Err(OFF_MESSAGE.to_string()));
    };
    let (run, lines) = match start_run(&engine, payload, cx) {
        Ok(started) => started,
        Err(message) => return gpui::Task::ready(Err(message)),
    };
    let started = engine.started(&run);
    cx.spawn(async move |_| match started.await? {
        crate::StartOutcome::Started => Ok(start_answer(&lines, format!("Started the run {run}"))),
        // The run exists and goes on by itself once the environment is fixed: not a refusal.
        crate::StartOutcome::Waiting(text) => Ok(start_answer(&lines, text)),
    })
}

/// Runs `verb` in this process's engine, as the writer. Resolves with the text to show: what
/// was done, or the engine's refusal. `person` is whether the sender may attest a person at a
/// bongos window (the host passes `may_attest_person` of its peer): an allow to run without the
/// sandbox from any other sender is refused before anything is read; a refusal is taken from
/// anyone; and every verb that closes or cancels a gate refuses a built-in's start gate without
/// one.
pub fn execute(
    verb: WorkflowVerb,
    payload: WorkflowPayload,
    person: bool,
    cx: &mut App,
) -> Result<String, String> {
    if verb == WorkflowVerb::AllowUnsandboxedOnce && !person {
        return Err(ALLOW_NEEDS_PERSON.to_string());
    }
    if !WorkflowsSettings::get_global(cx).enabled {
        return Err(OFF_MESSAGE.to_string());
    }
    let engine = WorkflowEngine::ensure(cx).ok_or_else(|| OFF_MESSAGE.to_string())?;
    if verb == WorkflowVerb::Start {
        return start_run(&engine, payload, cx)
            .map(|(run, lines)| start_answer(&lines, format!("Started the run {run}")));
    }
    if verb == WorkflowVerb::ClearFinished {
        let outcome = engine.clear_finished(cx);
        return if outcome.cleared.is_empty() && outcome.failed.is_empty() {
            Ok("No finished runs to clear".to_string())
        } else {
            let mut notes = vec![format!("Cleared {} finished runs", outcome.cleared.len())];
            notes.extend(
                outcome
                    .failed
                    .iter()
                    .map(|(run, error)| format!("Could not clear run {run}: {error}")),
            );
            Ok(notes.join(". "))
        };
    }
    let run = run_of(&engine, &payload)?;
    match verb {
        WorkflowVerb::Pause => engine
            .pause(&run, cx)
            .map(|()| "Pausing: running steps finish first".to_string())
            .map_err(refused),
        WorkflowVerb::Halt => engine
            .halt(&run, cx)
            .map(|()| "Halted".to_string())
            .map_err(refused),
        WorkflowVerb::Resume => engine
            .resume(&run, cx)
            .map(|()| "Workflow run resumed".to_string())
            .map_err(refused),
        WorkflowVerb::Cancel => match payload.end.as_deref() {
            Some(END_JOB_TIME_LIMIT) => engine.cancel_ending(&run, FailureReason::JobTimeLimit, cx),
            Some(END_USAGE_LIMIT) => engine.cancel_ending(&run, FailureReason::UsageLimit, cx),
            _ => engine.cancel(&run, cx),
        }
        .map(|()| "Workflow run cancelled".to_string())
        .map_err(refused),
        WorkflowVerb::Retry => engine
            .retry(&run, None, payload.fresh, cx)
            .map(|()| "Retrying the failed step".to_string())
            .map_err(refused),
        WorkflowVerb::Restart => engine
            .restart(&run, cx)
            .map(|_| "Workflow run restarted".to_string())
            .map_err(refused),
        WorkflowVerb::Approve => {
            let key = engine
                .open_gates(&run)
                .into_iter()
                .next()
                .ok_or_else(|| "The run is not waiting at a gate".to_string())?;
            engine
                .refuse_unattested(&run, &key, person)
                .map_err(refused)?;
            engine
                .approve(&run, &key, payload.edit, cx)
                .map(|()| "Approved".to_string())
                .map_err(refused)
        }
        WorkflowVerb::Revise => {
            let key = engine
                .open_gates(&run)
                .into_iter()
                .next()
                .ok_or_else(|| "The run is not waiting at a gate".to_string())?;
            engine
                .refuse_unattested(&run, &key, person)
                .map_err(refused)?;
            engine
                .revise(&run, &key, payload.comment.unwrap_or_default(), cx)
                .map(|()| "Sent back for revision".to_string())
                .map_err(refused)
        }
        WorkflowVerb::CancelGate => {
            let key = engine
                .start_gates(&run)
                .into_iter()
                .next()
                .ok_or_else(|| crate::commands::NO_START_GATE.to_string())?;
            engine
                .refuse_unattested(&run, &key, person)
                .map_err(refused)?;
            engine
                .cancel_gate(&run, &key, cx)
                .map(|()| crate::commands::GATE_CANCELLED.to_string())
                .map_err(refused)
        }
        WorkflowVerb::AllowUnsandboxedOnce => engine
            .answer_unsandboxed(&run, true, BY_PERSON, cx)
            .map(|()| "Allowed this run to go without a sandbox".to_string())
            .map_err(refused),
        WorkflowVerb::RefuseUnsandboxed => {
            let by = if person { BY_PERSON } else { BY_PEER };
            engine
                .answer_unsandboxed(&run, false, by, cx)
                .map(|()| "Stopped: nothing ran without a sandbox".to_string())
                .map_err(refused)
        }
        WorkflowVerb::Start | WorkflowVerb::ClearFinished => unreachable!("handled above"),
    }
}
