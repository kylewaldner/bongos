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

/// The bounds of the two waits that state one: `wait.cleanup_tries` for a disk below its floor and
/// `wait.max_resumes` for a usage limit, as the unattended-runs settings give them (the settings
/// type itself is in a crate that depends on this one, so its content is read here).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct WaitBounds {
    pub cleanup_tries: Option<u32>,
    pub max_resumes: Option<u32>,
}

impl WaitBounds {
    fn read(cx: &App) -> Self {
        let wait = cx
            .try_global::<settings::SettingsStore>()
            .and_then(|store| store.merged_settings().unattended_runs.as_ref())
            .and_then(|unattended| unattended.wait.as_ref());
        Self {
            cleanup_tries: wait.and_then(|wait| wait.cleanup_tries),
            max_resumes: wait.and_then(|wait| wait.max_resumes),
        }
    }
}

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

fn nodes_of(state: &RunState, attempt: Option<&Path>, bounds: WaitBounds) -> Vec<NodeProgress> {
    state
        .running
        .iter()
        .map(|(key, running)| {
            let dir = attempt.map(|attempt| {
                bongos_workflow::present::run_view::try_dir(attempt, key, running.try_number)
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
                    bound: bounds.cleanup_tries,
                }),
                FailureReason::UsageLimit => Some(UncountedWait {
                    reason: wait.reason.label().to_string(),
                    count: state.resumes.get(key).copied(),
                    bound: bounds.max_resumes,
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
            modified_ms(&bongos_workflow::present::run_view::try_dir(
                attempt,
                &finished.key,
                finished.try_number,
            ))
        })
        .max()
}

/// A live run of the project, as far as picking the run to publish needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub id: String,
    pub started_by: StartedBy,
    pub parent: Option<String>,
}

/// The run that shows the job `job_run`: a live heal run of it (started by the healer, its `parent`
/// the job's run) when there is one, else the job's own run when it is live.
pub(crate) fn pick_run<'a>(job_run: &str, active: &'a [Candidate]) -> Option<&'a Candidate> {
    active
        .iter()
        .find(|run| run.started_by == StartedBy::Healer && run.parent.as_deref() == Some(job_run))
        .or_else(|| active.iter().find(|run| run.id == job_run))
}

/// What the run's record says, as the input needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RunFacts {
    pub started_by: StartedBy,
    pub created: String,
    pub test_mode: bool,
}

/// The word `started_by` publishes for `started_by` (`person`, `healer`, `lane` and so on).
fn started_by_word(started_by: StartedBy) -> String {
    serde_json::to_value(started_by)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// The input of a run from its record and state; `attempt` is its current attempt's folder.
pub(crate) fn input_of(
    facts: &RunFacts,
    state: &RunState,
    attempt: Option<&Path>,
    bounds: WaitBounds,
) -> RunInput {
    let (lifecycle_state, attention) =
        lifecycle_of(RunStatus::of(state), state.attention().as_ref());
    let log_at = attempt.and_then(|dir| modified_ms(&dir.join(EVENTS_FILE)));
    let nodes = nodes_of(state, attempt, bounds);
    let last_event_at = nodes
        .iter()
        .filter_map(|node| node.last_output_at)
        .chain(log_at)
        .max();
    let phase = nodes
        .first()
        .map(|node| format!("running {}", node.key))
        .unwrap_or_default();
    RunInput {
        lifecycle: lifecycle_state,
        attention,
        // The run log keeps no time per event: the last write of the log is when the newest one
        // happened.
        attention_since: (attention != ProgressAttention::None)
            .then_some(last_event_at)
            .flatten(),
        test_mode: facts.test_mode,
        started_by: started_by_word(facts.started_by),
        started_at: chrono::DateTime::parse_from_rfc3339(&facts.created)
            .ok()
            .map(|time| time.timestamp_millis()),
        progress_at: attempt.and_then(|dir| progress_at(state, dir)),
        last_event_at,
        time_limit_at: None,
        checked: state.finished.iter().any(|finished| finished.succeeded()),
        branch_tip: None,
        phase,
        nodes,
    }
}

/// The live run [`observe`] found: its input, and the branch of its current attempt, whose tip
/// the caller reads (a read of git is async; this is not).
pub(crate) struct Observed {
    pub input: RunInput,
    pub branch: Option<String>,
    /// The run's id.
    pub run: String,
}

/// The input of the progress of the live run of `project`'s lane whose job runs `job_run`, or of
/// a live heal run of it; `None` when the engine has no such live run.
pub(crate) fn observe(project: &str, job_run: &str, cx: &App) -> Option<Observed> {
    let engine = cx.try_global::<WorkflowEngine>()?;
    // The project of a run is the engine's to say, so it is asked outside the read.
    let candidates: Vec<Candidate> = engine.read(|view| {
        view.active_runs()
            .into_iter()
            .filter_map(|run| {
                let record = view.record(&run)?;
                Some(Candidate {
                    started_by: record.started_by,
                    parent: record.parent.clone(),
                    id: run,
                })
            })
            .collect()
    });
    let active: Vec<Candidate> = candidates
        .into_iter()
        .filter(|candidate| engine.run_project_id(&candidate.id).as_deref() == Some(project))
        .collect();
    let run = &pick_run(job_run, &active)?.id;
    let (facts, state, branch, attempt) = engine.read(|view| {
        let record = view.record(run)?;
        let state = view.state(run)?;
        let facts = RunFacts {
            started_by: record.started_by,
            created: record.created.clone(),
            test_mode: record.is_test_mode(),
        };
        let branch = record
            .current_attempt()
            .map(|attempt| attempt.branch.clone())
            .filter(|branch| !branch.is_empty());
        Some((facts, state, branch, view.current_attempt_dir(run)))
    })?;
    let input = input_of(&facts, &state, attempt.as_deref(), WaitBounds::read(cx));
    Some(Observed {
        input,
        branch,
        run: run.clone(),
    })
}

/// The commit at the tip of the run branch `branch`, read in the project's repository (the run
/// worktree is the job's to write, so no git runs in it); `None` when it cannot be read.
pub(crate) async fn branch_tip(
    git: &bongos_project_repo::Git,
    repository: &Path,
    branch: &str,
) -> Option<String> {
    let reference = format!("refs/heads/{branch}");
    git.rev_parse(repository, &reference)
        .await
        .ok()
        .map(|tip| tip.trim().to_string())
        .filter(|tip| !tip.is_empty())
}
