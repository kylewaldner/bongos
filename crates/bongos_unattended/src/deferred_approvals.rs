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
//! Only a verified window, where approvals are given, releases a halted task ([`release`], with a
//! [`Releaser`]; any other caller is refused with [`APPROVALS_DEFERRED`]): the release swaps the
//! task's ref on the shared state at the version it read, counting the release in its body, so
//! of two releases of one task exactly one goes through; then it appends the release to the log,
//! resumes the run and appends the resume. A crash between the release and the resume is
//! resumed by [`restore`]. Every approve and grant path of this engine refuses meanwhile with
//! [`APPROVALS_DEFERRED`].
//!
//! Nothing here turns itself on: the caller asks with the project's opened authority system.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail};
use bongos_project_repo::{AuthoritySystem, PeerIdentity, RecordWrite, SharedState, StateError};
use bongos_project_repo_model::authority::RecordKey;
use bongos_unattended_model::decisions::{Decision, DecisionStatus};
use bongos_work_model::PersonAtKeyboard;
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
    /// The released run was resumed in the engine.
    Resumed { at: String },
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
                LogEntry::Resumed { .. } => {}
            }
        }
        Ok(open)
    }

    /// Whether the latest entry is a release with no resume after it: a crash came between the
    /// two writes.
    pub fn released_unresumed(&self) -> Result<bool> {
        Ok(matches!(
            self.entries()?.last(),
            Some(LogEntry::Released { .. })
        ))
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
    restore(log, run, halts, at)?;
    attention(log, state)
}

/// What [`restore`] did to a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Restored {
    /// The engine already matched the log.
    Nothing,
    /// The log holds an open halt the engine did not have: the run was halted again.
    Halted,
    /// The log's latest entry is a release the run was not resumed after while the engine still
    /// had it halted: the run was resumed.
    Resumed,
}

/// After a restart (or a crash between two writes): halts `run` in the engine again when its log
/// holds an open halt and the engine does not have it halted, and resumes it when the log's
/// latest entry is a release with no resume after it and the engine still has it halted (the
/// resume is then appended). A release whose run the engine already runs only gets its resume
/// appended, so it is not resumed again.
pub fn restore(
    log: &DeferredLog,
    run: &str,
    halts: &mut dyn RunHalts,
    at: DateTime<Utc>,
) -> Result<Restored> {
    if log.open_halt()?.is_some() {
        if halts.is_halted(run) {
            return Ok(Restored::Nothing);
        }
        halts.halt(run)?;
        return Ok(Restored::Halted);
    }
    if !log.released_unresumed()? {
        return Ok(Restored::Nothing);
    }
    let restored = if halts.is_halted(run) {
        halts.resume(run)?;
        Restored::Resumed
    } else {
        Restored::Nothing
    };
    log.append(&LogEntry::Resumed { at: rfc3339(at) })?;
    Ok(restored)
}

/// The task a release swaps the ref of, on the project's shared state.
pub struct TaskRef<'a> {
    pub state: &'a dyn SharedState,
    pub task: &'a str,
}

/// Who asks to release a halted task. Only a verified window may, whatever the project's
/// authority says of this engine (under github [`AuthoritySystem::approvals_here`] is always
/// false here, and the window is where approvals are given).
pub enum Releaser {
    /// A person at a window of this process: the marker a UI action built, used up by the
    /// release, and the person's name.
    Window {
        person: PersonAtKeyboard,
        name: String,
    },
    /// A peer of the project's socket, as the host read it when it accepted the connection, and
    /// the person it names. Taken only when [`PeerIdentity::may_attest_person`] (a window running
    /// this executable).
    Peer {
        identity: PeerIdentity,
        name: String,
    },
    /// A process where no person acts: the headless host, an unattended run, the command line.
    Headless,
}

impl Releaser {
    /// The name of the person at the verified window, or [`APPROVALS_DEFERRED`].
    fn verified(self) -> Result<String> {
        let name = match self {
            Releaser::Window { person: _, name } => name,
            Releaser::Peer { identity, name } if identity.may_attest_person() => name,
            Releaser::Peer { .. } | Releaser::Headless => bail!(APPROVALS_DEFERRED),
        };
        if name.trim().is_empty() {
            bail!(APPROVALS_DEFERRED);
        }
        Ok(name)
    }
}

/// What a release says when the task named has no ref on the shared state to swap.
pub const TASK_REF_MISSING: &str =
    "the task has no ref on the shared state, so its release cannot be taken once";

/// The key of the task ref's body that counts its releases: every release writes it one higher,
/// so its swap always changes the stored body (and its version), even on a store that keeps an
/// identical write as it was.
pub const RELEASES_KEY: &str = "deferred_releases";

/// `body`, a task ref's TOML, with [`RELEASES_KEY`] one higher.
fn counted_release(body: &str) -> Result<String> {
    let mut table: toml::Table = toml::from_str(body).context("reading the task's ref")?;
    let count = match table.get(RELEASES_KEY) {
        None => 0,
        Some(toml::Value::Integer(count)) => *count,
        Some(other) => bail!("the task's ref holds {RELEASES_KEY} = {other}, not a count"),
    };
    table.insert(
        RELEASES_KEY.to_string(),
        toml::Value::Integer(count.saturating_add(1)),
    );
    toml::to_string(&table).context("writing the task's ref")
}

/// Releases the halted `run` for `releaser`: refused with [`APPROVALS_DEFERRED`] unless it is a
/// verified window, and with [`NOT_HALTED`] when the log holds no open halt. With `task_ref`, the
/// task's ref is swapped at the version just read, its release count one higher, so of two
/// releases of one task the one whose swap loses is refused with [`RELEASED_ELSEWHERE`] and
/// writes nothing; a task with no ref is refused with [`TASK_REF_MISSING`]. Then the release is
/// appended to the log, `resume` resumes the run and the resume is appended too.
pub async fn release(
    releaser: Releaser,
    task_ref: Option<TaskRef<'_>>,
    log: &DeferredLog,
    run: &str,
    at: DateTime<Utc>,
    resume: impl FnOnce(&str) -> Result<()>,
) -> Result<()> {
    let by = releaser.verified()?;
    if log.open_halt()?.is_none() {
        bail!(NOT_HALTED);
    }
    if let Some(TaskRef { state, task }) = task_ref {
        let key = RecordKey::Task(task.to_string())
            .validated()
            .map_err(|error| anyhow!("the task {task} has no ref: {error}"))?;
        let fresh = state.read_fresh(std::slice::from_ref(&key)).await?;
        let Some(record) = fresh.get(&key) else {
            bail!(TASK_REF_MISSING);
        };
        let swapped = state
            .swap(vec![RecordWrite {
                key: key.clone(),
                expected: Some(record.version.clone()),
                body: Some(counted_release(&record.body)?),
            }])
            .await;
        match swapped {
            Ok(_) => {}
            Err(StateError::Contention { .. }) => bail!(RELEASED_ELSEWHERE),
            Err(error) => return Err(error.into()),
        }
    }
    // A release of this process that went first while the ref was read.
    if log.open_halt()?.is_none() {
        bail!(RELEASED_ELSEWHERE);
    }
    log.append(&LogEntry::Released {
        by,
        at: rfc3339(at),
    })?;
    resume(run)?;
    log.append(&LogEntry::Resumed { at: rfc3339(at) })
}
