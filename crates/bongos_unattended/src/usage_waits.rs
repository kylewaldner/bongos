//! The usage-limit coordinator (feature 53, D7): the shared record of a runner's usage limit, the
//! prober lock, the start gate and the waits' rechecks.
//!
//! A usage limit belongs to the account on the machine, so it is kept in one record per runner,
//! `<data dir>/unattended/limited-until-<runner>.json` ([`LimitRecord`], written atomically).
//! When an agent's try stops at the limit, the wait it starts notes its reset (plus the margin) in
//! the record; while the record's `until` is in the future, [`UsageGate`] holds every agent node
//! before its process starts, in this project or any other. Every project's writer runs its own
//! coordinator; its waits are rechecked by the [`UnattendedParticipant`](crate::UnattendedParticipant)'s
//! timer, every minute (less than `wait.usage_chunk_minutes`). Once `until` has passed, one probe
//! per runner on the machine is made, by the coordinator that holds
//! `flock(LOCK_EX | LOCK_NB)` on `limited-until-<runner>.lock` (released when its process dies)
//! and finds the record still due once it holds it. A passing probe clears the record, which
//! clears every wait that began before it at the next recheck of each; a failed one moves `until`
//! by `wait.usage_retry_minutes`. Every other coordinator only reads the record.

use std::cell::Cell;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration as StdDuration;

use bongos_unattended_model::usage::{
    self, LimitRecord, PROBE_PROMPT, UsageSchedule, UsageStep, noted, probed, rfc3339, step,
    wait_text,
};
use bongos_workflow::runner_claude::{PASSED_ENV, RUNNER_NAME};
use bongos_workflow::{
    EnvironmentProbe, EnvironmentProbes, NodeGo, NodeStartGate, Recheck, WaitDue, WorkflowEngine,
};
use bongos_workflow_model::definition::{Node, NodeKind};
use bongos_workflow_model::{EnvWait, Failure, FailureReason, NodeKey, WaitAction, WaitKey};
use chrono::{DateTime, Utc};
use futures::future::{Either, select};
use gpui::{App, AppContext as _, Global, Task};
use util::command::{Stdio, new_command};

/// The clock the coordinator reads; tests pin it.
pub type UsageClock = Rc<dyn Fn() -> DateTime<Utc>>;

/// The system clock.
pub fn system_clock() -> UsageClock {
    Rc::new(Utc::now)
}

/// How long a usage probe may run before it counts as failed.
pub const PROBE_TIMEOUT: StdDuration = StdDuration::from_secs(120);

/// What a usage probe found: whether the call went through, and what it cost.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProbeResult {
    pub ok: bool,
    pub cost_usd: f64,
}

/// Makes the smallest call a runner allows, to learn whether its usage limit reset.
pub trait UsageProber {
    fn probe(&self, runner: &str, cx: &mut App) -> Task<ProbeResult>;
}

/// The files of the usage-limit records and prober locks, in one directory.
#[derive(Debug, Clone)]
pub struct LimitFiles {
    dir: PathBuf,
}

/// The prober lock of a runner, held while this value lives (the file is closed on drop, and by
/// the system when the process dies).
#[derive(Debug)]
pub struct ProberLock {
    _file: File,
}

impl LimitFiles {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn record_path(&self, runner: &str) -> PathBuf {
        self.dir.join(format!("limited-until-{runner}.json"))
    }

    pub fn lock_path(&self, runner: &str) -> PathBuf {
        self.dir.join(format!("limited-until-{runner}.lock"))
    }

    /// The record of `runner`; `None` when there is none, or when it cannot be read (logged).
    pub fn read(&self, runner: &str) -> Option<LimitRecord> {
        let path = self.record_path(runner);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
            Err(error) => {
                log::warn!("unattended: reading {}: {error}", path.display());
                return None;
            }
        };
        match serde_json::from_str(&text) {
            Ok(record) => Some(record),
            Err(error) => {
                log::warn!(
                    "unattended: {} is not a limit record: {error}",
                    path.display()
                );
                None
            }
        }
    }

    /// Writes the record of `runner` atomically: a temporary file in the same directory, synced,
    /// then renamed over the record, so a reader sees the old record or the new one, whole.
    pub fn write(&self, runner: &str, record: &LimitRecord) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let path = self.record_path(runner);
        let temporary = self.dir.join(format!(
            ".limited-until-{runner}.json.{}.tmp",
            std::process::id()
        ));
        let text = serde_json::to_string_pretty(record).map_err(io::Error::other)?;
        {
            let mut file = File::create(&temporary)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
        }
        fs::rename(&temporary, &path)
    }

    /// Takes the prober lock of `runner` without waiting: `None` when another holder (in this
    /// process or another) has it.
    pub fn try_lock(&self, runner: &str) -> io::Result<Option<ProberLock>> {
        fs::create_dir_all(&self.dir)?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.lock_path(runner))?;
        if lock_exclusive_now(&file)? {
            Ok(Some(ProberLock { _file: file }))
        } else {
            Ok(None)
        }
    }
}

#[cfg(unix)]
fn lock_exclusive_now(file: &File) -> io::Result<bool> {
    use std::os::fd::AsRawFd as _;
    // SAFETY: `flock` on a descriptor this function borrows for the call.
    let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if result == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::WouldBlock {
        Ok(false)
    } else {
        Err(error)
    }
}

#[cfg(not(unix))]
fn lock_exclusive_now(_file: &File) -> io::Result<bool> {
    Ok(true)
}

/// What one recheck of a usage wait found.
#[derive(Debug, Clone, PartialEq)]
pub enum Checked {
    /// The limit reset: the wait clears.
    Clear,
    /// Still waiting, with what to show.
    Still(String),
    /// The run waited past its ceiling: a person decides, with why.
    Ask(String),
}

/// One recheck's finding, and the probe it made, if it made one.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckOutcome {
    pub checked: Checked,
    pub probe: Option<ProbeResult>,
}

/// A usage wait as the coordinator rechecks it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsageWait {
    pub since: DateTime<Utc>,
    pub due: DateTime<Utc>,
    /// The seconds the run waited on usage limits before this wait.
    pub waited_before: u64,
}

struct Inner {
    files: LimitFiles,
    prober: Rc<dyn UsageProber>,
    clock: UsageClock,
    schedule: Cell<UsageSchedule>,
    /// Probes made by this coordinator, for its status.
    probes: Cell<u32>,
}

/// One project writer's usage coordinator (see the module documentation).
#[derive(Clone)]
pub struct UsageCoordinator(Rc<Inner>);

impl UsageCoordinator {
    pub fn new(files: LimitFiles, prober: Rc<dyn UsageProber>, clock: UsageClock) -> Self {
        Self(Rc::new(Inner {
            files,
            prober,
            clock,
            schedule: Cell::new(UsageSchedule::default()),
            probes: Cell::new(0),
        }))
    }

    pub fn files(&self) -> &LimitFiles {
        &self.0.files
    }

    pub fn now(&self) -> DateTime<Utc> {
        (self.0.clock)()
    }

    pub fn schedule(&self) -> UsageSchedule {
        self.0.schedule.get()
    }

    /// Takes the usage wait settings from now on.
    pub fn set_schedule(&self, schedule: UsageSchedule) {
        self.0.schedule.set(schedule);
    }

    /// How many probes this coordinator made.
    pub fn probes_made(&self) -> u32 {
        self.0.probes.get()
    }

    /// Until when `runner`'s record holds agent nodes back, when it does now.
    pub fn holds(&self, runner: &str) -> Option<DateTime<Utc>> {
        let now = self.now();
        self.0
            .files
            .read(runner)
            .filter(|record| record.holds(now))
            .and_then(|record| record.until)
    }

    /// Notes a limit of `runner` seen by `run` that holds until `until` in the record, unless it
    /// holds as long already.
    pub fn note(&self, runner: &str, run: &str, until: DateTime<Utc>) {
        let record = self.0.files.read(runner);
        if let Some(next) = noted(record.as_ref(), until, run, self.now())
            && let Err(error) = self.0.files.write(runner, &next)
        {
            log::error!("unattended: writing the usage limit record of {runner}: {error}");
        }
    }

    /// The wait appended for a usage-limit failure: it waits by itself until its reset plus the
    /// margin (or the retry interval with no reset time), noted in the record, unless its node
    /// resumed `wait.max_resumes` times already or its reset is further than the ceiling, when a
    /// person decides. A start gate's wait (no try stopped) waits for the record's `until`.
    pub fn wait_for(&self, due: &WaitDue<'_>) -> EnvWait {
        let failure = due.failure;
        let mut wait = EnvWait::for_failure(failure, WaitAction::Wait, due.now);
        let schedule = self.schedule();
        let since = usage::parse_time(due.now).unwrap_or_else(|| self.now());
        let state = due.state;
        let stopped = state
            .finished
            .iter()
            .rposition(|finished| &finished.key == due.key)
            .filter(|index| {
                !state.env_waited_finishes.contains(index)
                    && state.finished[*index]
                        .failure
                        .as_ref()
                        .is_some_and(|failure| failure.reason == FailureReason::UsageLimit)
            });
        let until = if stopped.is_some() {
            let stop = state.usage_limits.get(due.key);
            let runner = stop.map_or(RUNNER_NAME, |stop| stop.runner.as_str());
            let resets_at = stop
                .and_then(|stop| stop.resets_at.as_deref())
                .and_then(usage::parse_time);
            let resumes = state.resumes.get(due.key).copied().unwrap_or(0);
            if let Some(text) = schedule.bound(resets_at, since, resumes) {
                wait.action = WaitAction::Ask;
                wait.waits_for = text;
                return wait;
            }
            let until = schedule.due(resets_at, since);
            self.note(runner, due.run, until);
            until
        } else {
            self.holds(RUNNER_NAME)
                .unwrap_or_else(|| schedule.due(None, since))
        };
        wait.waits_for = wait_text(until);
        wait.next_check = Some(rfc3339(until));
        wait
    }

    /// Rechecks a usage wait of `run` on `runner`'s limit (see the module documentation). The
    /// task resolves once anything it wrote is written.
    pub fn check(
        &self,
        runner: &str,
        run: &str,
        wait: UsageWait,
        cx: &mut App,
    ) -> Task<CheckOutcome> {
        let schedule = self.schedule();
        let found = |checked: Checked| {
            Task::ready(CheckOutcome {
                checked,
                probe: None,
            })
        };
        let decide = |record: Option<&LimitRecord>| {
            step(
                record,
                wait.since,
                wait.due,
                self.now(),
                wait.waited_before,
                &schedule,
            )
        };
        let record = self.0.files.read(runner);
        if let Some(checked) = self.settle(runner, run, decide(record.as_ref())) {
            return found(checked);
        }
        let lock = match self.0.files.try_lock(runner) {
            Ok(Some(lock)) => lock,
            Ok(None) => {
                return found(Checked::Still(
                    "another writer probes the usage limit".into(),
                ));
            }
            Err(error) => {
                return found(Checked::Still(format!(
                    "the usage prober lock cannot be taken: {error}"
                )));
            }
        };
        // Another prober may have probed and let go since the read: only a record still due is
        // probed, so the machine makes one probe per limit.
        let record = self.0.files.read(runner);
        if let Some(checked) = self.settle(runner, run, decide(record.as_ref())) {
            return found(checked);
        }
        self.0.probes.set(self.0.probes.get() + 1);
        log::info!("unattended: probing the usage limit of {runner} for run {run}");
        let probing = self.0.prober.probe(runner, cx);
        let this = self.clone();
        let runner = runner.to_string();
        let run = run.to_string();
        cx.spawn(async move |cx| {
            let result = probing.await;
            cx.update(|_| {
                let now = this.now();
                let next = probed(result.ok, &run, now, &this.schedule());
                if let Err(error) = this.0.files.write(&runner, &next) {
                    log::error!("unattended: writing the usage limit record of {runner}: {error}");
                }
                drop(lock);
                let checked = match next.until {
                    None => Checked::Clear,
                    Some(until) => Checked::Still(format!(
                        "the usage probe failed; next try at {}",
                        rfc3339(until)
                    )),
                };
                CheckOutcome {
                    checked,
                    probe: Some(result),
                }
            })
        })
    }

    /// What a step comes to without a probe; `None` when the time has come to probe.
    fn settle(&self, runner: &str, run: &str, step: UsageStep) -> Option<Checked> {
        match step {
            UsageStep::Clear => Some(Checked::Clear),
            UsageStep::Ask(text) => Some(Checked::Ask(text)),
            UsageStep::Note { until } => {
                self.note(runner, run, until);
                Some(Checked::Still(wait_text(until)))
            }
            UsageStep::Wait { until } => Some(Checked::Still(wait_text(until))),
            UsageStep::Probe => None,
        }
    }
}

/// The coordinator of this process, once unattended runs turned on.
struct Installed(UsageCoordinator);

impl Global for Installed {}

/// The coordinator of this process, once installed.
pub fn coordinator(cx: &App) -> Option<UsageCoordinator> {
    cx.try_global::<Installed>()
        .map(|installed| installed.0.clone())
}

/// Makes `coordinator` this process's: the engine's environment probe (usage waits) and a start
/// gate of agent nodes. A second install replaces the coordinator; the gate is registered once.
pub fn install(coordinator: UsageCoordinator, cx: &mut App) {
    let first = cx.try_global::<Installed>().is_none();
    cx.set_global(Installed(coordinator.clone()));
    EnvironmentProbes::set(Rc::new(UsageWaits(coordinator)), cx);
    if first {
        bongos_workflow::NodeStartGates::register(Rc::new(UsageGate), cx);
    }
}

/// The engine's environment probe while unattended runs are on: usage-limit waits wait by
/// themselves and are rechecked by the coordinator; every other reason asks a person, and is
/// left to them.
pub struct UsageWaits(pub UsageCoordinator);

impl EnvironmentProbe for UsageWaits {
    fn action_for(&self, failure: &Failure) -> WaitAction {
        if failure.reason == FailureReason::UsageLimit {
            WaitAction::Wait
        } else {
            WaitAction::Ask
        }
    }

    fn wait_for(&self, due: &WaitDue<'_>) -> EnvWait {
        if due.failure.reason == FailureReason::UsageLimit {
            self.0.wait_for(due)
        } else {
            EnvWait::for_failure(due.failure, self.action_for(due.failure), due.now)
        }
    }

    fn checks(&self, wait: &EnvWait) -> bool {
        wait.reason == FailureReason::UsageLimit && wait.action != WaitAction::Ask
    }

    fn recheck(&self, run: &str, key: &WaitKey, wait: &EnvWait, cx: &mut App) -> Task<Recheck> {
        let Some(engine) = cx.try_global::<WorkflowEngine>().cloned() else {
            return Task::ready(Recheck::Still("no workflow engine runs here".to_string()));
        };
        let coordinator = self.0.clone();
        let schedule = coordinator.schedule();
        let (waited_before, runner) = {
            let lifecycle = engine.lifecycle();
            let state = lifecycle.state(run);
            let waited = state.as_ref().map_or(0, |state| state.usage_wait_seconds);
            let runner = key
                .as_ref()
                .and_then(|key| state.as_ref()?.usage_limits.get(key))
                .map_or(RUNNER_NAME.to_string(), |stop| stop.runner.clone());
            (waited, runner)
        };
        let since = usage::parse_time(&wait.since).unwrap_or_else(|| coordinator.now());
        let due = wait
            .next_check
            .as_deref()
            .and_then(usage::parse_time)
            .unwrap_or_else(|| schedule.due(None, since));
        let checking = coordinator.check(
            &runner,
            run,
            UsageWait {
                since,
                due,
                waited_before,
            },
            cx,
        );
        let run = run.to_string();
        let key = key.clone();
        cx.spawn(async move |cx| {
            let outcome = checking.await;
            cx.update(|cx| {
                if let Some(probe) = outcome.probe
                    && let Err(refusal) =
                        engine.record_usage_probe(&run, probe.ok, probe.cost_usd, cx)
                {
                    log::warn!("unattended: recording the usage probe of run {run}: {refusal}");
                }
                match outcome.checked {
                    Checked::Clear => Recheck::Clear,
                    Checked::Still(reading) => Recheck::Still(reading),
                    Checked::Ask(text) => {
                        if let Err(refusal) = engine.ask_wait(&run, &key, text.clone(), cx) {
                            log::warn!("unattended: run {run}: {refusal}");
                        }
                        Recheck::Still(text)
                    }
                }
            })
        })
    }
}

/// Holds an agent node before its process starts while the usage limit of the runner holds:
/// the node waits on the environment with no session, and starts once the limit cleared.
pub struct UsageGate;

impl UsageGate {
    /// The answer for `node` given `coordinator`'s record.
    pub fn answer(coordinator: &UsageCoordinator, key: &NodeKey, node: &Node) -> NodeGo {
        if node.kind.value != NodeKind::Agent {
            return NodeGo::Go;
        }
        match coordinator.holds(RUNNER_NAME) {
            Some(until) => NodeGo::Wait(Failure::new(
                FailureReason::UsageLimit,
                Some(key.clone()),
                format!("the usage limit holds until {}", rfc3339(until)),
            )),
            None => NodeGo::Go,
        }
    }
}

impl NodeStartGate for UsageGate {
    fn before_node(&self, _run: &str, key: &NodeKey, node: &Node, cx: &mut App) -> Task<NodeGo> {
        let answer = match coordinator(cx) {
            Some(coordinator) => Self::answer(&coordinator, key, node),
            None => NodeGo::Go,
        };
        Task::ready(answer)
    }
}

/// The usage probe through the checked Claude CLI: `claude -p --max-turns 1 --output-format
/// json --model <the runner's default model> "Reply with ok"`, in the record's directory, with
/// only the variables an agent try gets from the base environment, stopped after
/// [`PROBE_TIMEOUT`].
pub struct CliProber {
    pub dir: PathBuf,
}

impl UsageProber for CliProber {
    fn probe(&self, runner: &str, cx: &mut App) -> Task<ProbeResult> {
        let failed = ProbeResult {
            ok: false,
            cost_usd: 0.0,
        };
        if runner != RUNNER_NAME {
            return Task::ready(failed);
        }
        let Some(engine) = cx.try_global::<WorkflowEngine>() else {
            return Task::ready(failed);
        };
        let snapshot = engine.runner_inputs().snapshot();
        let Some(Ok(cli)) = snapshot.claude.clone() else {
            log::warn!("unattended: no checked Claude CLI to probe the usage limit with");
            return Task::ready(failed);
        };
        let patterns = snapshot.usage_limit_patterns.clone();
        let mut command = new_command(&cli.program);
        command
            .args([
                "-p",
                "--max-turns",
                "1",
                "--output-format",
                "json",
                "--model",
                &snapshot.agents.model,
            ])
            .args(&cli.extra_args)
            .arg(PROBE_PROMPT)
            .env_clear()
            .envs(
                snapshot
                    .base_env
                    .iter()
                    .filter(|(name, _)| PASSED_ENV.contains(&name.as_str())),
            )
            .stdin(Stdio::null())
            .kill_on_drop(true);
        if fs::create_dir_all(&self.dir).is_ok() {
            command.current_dir(&self.dir);
        }
        let executor = cx.background_executor().clone();
        cx.background_spawn(async move {
            let run = Box::pin(async move { command.output().await });
            match select(run, Box::pin(executor.timer(PROBE_TIMEOUT))).await {
                Either::Left((Ok(output), _)) => {
                    let text = String::from_utf8_lossy(&output.stdout);
                    let (ok, cost_usd) = usage::probe_outcome(&text, &patterns);
                    ProbeResult { ok, cost_usd }
                }
                Either::Left((Err(error), _)) => {
                    log::warn!("unattended: the usage probe did not run: {error}");
                    failed
                }
                // Dropping the run drops the child, which `kill_on_drop` stops.
                Either::Right(_) => {
                    log::warn!("unattended: the usage probe took longer than {PROBE_TIMEOUT:?}");
                    failed
                }
            }
        })
    }
}
