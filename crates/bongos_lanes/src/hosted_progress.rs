//! The live run of a hosted lane as the local workflow engine shows it, read for the progress the
//! lane publishes (`bongos_hosted::progress`). The pure part, `build`, is in `bongos_hosted`; this
//! is the thin adapter that reads the engine.
//!
//! The run is the lane's job run, or a live heal run of it (its `parent` is the job's run, started
//! by the healer), which then says `healer` in `started_by`. Times are Unix milliseconds from the
//! run's files, as the supervision snapshot reads them. A node waits on a gate or on its
//! environment; the engine's run state has no pool wait to read, so a pool wait is not published.

use std::path::Path;
use std::time::UNIX_EPOCH;

use bongos_hosted::progress::RunInput;
use bongos_lanes_model::{
    NodeProgress, ProgressAttention, ProgressLifecycle, ProgressWait, UncountedWait,
};
use bongos_workflow::runtime::EVENTS_FILE;
use bongos_workflow::{RunStatus, WorkflowEngine};
use bongos_workflow_model::record::{Attention as RunAttention, StartedBy};
use bongos_workflow_model::{FailureReason, RunState};
use gpui::App;

/// The output files of a try.
const OUTPUT_FILES: [&str; 2] = [
    bongos_workflow::runner_claude::STREAM_FILE,
    bongos_workflow::runner_program::STDOUT_FILE,
];

fn modified_ms(path: &Path) -> Option<i64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    i64::try_from(modified.duration_since(UNIX_EPOCH).ok()?.as_millis()).ok()
}

/// The lifecycle and attention of a run that shows `status`; a run that waits on a person or is
/// paused does not move by itself, so it counts as halted.
fn lifecycle_of(
    status: RunStatus,
    attention: Option<&RunAttention>,
) -> (ProgressLifecycle, ProgressAttention) {
    let attention = match attention {
        Some(RunAttention::WaitingOnWork(_)) => ProgressAttention::Prerequisite,
        Some(RunAttention::WaitingOnYou(_) | RunAttention::WaitingOnEnvironment(_)) => {
            ProgressAttention::Waiting
        }
        None => ProgressAttention::None,
    };
    match status {
        RunStatus::Queued => (ProgressLifecycle::Queued, attention),
        RunStatus::Running | RunStatus::Pausing => (ProgressLifecycle::Running, attention),
        RunStatus::Paused | RunStatus::Halted | RunStatus::WaitingOnYou => {
            (ProgressLifecycle::Halted, attention)
        }
        RunStatus::Failed => (ProgressLifecycle::Failed, ProgressAttention::Failure),
        RunStatus::Succeeded | RunStatus::Cancelled => {
            (ProgressLifecycle::Done, ProgressAttention::None)
        }
    }
}

fn nodes_of(state: &RunState, attempt: Option<&Path>) -> Vec<NodeProgress> {
    state
        .running
        .iter()
        .map(|(key, running)| {
            let dir = attempt.map(|attempt| {
                bongos_workflow::run_view::try_dir(attempt, key, running.try_number)
            });
            let last_output_at = dir.as_ref().and_then(|dir| {
                OUTPUT_FILES
                    .iter()
                    .filter_map(|file| modified_ms(&dir.join(file)))
                    .max()
            });
            let try_started_at = dir.as_deref().and_then(|dir| {
                let metadata = std::fs::metadata(dir).ok()?;
                let made = metadata.created().or_else(|_| metadata.modified()).ok()?;
                i64::try_from(made.duration_since(UNIX_EPOCH).ok()?.as_millis()).ok()
            });
            let env_wait = state.env_waits.get(&Some(key.clone()));
            let waiting = if state.open_gates.contains_key(key) {
                ProgressWait::Gate
            } else if env_wait.is_some() {
                ProgressWait::Environment
            } else {
                ProgressWait::None
            };
            let uncounted_wait = env_wait.and_then(|wait| match wait.reason {
                FailureReason::DiskBelowFloor => Some(UncountedWait {
                    reason: wait.reason.label().to_string(),
                    count: state.env_cleanups.get(&Some(key.clone())).copied(),
                    bound: None,
                }),
                FailureReason::UsageLimit => Some(UncountedWait {
                    reason: wait.reason.label().to_string(),
                    count: state.resumes.get(key).copied(),
                    bound: None,
                }),
                _ => None,
            });
            NodeProgress {
                key: key.to_string(),
                attempt: Some(running.try_number),
                waiting,
                try_started_at,
                last_output_at,
                uncounted_wait,
            }
        })
        .collect()
}

/// The newest finish of a try that succeeded, as the time its folder was last written.
fn progress_at(state: &RunState, attempt: &Path) -> Option<i64> {
    state
        .finished
        .iter()
        .filter(|finished| finished.succeeded())
        .filter_map(|finished| {
            modified_ms(&bongos_workflow::run_view::try_dir(
                attempt,
                &finished.key,
                finished.try_number,
            ))
        })
        .max()
}

/// The input of the progress of the live run of `project`'s lane whose job runs `job_run`, or of
/// a live heal run of it; `None` when the engine has no such live run.
pub(crate) fn observe(project: &str, job_run: &str, cx: &App) -> Option<RunInput> {
    let engine = cx.try_global::<WorkflowEngine>()?;
    let lifecycle = engine.lifecycle();
    let active: Vec<String> = lifecycle
        .active_runs()
        .into_iter()
        .filter(|run| engine.run_project_id(run).as_deref() == Some(project))
        .collect();
    let heal = active.iter().find(|run| {
        lifecycle.record(run).is_some_and(|record| {
            record.started_by == StartedBy::Healer && record.parent.as_deref() == Some(job_run)
        })
    });
    let run = heal.or_else(|| active.iter().find(|run| run.as_str() == job_run))?;
    let definition = lifecycle.record(run)?.clone();
    let state = lifecycle.state(run)?;
    let (lifecycle_state, attention) =
        lifecycle_of(RunStatus::of(&state), state.attention().as_ref());
    let attempt = lifecycle.current_attempt_dir(run);
    let log_at = attempt
        .as_ref()
        .and_then(|dir| modified_ms(&dir.join(EVENTS_FILE)));
    let nodes = nodes_of(&state, attempt.as_deref());
    let last_event_at = nodes
        .iter()
        .filter_map(|node| node.last_output_at)
        .chain(log_at)
        .max();
    let phase = nodes
        .first()
        .map(|node| format!("running {}", node.key))
        .unwrap_or_default();
    Some(RunInput {
        lifecycle: lifecycle_state,
        attention,
        // The run log keeps no time per event: the last write of the log is when the newest one
        // happened.
        attention_since: (attention != ProgressAttention::None)
            .then_some(last_event_at)
            .flatten(),
        test_mode: definition.is_test_mode(),
        started_by: serde_json::to_value(definition.started_by)
            .ok()
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_default(),
        started_at: chrono::DateTime::parse_from_rfc3339(&definition.created)
            .ok()
            .map(|time| time.timestamp_millis()),
        progress_at: attempt.as_deref().and_then(|dir| progress_at(&state, dir)),
        last_event_at,
        time_limit_at: None,
        checked: state.finished.iter().any(|finished| finished.succeeded()),
        branch_tip: None,
        phase,
        nodes,
    })
}
