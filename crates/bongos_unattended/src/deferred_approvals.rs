//! Deferred approvals: what an unattended run does while its project's authority gives approvals
//! in a verified window elsewhere ([`AuthoritySystem::approvals_here`] is false, as under a
//! github authority).
//!
//! A run that waits for a person's approval (a step blocked on the stop list, an open gate) or
//! took a decision a person has not accepted yet is not let go on by itself: its task is halted
//! with the reason, which reads as [`Attention::WaitingOnYou`] ("needs you"). The halt is kept in
//! the run's own append-only log, [`DEFERRED_LOG`] in its run directory, before the run is halted
//! in the engine, so a crash between the two writes or a restart shows it again ([`attention`])
//! and halts the run again ([`restore`]).
//!
//! Only a verified window, where approvals are given, releases a halted task ([`release`]): the
//! release swaps the task's ref on the shared state at the version it read, so of two releases
//! of one task exactly one goes through; then it appends the release to the log and resumes the
//! run. Every approve and grant path of this engine refuses meanwhile with
//! [`APPROVALS_DEFERRED`].
//!
//! Nothing here turns itself on: the caller asks with the project's opened authority system.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail};
use bongos_project_repo::{AuthoritySystem, RecordWrite, SharedState, StateError};
use bongos_project_repo_model::authority::RecordKey;
use bongos_unattended_model::decisions::{Decision, DecisionStatus};
use bongos_workflow::{RunId, WorkflowEngine};
use bongos_workflow_model::{Attention, RunState};
use chrono::{DateTime, SecondsFormat, Utc};
use gpui::App;
use serde::{Deserialize, Serialize};

pub use bongos_project_repo::APPROVALS_DEFERRED;

/// The run's log of deferred-approval halts and releases, in its run directory: one JSON entry a
/// line, only ever appended to.
pub const DEFERRED_LOG: &str = "deferred-approvals.jsonl";

/// What a release says when the run has no halt to release (never halted, or released already).
pub const NOT_HALTED: &str = "the run is not halted for a person's approval";

/// What a release says when another window released the task first.
pub const RELEASED_ELSEWHERE: &str = "another window released this task first";

/// One line of the log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "entry", rename_all = "snake_case")]
pub enum LogEntry {
    /// The task was halted for a person: `reason` is what waits for them.
    Halted { reason: String, at: String },
    /// A person at a verified window released it.
    Released { by: String, at: String },
}

/// The deferred-approval log of one run.
#[derive(Clone, Debug)]
pub struct DeferredLog {
    path: PathBuf,
}

impl DeferredLog {
    /// The log of the run whose directory is `run_dir`.
    pub fn of_run_dir(run_dir: &Path) -> Self {
        Self {
            path: run_dir.join(DEFERRED_LOG),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Every entry, oldest first; none when the log does not exist. A line that does not read (a
    /// write a crash cut short) is skipped.
    pub fn entries(&self) -> Result<Vec<LogEntry>> {
        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", self.path.display()));
            }
        };
        Ok(text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .filter_map(|line| match serde_json::from_str(line) {
                Ok(entry) => Some(entry),
                Err(error) => {
                    log::warn!(
                        "deferred approvals: skipping a line of {} that does not read: {error}",
                        self.path.display()
                    );
                    None
                }
            })
            .collect())
    }

    /// The reason of the halt still open: the last `Halted` with no `Released` after it.
    pub fn open_halt(&self) -> Result<Option<String>> {
        let mut open = None;
        for entry in self.entries()? {
            match entry {
                LogEntry::Halted { reason, .. } => open = Some(reason),
                LogEntry::Released { .. } => open = None,
            }
        }
        Ok(open)
    }

    /// Appends `entry` and syncs it to the disk before answering.
    fn append(&self, entry: &LogEntry) -> Result<()> {
        let mut line = serde_json::to_string(entry).context("serializing a deferred approval")?;
        line.push('\n');
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .with_context(|| format!("opening {}", self.path.display()))?;
        // A line cut short by an earlier crash would swallow this one: start on a line of its own.
        let length = file.metadata().map(|meta| meta.len()).unwrap_or(0);
        if length > 0 {
            let text = std::fs::read(&self.path).unwrap_or_default();
            if text.last() != Some(&b'\n') {
                line.insert(0, '\n');
            }
        }
        file.write_all(line.as_bytes())
            .and_then(|()| file.sync_data())
            .with_context(|| format!("appending to {}", self.path.display()))
    }
}

/// How a run is halted and resumed in the engine.
pub trait RunHalts {
    /// Whether the engine has the run halted now.
    fn is_halted(&self, run: &str) -> bool;
    /// Halts the run in the engine (its own event log).
    fn halt(&mut self, run: &str) -> Result<()>;
    /// Resumes the halted run.
    fn resume(&mut self, run: &str) -> Result<()>;
}

/// The workflow engine of this process, as [`RunHalts`].
pub struct EngineHalts<'a> {
    pub engine: &'a WorkflowEngine,
    pub cx: &'a mut App,
}

impl RunHalts for EngineHalts<'_> {
    fn is_halted(&self, run: &str) -> bool {
        self.engine
            .lifecycle()
            .state(run)
            .is_some_and(|state| state.halted)
    }

    fn halt(&mut self, run: &str) -> Result<()> {
        let run: RunId = run.to_string();
        self.engine
            .halt(&run, self.cx)
            .map_err(|refusal| anyhow!("{refusal:?}"))
    }

    fn resume(&mut self, run: &str) -> Result<()> {
        let run: RunId = run.to_string();
        self.engine
            .resume(&run, self.cx)
            .map_err(|refusal| anyhow!("{refusal:?}"))
    }
}

/// Whether `system` defers approvals to a verified window elsewhere.
pub fn deferred(system: &dyn AuthoritySystem) -> bool {
    !system.approvals_here()
}

/// What `run` waits on a person's approval for, as `state` and the decisions store say: each
/// step blocked on the stop list, each open gate, and each decision of the run still pending.
pub fn pending_reasons(run: &str, state: &RunState, decisions: &[Decision]) -> Vec<String> {
    let blocked = state
        .blocked
        .values()
        .map(|stop| format!("stop list, {}", stop.label()));
    let gates = state.open_gates.iter().map(|(key, question)| {
        if question.is_empty() {
            format!("gate at {}", key.node)
        } else {
            format!("gate at {}: {question}", key.node)
        }
    });
    let decided = decisions
        .iter()
        .filter(|decision| decision.run == run && decision.status == DecisionStatus::Pending)
        .map(|decision| {
            format!(
                "decision {}: {} (took {})",
                decision.id, decision.question, decision.default
            )
        });
    blocked.chain(gates).chain(decided).collect()
}

/// The text a halt for `reason` shows.
pub fn halt_text(reason: &str) -> String {
    format!("Waiting on you: {reason}; {APPROVALS_DEFERRED}")
}

/// What the run waits on: its open deferred-approval halt first, as "needs you", then what its
/// state says.
pub fn attention(log: &DeferredLog, state: &RunState) -> Result<Option<Attention>> {
    Ok(match log.open_halt()? {
        Some(reason) => Some(Attention::WaitingOnYou(halt_text(&reason))),
        None => state.attention(),
    })
}

fn rfc3339(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Halts `run` for a person while `system` defers approvals and it has something pending: the
/// halt goes to the log first, then the engine halts the run. A run whose log already holds an
/// open halt is only halted again in the engine when it is not. The attention the run shows;
/// `None` (and nothing written) when approvals are given here or nothing waits.
pub fn defer_run(
    system: &dyn AuthoritySystem,
    run: &str,
    log: &DeferredLog,
    state: &RunState,
    decisions: &[Decision],
    halts: &mut dyn RunHalts,
    at: DateTime<Utc>,
) -> Result<Option<Attention>> {
    if !deferred(system) {
        return Ok(None);
    }
    if log.open_halt()?.is_none() {
        let reasons = pending_reasons(run, state, decisions);
        if reasons.is_empty() {
            return Ok(None);
        }
        log.append(&LogEntry::Halted {
            reason: reasons.join("; "),
            at: rfc3339(at),
        })?;
    }
    restore(log, run, halts)?;
    attention(log, state)
}

/// After a restart (or a crash between the log and the engine's halt): halts `run` in the engine
/// again when its log holds an open halt and the engine does not have it halted. Whether it did.
pub fn restore(log: &DeferredLog, run: &str, halts: &mut dyn RunHalts) -> Result<bool> {
    if log.open_halt()?.is_none() || halts.is_halted(run) {
        return Ok(false);
    }
    halts.halt(run)?;
    Ok(true)
}

/// The task a release swaps the ref of, on the project's shared state.
pub struct TaskRef<'a> {
    pub state: &'a dyn SharedState,
    pub task: &'a str,
}

/// Releases the halted `run` as `by`, a person at a verified window of the engine whose view of
/// the authority is `system`: refused with [`APPROVALS_DEFERRED`] where approvals are not given,
/// and with [`NOT_HALTED`] when the log holds no open halt. With `task_ref`, the task's ref is
/// swapped at the version just read (its body unchanged), so of two releases of one task the
/// one whose swap loses is refused with [`RELEASED_ELSEWHERE`] and writes nothing. Then the
/// release is appended to the log and `resume` resumes the run.
pub async fn release(
    system: &dyn AuthoritySystem,
    task_ref: Option<TaskRef<'_>>,
    log: &DeferredLog,
    run: &str,
    by: &str,
    at: DateTime<Utc>,
    resume: impl FnOnce(&str) -> Result<()>,
) -> Result<()> {
    if deferred(system) {
        bail!(APPROVALS_DEFERRED);
    }
    if log.open_halt()?.is_none() {
        bail!(NOT_HALTED);
    }
    if let Some(TaskRef { state, task }) = task_ref {
        let key = RecordKey::Task(task.to_string())
            .validated()
            .map_err(|error| anyhow!("the task {task} has no ref: {error}"))?;
        let fresh = state.read_fresh(std::slice::from_ref(&key)).await?;
        if let Some(record) = fresh.get(&key) {
            let swapped = state
                .swap(vec![RecordWrite {
                    key: key.clone(),
                    expected: Some(record.version.clone()),
                    body: Some(record.body.clone()),
                }])
                .await;
            match swapped {
                Ok(_) => {}
                Err(StateError::Contention { .. }) => bail!(RELEASED_ELSEWHERE),
                Err(error) => return Err(error.into()),
            }
        }
    }
    // A release of this process that went first while the ref was read.
    if log.open_halt()?.is_none() {
        bail!(RELEASED_ELSEWHERE);
    }
    log.append(&LogEntry::Released {
        by: by.to_string(),
        at: rfc3339(at),
    })?;
    resume(run)
}
