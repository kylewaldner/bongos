//! The writer participant of unattended runs: the one owner of every timer of the feature.
//!
//! [`UnattendedParticipant`] is registered with `WriterParticipants::register`, so it runs only in
//! the process that holds a project's writer (a window or an engine host). For each project it is
//! [started](WriterParticipant::started) in, it keeps one recheck timer: every interval it reads
//! the project's open waits afresh (the runs waiting on the environment and the `unattended`
//! rows of lanes and triggers) and rechecks each through [`WaitProbes`]. A restarted writer
//! therefore resumes every recheck from what is recorded, and a client window, which is never
//! started, runs no timer and writes nothing.
//!
//! [`drain`](WriterParticipant::drain) stops the timer, cancels every running cleanup hook (its
//! `on_cancel` records it as a try not counted) and resolves only once every recheck in flight has
//! been recorded, so nothing of it runs here after a handover and the next writer starts from the
//! recorded state; [`undrain`](WriterParticipant::undrain) starts the timer again. A recheck is
//! never run twice at once for one wait: a `probe now` that finds a recheck of the same wait in
//! flight waits for it instead of starting another.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Result, anyhow};
use bongos_engine_host::{MOVING_REFUSAL, WriterParticipant};
use futures::channel::oneshot;
use futures::future::{Either, select};
use gpui::{App, AppContext as _, Task};
use serde::{Deserialize, Serialize};

/// How often a writer rechecks the open waits of a project until `wait.recheck_seconds` is read.
pub const RECHECK_INTERVAL: Duration = Duration::from_secs(60);

/// What a wait is the wait of: a run, a lane with no run yet, or a trigger that did not fire.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeTarget {
    Run(String),
    Lane(String),
    Trigger(String),
    /// The lanes that did not start.
    Dispatcher,
}

impl std::fmt::Display for ProbeTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Run(run) => write!(f, "run {run}"),
            Self::Lane(lane) => write!(f, "lane {lane}"),
            Self::Trigger(trigger) => write!(f, "trigger {trigger}"),
            Self::Dispatcher => write!(f, "dispatcher"),
        }
    }
}

/// Who asked for a recheck.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asked {
    /// The recheck timer.
    Timer,
    /// A person or a shell, through `wait: probe now` or `bongos wait probe`.
    Command,
}

/// The open waits of a project and their rechecks. Every method runs in the writer.
pub trait WaitProbes {
    /// The waits of `project` open now, read from the run state and the `unattended` rows.
    fn open_waits(&self, project: &str, cx: &mut App) -> Vec<ProbeTarget>;

    /// Keeps what the open waits of `project` call for besides their rechecks (their pools,
    /// notices and long marks); every tick, before the rechecks.
    fn keep(&self, _project: &str, _cx: &mut App) {}

    /// Starts what follows `project` between ticks, as its timers start (also after a drain);
    /// the task is dropped, which stops it, at a drain.
    fn watch(&self, _project: &str, _cx: &mut App) -> Option<Task<()>> {
        None
    }

    /// Rechecks the wait of `target` now. The task resolves once what the recheck found is
    /// recorded; `Err` says why nothing can be rechecked, and nothing was.
    fn recheck(
        &self,
        project: &str,
        target: &ProbeTarget,
        asked: Asked,
        cx: &mut App,
    ) -> Result<Task<()>, String>;

    /// What a person is told of `target` after a recheck.
    fn status(&self, project: &str, target: &ProbeTarget, cx: &mut App) -> String;
}

/// A cleanup hook running for a project: dropped (which stops it) at a drain, and `on_cancel`
/// then records it as a try not counted.
struct RunningCleanup {
    cancel: oneshot::Sender<()>,
    on_cancel: Box<dyn FnOnce(&mut App)>,
}

#[derive(Default)]
struct ProjectTimers {
    /// Drained and not started or undrained since: the writer moves away from this process.
    drained: bool,
    /// The recheck timer, while this process is the project's writer; dropping it stops it.
    ticker: Option<Task<()>>,
    /// What follows the project between ticks ([`WaitProbes::watch`]); dropped with the timer.
    watcher: Option<Task<()>>,
    /// The rechecks in flight, each with who waits for it to be recorded.
    in_flight: BTreeMap<ProbeTarget, Vec<oneshot::Sender<()>>>,
    cleanups: BTreeMap<u64, RunningCleanup>,
}

struct Inner {
    probes: Rc<dyn WaitProbes>,
    interval: Cell<Duration>,
    projects: RefCell<BTreeMap<String, ProjectTimers>>,
    next_cleanup: Cell<u64>,
}

/// The writer participant of unattended runs (see the module documentation).
#[derive(Clone)]
pub struct UnattendedParticipant(Rc<Inner>);

impl UnattendedParticipant {
    pub fn new(probes: Rc<dyn WaitProbes>, interval: Duration) -> Self {
        Self(Rc::new(Inner {
            probes,
            interval: Cell::new(interval),
            projects: RefCell::default(),
            next_cleanup: Cell::new(0),
        }))
    }

    /// Rechecks every `interval` from the next tick on (`wait.recheck_seconds`).
    pub fn set_interval(&self, interval: Duration) {
        self.0.interval.set(interval);
    }

    /// How long between two rechecks.
    pub fn interval(&self) -> Duration {
        self.0.interval.get()
    }

    /// Whether the timers of `project` run in this process.
    pub fn is_running(&self, project: &str) -> bool {
        self.0
            .projects
            .borrow()
            .get(project)
            .is_some_and(|timers| timers.ticker.is_some())
    }

    /// The projects whose timers run in this process.
    pub fn running_projects(&self) -> Vec<String> {
        self.0
            .projects
            .borrow()
            .iter()
            .filter(|(_, timers)| timers.ticker.is_some())
            .map(|(project, _)| project.clone())
            .collect()
    }

    /// Rechecks `target` of `project` now (`wait: probe now`) and says what it found. Refused
    /// while the writer moves away (the asker tries again and reaches the next writer). A
    /// recheck of the same wait in flight is waited for instead of run again.
    pub fn probe_now(
        &self,
        project: &str,
        target: ProbeTarget,
        cx: &mut App,
    ) -> Task<Result<String>> {
        let draining = self
            .0
            .projects
            .borrow()
            .get(project)
            .is_some_and(|timers| timers.drained);
        if draining {
            return Task::ready(Err(anyhow!(MOVING_REFUSAL)));
        }
        let done = match self.recheck(project, &target, Asked::Command, cx) {
            Ok(done) => done,
            Err(text) => return Task::ready(Err(anyhow!(text))),
        };
        let this = self.clone();
        let project = project.to_string();
        cx.spawn(async move |cx| {
            done.await.ok();
            Ok(cx.update(|cx| this.0.probes.status(&project, &target, cx)))
        })
    }

    /// Tracks a cleanup hook running for `project`: it stops at a drain, and `on_cancel` records
    /// it as a try not counted. Refused when the project's timers do not run here.
    pub fn run_cleanup(
        &self,
        project: &str,
        hook: Task<()>,
        on_cancel: Box<dyn FnOnce(&mut App)>,
        cx: &mut App,
    ) -> Result<()> {
        let id = self.0.next_cleanup.get();
        self.0.next_cleanup.set(id + 1);
        let (cancel, cancelled) = oneshot::channel();
        {
            let mut projects = self.0.projects.borrow_mut();
            let timers = projects
                .get_mut(project)
                .filter(|timers| timers.ticker.is_some())
                .ok_or_else(|| anyhow!("this process does not run the timers of {project}"))?;
            timers
                .cleanups
                .insert(id, RunningCleanup { cancel, on_cancel });
        }
        let this = self.clone();
        let project = project.to_string();
        cx.spawn(async move |cx| {
            // A cancelled cleanup drops `hook` here, which stops it.
            if let Either::Left(_) = select(hook, cancelled).await {
                cx.update(|_| {
                    if let Some(timers) = this.0.projects.borrow_mut().get_mut(&project) {
                        timers.cleanups.remove(&id);
                    }
                });
            }
        })
        .detach();
        Ok(())
    }

    /// Starts the recheck of `target`, or joins the one in flight; the receiver resolves once it
    /// is recorded.
    fn recheck(
        &self,
        project: &str,
        target: &ProbeTarget,
        asked: Asked,
        cx: &mut App,
    ) -> Result<oneshot::Receiver<()>, String> {
        let (sender, receiver) = oneshot::channel();
        {
            let mut projects = self.0.projects.borrow_mut();
            let timers = projects.entry(project.to_string()).or_default();
            if let Some(waiters) = timers.in_flight.get_mut(target) {
                waiters.push(sender);
                return Ok(receiver);
            }
        }
        let recorded = self.0.probes.recheck(project, target, asked, cx)?;
        self.0
            .projects
            .borrow_mut()
            .entry(project.to_string())
            .or_default()
            .in_flight
            .insert(target.clone(), vec![sender]);
        let this = self.clone();
        let project = project.to_string();
        let target = target.clone();
        cx.spawn(async move |cx| {
            recorded.await;
            cx.update(|_| {
                let waiters = this
                    .0
                    .projects
                    .borrow_mut()
                    .get_mut(&project)
                    .and_then(|timers| timers.in_flight.remove(&target))
                    .unwrap_or_default();
                for waiter in waiters {
                    waiter.send(()).ok();
                }
            });
        })
        .detach();
        Ok(receiver)
    }

    /// One tick of `project`'s timer: rechecks every open wait; the receivers resolve once each
    /// recheck is recorded.
    fn tick(&self, project: &str, cx: &mut App) -> Vec<oneshot::Receiver<()>> {
        let running = self
            .0
            .projects
            .borrow()
            .get(project)
            .is_some_and(|timers| !timers.drained);
        if !running {
            return Vec::new();
        }
        if !crate::is_enabled(cx) {
            // Nothing keeps the switch while unattended runs are off: a stale one is cleared.
            crate::clear_unattended_approvals(project, cx);
            return Vec::new();
        }
        self.0.probes.keep(project, cx);
        let mut recorded = Vec::new();
        for target in self.0.probes.open_waits(project, cx) {
            match self.recheck(project, &target, Asked::Timer, cx) {
                Ok(done) => recorded.push(done),
                Err(text) => log::debug!("unattended: no recheck of {target} in {project}: {text}"),
            }
        }
        recorded
    }

    fn start_timers(&self, project: &str, cx: &mut App) {
        {
            let mut projects = self.0.projects.borrow_mut();
            let timers = projects.entry(project.to_string()).or_default();
            timers.drained = false;
            if timers.ticker.is_some() {
                return;
            }
        }
        let watcher = if crate::is_enabled(cx) {
            self.0.probes.watch(project, cx)
        } else {
            None
        };
        let mut projects = self.0.projects.borrow_mut();
        let timers = projects.entry(project.to_string()).or_default();
        timers.watcher = watcher;
        let this = self.clone();
        let project = project.to_string();
        let executor = cx.background_executor().clone();
        timers.ticker = Some(cx.spawn(async move |cx| {
            loop {
                let interval = this.0.interval.get();
                executor.timer(interval).await;
                let recorded = cx.update(|cx| this.tick(&project, cx));
                // The next tick waits for this one's rechecks, so they never overlap.
                for done in recorded {
                    done.await.ok();
                }
            }
        }));
    }
}

impl WriterParticipant for UnattendedParticipant {
    fn started(&self, project: &str, cx: &mut App) {
        self.start_timers(project, cx);
        // The runs' halts for an approval given elsewhere reappear as the project opens here.
        crate::deferred_approvals::restore_project(project, cx);
        crate::sync_unattended_approvals(project, cx);
    }

    fn drain(&self, project: &str, cx: &mut App) -> Task<()> {
        crate::clear_unattended_approvals(project, cx);
        let (ticker, cleanups, in_flight) = {
            let mut projects = self.0.projects.borrow_mut();
            let Some(timers) = projects.get_mut(project) else {
                return Task::ready(());
            };
            timers.drained = true;
            let mut in_flight = Vec::new();
            for waiters in timers.in_flight.values_mut() {
                let (sender, receiver) = oneshot::channel();
                waiters.push(sender);
                in_flight.push(receiver);
            }
            timers.watcher = None;
            (
                timers.ticker.take(),
                std::mem::take(&mut timers.cleanups),
                in_flight,
            )
        };
        drop(ticker);
        for (_, cleanup) in cleanups {
            cleanup.cancel.send(()).ok();
            (cleanup.on_cancel)(cx);
        }
        if in_flight.is_empty() {
            return Task::ready(());
        }
        cx.background_spawn(async move {
            for done in in_flight {
                done.await.ok();
            }
        })
    }

    fn undrain(&self, project: &str, cx: &mut App) -> Result<()> {
        let drained = self
            .0
            .projects
            .borrow()
            .get(project)
            .is_some_and(|timers| timers.drained);
        if drained {
            self.start_timers(project, cx);
        }
        Ok(())
    }
}
