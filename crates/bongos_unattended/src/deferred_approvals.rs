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
//! [`Releaser`]; any other caller is refused with [`RepoError::ApprovalsDeferred`]): the release swaps the
//! task's ref on the shared state at the version it read, counting the release in its body, so
//! of two releases of one task exactly one goes through; then it appends the release to the log,
//! resumes the run and appends the resume. A crash between the release and the resume is
//! resumed by [`restore`]. Every approve and grant path of this engine refuses meanwhile with
//! [`RepoError::ApprovalsDeferred`].
//!
//! Nothing here turns itself on: the caller asks with the project's opened authority system. In
//! this process the engine's changes of a run reach [`run_changed`] (also for every live run of a
//! project as its writer starts and at each tick, which restores the halts after a restart), the
//! needs-you list asks [`shown_attention`], and the engine asks the hook [`register`] sets before
//! it lets a run go on: a window's `workflow: approve` releases the halt, any other path is
//! refused as [`release`] refuses a headless releaser.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, bail};
use bongos_approvals::window::ProcessKind;
use bongos_project_repo::{
    AuthoritySystem, PeerIdentity, ProjectRepo, RecordWrite, RepoError, SharedState, SharedWrites,
    StateError,
};
use bongos_project_repo_model::authority::RecordKey;
use bongos_unattended_model::decisions::{Decision, DecisionStatus};
use bongos_work_model::PersonAtKeyboard;
use bongos_work_model::commands::Context as WorkContext;
use bongos_workflow::{DeferredApprovalHook, RunId, WorkflowEngine};
use bongos_workflow_model::{Attention, RunState};
use chrono::{DateTime, SecondsFormat, Utc};
use futures::FutureExt as _;
use gpui::{App, Task};
use serde::{Deserialize, Serialize};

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
    format!("Waiting on you: {reason}; {}", RepoError::ApprovalsDeferred)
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
    /// The name of the person at the verified window, or [`RepoError::ApprovalsDeferred`].
    fn verified(self) -> Result<String> {
        let name = match self {
            Releaser::Window { person: _, name } => name,
            Releaser::Peer { identity, name } if identity.may_attest_person() => name,
            Releaser::Peer { .. } | Releaser::Headless => bail!(RepoError::ApprovalsDeferred),
        };
        if name.trim().is_empty() {
            bail!(RepoError::ApprovalsDeferred);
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

/// Releases the halted `run` for `releaser`: refused with [`RepoError::ApprovalsDeferred`] unless it is a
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

/// What a change of `run` does while `system` defers approvals: a run with an open gate or a step
/// blocked on the stop list is halted for a person ([`defer_run`]); any other has its log
/// restored ([`restore`]: a halt the engine lost is halted again, a release it was not resumed
/// after is resumed). The attention of an open halt; `None` (and nothing done) where approvals
/// are given here.
pub fn on_change(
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
    if state.open_gates.is_empty() && state.blocked.is_empty() {
        restore(log, run, halts, at)?;
        return Ok(log
            .open_halt()?
            .map(|reason| Attention::WaitingOnYou(halt_text(&reason))));
    }
    defer_run(system, run, log, state, decisions, halts, at)
}

/// Whether `run` is halted for an approval `system` gives in a verified window: only a window's
/// release lets it go on.
pub fn halted_for_approval(system: &dyn AuthoritySystem, log: &DeferredLog) -> bool {
    deferred(system) && log.open_halt().ok().flatten().is_some()
}

/// What any path of this engine that is not a verified window's release is told when it would
/// let the halted `run` go on: what [`release`] answers [`Releaser::Headless`]
/// ([`RepoError::ApprovalsDeferred`]). `None` when the run is not halted for an approval.
pub fn refusal(
    system: &dyn AuthoritySystem,
    log: &DeferredLog,
    run: &str,
    at: DateTime<Utc>,
) -> Option<String> {
    if !halted_for_approval(system, log) {
        return None;
    }
    // A headless release is refused before it reads anything, so it answers at once.
    let refused = release(Releaser::Headless, None, log, run, at, |_| Ok(()))
        .now_or_never()
        .unwrap_or_else(|| Err(anyhow!(RepoError::ApprovalsDeferred)));
    Some(match refused {
        Err(error) => error.to_string(),
        Ok(()) => RepoError::ApprovalsDeferred.to_string(),
    })
}

/// Sets the engine's hook: its approve, revise, unblock and resume of a run halted here for an
/// approval are refused ([`refusal`]), and a window's `workflow: approve` releases it.
pub fn register(cx: &mut App) {
    DeferredApprovalHook::set(engine_refusal, release_from_window, cx);
}

/// The authority system of `repo` for this engine, when the project has one other than local; an
/// error when its shared authority cannot be opened here (never treated as local).
fn system_of(repo: &ProjectRepo, cx: &App) -> Result<Option<Arc<dyn AuthoritySystem>>> {
    Ok(bongos_lanes::project_authority(repo, cx)?.map(|authority| authority.system))
}

/// What a path that would let a run go on is told when the run's log holds an open halt for an
/// approval but its project's shared authority cannot be opened: the halt stands.
fn unopened_refusal(log: &DeferredLog, error: &anyhow::Error) -> Option<String> {
    log.open_halt().ok().flatten().map(|_| {
        format!(
            "{} (the project's authority could not be opened here: {error:#})",
            RepoError::ApprovalsDeferred
        )
    })
}

/// The open project repository `run` was started in.
fn repo_of_run(engine: &WorkflowEngine, run: &str, cx: &App) -> Option<ProjectRepo> {
    crate::engine_waits::repo_of(&engine.run_project_id(run)?, cx)
}

/// The log of `run`, in its run directory.
fn log_of(engine: &WorkflowEngine, run: &str) -> Option<DeferredLog> {
    let lifecycle = engine.lifecycle();
    lifecycle.run_dir(run).map(DeferredLog::of_run_dir)
}

fn engine_refusal(run: &str, run_dir: &Path, cx: &App) -> Option<String> {
    let log = DeferredLog::of_run_dir(run_dir);
    // Most runs never were halted for an approval: nothing to open then.
    if !log.path().exists() {
        return None;
    }
    let repo = repo_of_run(cx.try_global::<WorkflowEngine>()?, run, cx)?;
    let system = match system_of(&repo, cx) {
        Ok(system) => system?,
        Err(error) => return unopened_refusal(&log, &error),
    };
    refusal(system.as_ref(), &log, run, Utc::now())
}

/// The release of `run` for the person at a window, when it is halted for an approval. The
/// engine that holds the run releases it: this process's when it writes the run's project
/// ([`Releaser::Window`]), else the peer engine host of the project, sent the person's name as
/// `wait` `ReleaseDeferred` and believed there only from a verified window ([`Releaser::Peer`]).
///
/// An attachable app (one an agent may drive) and a refused marker release nothing, here or at a
/// peer: the refusal ([`window_release_refusal`]) comes before anything is sent.
fn release_from_window(
    run: &RunId,
    person: PersonAtKeyboard,
    cx: &mut App,
) -> Option<Task<Result<()>>> {
    let attached = bongos_approvals::window::process_kind(cx) == ProcessKind::Attached;
    let refused = window_release_refusal(attached, &person);
    let mut context = WorkContext::at_keyboard(person);
    let name = context.by.clone();
    if let Some(access) = peer_access_of(run, cx) {
        if let Some(refused) = refused {
            return Some(Task::ready(Err(anyhow!(refused))));
        }
        return Some(release_at_peer(&access, run, &name, cx));
    }
    let prepared = match PreparedRelease::here(run, cx)? {
        Ok(prepared) => prepared,
        Err(refused) => return Some(Task::ready(Err(refused))),
    };
    if let Some(refused) = refused {
        return Some(Task::ready(Err(anyhow!(refused))));
    }
    let person = context.take_attestation()?;
    let releaser = Releaser::Window {
        person,
        name: name.clone(),
    };
    Some(prepared.release(releaser, name, cx))
}

/// What a window's release of a deferred approval is told when it may not release one: always
/// in an attachable app (`attached`), whoever is at its keyboard, and for a refused marker (agent
/// input, or a window an attached agent drives). `None` when the release may go on.
pub fn window_release_refusal(attached: bool, person: &PersonAtKeyboard) -> Option<&'static str> {
    if attached {
        Some(RELEASE_NOT_IN_ATTACHABLE_APP)
    } else if person.is_refused() {
        Some(RELEASE_NEEDS_A_PERSON)
    } else {
        None
    }
}

/// The refusal of a deferred approval's release in an app started attachable.
pub const RELEASE_NOT_IN_ATTACHABLE_APP: &str = "an app started attachable never releases a \
     deferred approval; release it from a bongos window started normally";

/// The refusal of a deferred approval's release by an agent's input.
pub const RELEASE_NEEDS_A_PERSON: &str = "releasing a deferred approval needs a person at a \
     bongos window";

/// The access of the engine host that holds `run`'s project when it is another process's (this
/// window does not write the project), so a release made here would never reach the run.
fn peer_access_of(run: &str, cx: &App) -> Option<bongos_engine_host::EngineAccess> {
    let project = cx
        .try_global::<WorkflowEngine>()
        .and_then(|engine| engine.run_project_id(run));
    let access = match project {
        Some(project) => bongos_engine_host::EngineAccesses::get(&project, cx),
        None => bongos_engine_host::EngineAccesses::only(cx),
    }?;
    (!access.is_local()).then_some(access)
}

/// Sends the release of `run` for the person `name` at this window to the engine host of
/// `access`, which releases it as a [`Releaser::Peer`] ([`release_for_peer`]).
fn release_at_peer(
    access: &bongos_engine_host::EngineAccess,
    run: &str,
    name: &str,
    cx: &mut App,
) -> Task<Result<()>> {
    let command = crate::wait_engine::WaitCommand::ReleaseDeferred {
        run: run.to_string(),
        person: Some(name.to_string()),
    };
    let sending = crate::wait_engine::send(access, &command, cx);
    cx.spawn(async move |_| sending.await.map(|_| ()))
}

/// The releaser of a release a peer of the project's socket sent for the person it names: a
/// [`Releaser::Peer`] with the identity the host read at accept (so [`release`] believes it only
/// from a verified window), or [`Releaser::Headless`] when it names nobody.
pub fn peer_releaser(peer: &PeerIdentity, person: Option<&str>) -> (Releaser, String) {
    match person.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => (
            Releaser::Peer {
                identity: peer.clone(),
                name: name.to_string(),
            },
            name.to_string(),
        ),
        None => (Releaser::Headless, String::new()),
    }
}

/// What the host answers a release a peer sent once the run goes on.
pub const RELEASED_TEXT: &str = "Approved; the run goes on";

/// The host's side of `wait` `ReleaseDeferred`: releases `run`, halted in this process's engine
/// for an approval, for the person `peer` names ([`peer_releaser`]). A run not so halted is
/// approved as the workflow command's `approve` would, with the peer's attestation.
pub fn release_for_peer(
    run: &str,
    person: Option<&str>,
    peer: &PeerIdentity,
    cx: &mut App,
) -> Task<Result<String>> {
    let Some(prepared) = PreparedRelease::here(&run.to_string(), cx) else {
        let payload = bongos_workflow::WorkflowPayload {
            run: Some(run.to_string()),
            ..Default::default()
        };
        return Task::ready(
            bongos_workflow::execute(
                bongos_workflow::WorkflowVerb::Approve,
                payload,
                peer.may_attest_person(),
                cx,
            )
            .map_err(|message| anyhow!(message)),
        );
    };
    let prepared = match prepared {
        Ok(prepared) => prepared,
        Err(refused) => return Task::ready(Err(refused)),
    };
    let (releaser, name) = peer_releaser(peer, person);
    let released = prepared.release(releaser, name, cx);
    cx.spawn(async move |_| {
        released.await?;
        Ok(RELEASED_TEXT.to_string())
    })
}

/// A release of a run halted in this process's engine for an approval, before its releaser is
/// known.
struct PreparedRelease {
    engine: WorkflowEngine,
    log: DeferredLog,
    run: RunId,
    task: String,
    /// The shared state of a lane's task, whose ref the release swaps once.
    shared: Option<Arc<dyn SharedState>>,
}

impl PreparedRelease {
    /// The release of `run` in this process's engine: `None` when the run is not halted here for
    /// an approval, an error when its log holds an open halt but the project's shared authority
    /// cannot be opened (the halt stands).
    fn here(run: &RunId, cx: &App) -> Option<Result<PreparedRelease>> {
        let engine = cx.try_global::<WorkflowEngine>()?.clone();
        let log = log_of(&engine, run)?;
        if !log.path().exists() {
            return None;
        }
        let system = match system_of(&repo_of_run(&engine, run, cx)?, cx) {
            Ok(system) => system?,
            Err(error) => {
                return unopened_refusal(&log, &error).map(|refused| Err(anyhow!(refused)));
            }
        };
        if !halted_for_approval(system.as_ref(), &log) {
            return None;
        }
        let (task, lane) = {
            let lifecycle = engine.lifecycle();
            let record = lifecycle.record(run)?;
            (record.task_id.clone(), record.lane.is_some())
        };
        // Only a lane's task holds a ref on the shared state (its claim).
        let shared = match system.shared() {
            SharedWrites::Remote(state) if lane && !task.is_empty() => Some(state),
            _ => None,
        };
        Some(Ok(PreparedRelease {
            engine,
            log,
            run: run.clone(),
            task,
            shared,
        }))
    }

    /// Releases the run for `releaser` (the person `name`): under a remote authority a lane's
    /// task ref is swapped once ([`TaskRef`]); then the run is resumed, its open gates approved
    /// and its blocked steps let go on, as the person.
    fn release(self, releaser: Releaser, name: String, cx: &mut App) -> Task<Result<()>> {
        let PreparedRelease {
            engine,
            log,
            run,
            task,
            shared,
        } = self;
        cx.spawn(async move |cx| {
            let task_ref = shared
                .as_deref()
                .map(|state| TaskRef { state, task: &task });
            release(releaser, task_ref, &log, &run, Utc::now(), |run| {
                cx.update(|cx| go_on(&engine, run, &name, cx))
            })
            .await
        })
    }
}

/// Lets the released `run` go on in `engine`, as `by`: resumes it when halted, approves its open
/// gates and lets its blocked steps go on.
fn go_on(engine: &WorkflowEngine, run: &str, by: &str, cx: &mut App) -> Result<()> {
    let id: RunId = run.to_string();
    let halted = engine
        .lifecycle()
        .state(run)
        .is_some_and(|state| state.halted);
    if halted {
        engine
            .resume(&id, cx)
            .map_err(|refusal| anyhow!("{refusal}"))?;
    }
    for key in engine.open_gates(&id) {
        engine
            .approve(&id, &key, None, cx)
            .map_err(|refusal| anyhow!("{refusal}"))?;
    }
    for key in engine.blocked_steps(run) {
        engine
            .unblock(&id, &key, by, None, cx)
            .map_err(|refusal| anyhow!("{refusal}"))?;
    }
    Ok(())
}

/// After a change of `run` in this process's engine, where it is the writer of the run's
/// project: [`on_change`] under the project's authority.
pub fn run_changed(run: &str, cx: &mut App) {
    let Some(engine) = cx.try_global::<WorkflowEngine>().cloned() else {
        return;
    };
    let Some(repo) = repo_of_run(&engine, run, cx) else {
        return;
    };
    let project = repo.location().id.clone();
    if !crate::participant(cx).is_some_and(|participant| participant.is_running(&project)) {
        return;
    }
    let Some(system) = system_or_log(&repo, cx) else {
        return;
    };
    change_run(&engine, &repo, system.as_ref(), run, cx);
}

/// [`run_changed`] for every live run of `project`: as its writer starts and at each tick, so the
/// halts in the runs' logs reappear after a restart.
pub fn restore_project(project: &str, cx: &mut App) {
    let Some(engine) = cx.try_global::<WorkflowEngine>().cloned() else {
        return;
    };
    let Some(repo) = crate::engine_waits::repo_of(project, cx) else {
        return;
    };
    let Some(system) = system_or_log(&repo, cx) else {
        return;
    };
    if !deferred(system.as_ref()) {
        return;
    }
    for run in engine.live_runs_under(&repo.location().files) {
        change_run(&engine, &repo, system.as_ref(), &run, cx);
    }
}

/// [`system_of`], with a shared authority that cannot be opened logged (no halt is changed).
pub(crate) fn system_or_log(repo: &ProjectRepo, cx: &App) -> Option<Arc<dyn AuthoritySystem>> {
    system_of(repo, cx).unwrap_or_else(|error| {
        log::error!("deferred approvals: {error:#}");
        None
    })
}

fn change_run(
    engine: &WorkflowEngine,
    repo: &ProjectRepo,
    system: &dyn AuthoritySystem,
    run: &str,
    cx: &mut App,
) {
    if !deferred(system) {
        return;
    }
    let Some(log) = log_of(engine, run) else {
        return;
    };
    let Some(state) = engine.lifecycle().state(run) else {
        return;
    };
    let decisions = crate::DecisionStore::for_repo(repo)
        .map(|store| store.all())
        .transpose()
        .unwrap_or_else(|error| {
            log::warn!("deferred approvals: reading the decisions of run {run}: {error:#}");
            None
        })
        .unwrap_or_default();
    let mut halts = EngineHalts { engine, cx };
    if let Err(error) = on_change(
        system,
        run,
        &log,
        &state,
        &decisions,
        &mut halts,
        Utc::now(),
    ) {
        log::error!("deferred approvals: run {run}: {error:#}");
    }
}

/// The attention of `run` while its log holds an open halt for an approval given elsewhere:
/// "needs you", with the reason; `None` otherwise (the run's own attention stands).
pub fn shown_attention(run: &str, cx: &App) -> Option<Attention> {
    let engine = cx.try_global::<WorkflowEngine>()?;
    let log = log_of(engine, run)?;
    if !log.path().exists() {
        return None;
    }
    let reason = log.open_halt().ok().flatten()?;
    let system = match system_of(&repo_of_run(engine, run, cx)?, cx) {
        Ok(system) => system?,
        // The open halt stands while the authority cannot be opened.
        Err(_) => return Some(Attention::WaitingOnYou(halt_text(&reason))),
    };
    deferred(system.as_ref()).then(|| Attention::WaitingOnYou(halt_text(&reason)))
}
