//! Placing a run's spreading fan-outs in hosted jobs: the [`FanPlacement`] a hosted lane job's
//! workflow engine gets, over the fan-out driver of `bongos_hosted::fan`.
//!
//! The seam is installed ([`SeamSlot::install`]) only when every one of [`Conditions`] holds: the
//! engine has a runner label, the project's shared state is written to a remote, the user setting
//! `github_lanes.fan_out` is on, the hosted settings' `switches.dispatch` is on and `caps.fan_out`
//! is above 0. Otherwise no seam is installed, the runtime offers no spread for placement and
//! every fan runs inside its run. One engine gets one seam: a second install keeps the first.
//!
//! Each run that places a fan gets a worker thread of its own, which owns the run's [`Driver`]
//! (the store, the code repository's git, the clock and the forge are its, built by the
//! [`PartsFactory`]). Every call of the runtime comes on its own thread: [`FanPlacement::place`]
//! hands the spec to the worker and waits for its answer, [`FanPlacement::news`] drains what the
//! workers heard without waiting, and [`FanPlacement::cancel`] asks the worker to end the run's
//! fans. Between calls the worker polls the driver (which reads at most once per
//! `fan.poll_seconds`), turns its news into [`FanNews`] once per branch, and keeps the progress of
//! each fan ([`FanSeam::fans`]) that the lane's progress record carries.
//!
//! A cancel swaps each request of the run to `canceled`, cancels its rounds' live runs and deletes
//! its refs and records ([`Driver::cancel`]). What failed is kept and tried again by the worker
//! once per `fan.poll_seconds`, and at every later cancel (the lane job's cancel check asks again).
//! The worker stops once its run's fans are all ended, so nothing of the run outlives it. A seam
//! dropped while fans are placed (the engine quits) leaves them for the dispatcher pass's cleanup.
//!
//! Under the hosted job budget ([`SeamConfig::budget`], the user setting
//! `github_lanes.job_budget`) the driver follows `fan.wait_policy`: its long wait becomes
//! [`FanNews::WaitedLong`] and its give-back [`FanNews::GiveBack`] (the request is gone by then
//! and the worker stops following it). A placement that fails for now follows the policy too
//! ([`SeamConfig::not_placed`]); one the run's own record rules out is still kept inside the run.
//! Under `wait` the seam tries such a fan again once per `fan.poll_seconds` of its clock
//! ([`FanSeam::with_clock`]): between tries it answers [`Placed::Wait`] without asking the worker,
//! and once the fan has waited `fan.wait_minutes` the run gives its task back (`fan-waited`),
//! except under `wait`, which keeps waiting and tells [`FanNews::WaitedLong`] once. A
//! worker that stopped or did not answer is a failure for now as well and follows the same policy
//! ([`SeamConfig::worker_failed`]); under `wait` the seam keeps waiting for that answer and sends
//! the run's worker no other placement until it comes. With the budget off everything is as
//! without it.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use bongos_confine::safe_git::SafeGit;
use bongos_forge::{CallOptions, Forge, RepoRef};
use bongos_hosted::dispatch::{PASS_RECORD, PassRecord};
use bongos_hosted::fan::{
    self as driver_fan, BranchProgress, CANCELLED, Driver, FanClock, FanGit, FanHost, FanStore,
    News,
};
use bongos_hosted::finish::class_word;
use bongos_hosted_model::budget::derive;
use bongos_hosted_model::dispatch::WorkClass;
use bongos_hosted_model::fan::{IndexState, request_id_with_sides};
use bongos_hosted_model::note::EndClass;
use bongos_hosted_model::note::HostedRun;
use bongos_hosted_model::{HostedSettings, WaitPolicy};
use bongos_lanes_model::{BranchState, FanProgress, IndexProgress, RunSubject};
use bongos_project_repo_model::authority::RecordKey;
use bongos_workflow::fan_placement::{Adopt, FanNews, FanPlacement, FanSpec, Placed, clamp_width};
use bongos_workflow::runtime::{Runner, Runtime};
use bongos_workflow::worktrees::fan_out_branch_name;
use bongos_workflow_model::{Failure, FailureReason, NodeKey};
use gpui::{App, Global};
use serde_json::Value;

/// The longest `place` waits for the worker's answer before the placement fails for now
/// ([`SeamConfig::worker_failed`]); it waits on the runtime's thread. Under `wait` the answer is
/// still taken at a later try; otherwise a request the worker places after that is ended again.
const PLACE_LIMIT: Duration = Duration::from_secs(60);

/// How `place` waits for the worker's answer: the answer, or `None` when it did not come.
type AnswerWait = Arc<dyn Fn(&Receiver<Placed>) -> Option<Placed> + Send + Sync>;

/// Waits up to [`PLACE_LIMIT`]; an answer sent just as the wait ran out is taken.
fn wait_for_answer(answer: &Receiver<Placed>) -> Option<Placed> {
    answer
        .recv_timeout(PLACE_LIMIT)
        .or_else(|_| answer.try_recv())
        .ok()
}

const NO_ANSWER: &str = "the placement worker did not answer";

/// The longest a cancel the caller waits for ([`FanSeam::cancel_now`]) is waited for.
const CANCEL_LIMIT: Duration = Duration::from_secs(600);

/// How often an idle worker wakes to poll its driver.
pub const DEFAULT_TICK: Duration = Duration::from_secs(1);

/// What placement needs to be on, as the hosted lane job's engine finds it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Conditions {
    /// The engine's runner label; `None` on a machine that is not a hosted runner.
    pub runner_label: Option<String>,
    /// Whether the project's shared state is written to a remote (`SharedWrites::Remote`).
    pub remote: bool,
    /// The user setting `github_lanes.fan_out`.
    pub fan_out_setting: bool,
    /// The hosted settings' `switches.dispatch`.
    pub dispatch: bool,
    /// The hosted settings' `caps.fan_out`.
    pub fan_cap: u32,
}

impl Conditions {
    /// The runner label placement runs under when every condition holds, else the first that
    /// does not.
    pub fn check(&self) -> Result<&str, &'static str> {
        let label = self
            .runner_label
            .as_deref()
            .filter(|label| !label.trim().is_empty())
            .ok_or("the engine has no runner label")?;
        if !self.remote {
            return Err("the project's shared state is not written to a remote");
        }
        if !self.fan_out_setting {
            return Err("github_lanes.fan_out is off");
        }
        if !self.dispatch {
            return Err("switches.dispatch is off");
        }
        if self.fan_cap == 0 {
            return Err("caps.fan_out is 0");
        }
        Ok(label)
    }
}

/// What [`SeamSlot::install`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Installed {
    /// The seam is installed now.
    New,
    /// This engine has its seam already; nothing changed.
    Already,
    /// No seam: this condition does not hold.
    Unmet(&'static str),
}

/// The one seam of an engine.
#[derive(Default)]
pub struct SeamSlot {
    seam: Option<FanSeam>,
}

impl SeamSlot {
    /// The installed seam, when there is one.
    pub fn seam(&self) -> Option<&FanSeam> {
        self.seam.as_ref()
    }

    /// Installs the seam `make` builds for the runner label into `runtime`, when every one of
    /// `conditions` holds and none is installed yet.
    pub fn install<R: Runner>(
        &mut self,
        runtime: &mut Runtime<R>,
        conditions: &Conditions,
        make: impl FnOnce(&str) -> FanSeam,
    ) -> Installed {
        if self.seam.is_some() {
            return Installed::Already;
        }
        let label = match conditions.check() {
            Ok(label) => label,
            Err(why) => return Installed::Unmet(why),
        };
        let seam = make(label);
        runtime.set_fan_placement(Box::new(seam.clone()));
        self.seam = Some(seam);
        Installed::New
    }
}

/// The app's one seam slot.
#[derive(Default)]
pub struct FanSeamSlot(pub SeamSlot);

impl Global for FanSeamSlot {}

/// The seam installed in this app's engine, when there is one.
pub fn installed(cx: &App) -> Option<FanSeam> {
    cx.try_global::<FanSeamSlot>()?.0.seam().cloned()
}

/// The progress of the fans `run` placed, when a seam is installed.
pub fn fans_of(run: &str, cx: &App) -> Vec<FanProgress> {
    installed(cx).map(|seam| seam.fans(run)).unwrap_or_default()
}

/// The code repository as a run's worker uses it: the driver's git, and the tip of the run
/// branch the fan's branches start from.
pub trait SeamGit: FanGit + Send {
    /// The commit at the tip of the local branch `branch`.
    fn tip(&self, branch: &str) -> Result<String, String>;
}

/// What one run's worker drives its fans with.
pub struct SeamParts {
    pub store: Box<dyn FanStore + Send>,
    pub git: Box<dyn SeamGit>,
    pub clock: Box<dyn FanClock + Send>,
    pub forge: Arc<dyn Forge>,
    /// The repository the fan workflow runs in.
    pub repo: RepoRef,
    pub call: CallOptions,
}

/// Builds the parts of a run's worker for the code repository the run's task works in (the
/// spec's `repository`); the error is why that run's fans stay inside it.
pub type PartsFactory = Arc<dyn Fn(&str) -> Result<SeamParts, String> + Send + Sync>;

/// What every worker of a seam is given.
#[derive(Clone, Debug)]
pub struct SeamConfig {
    /// The hosted settings: `fan` and `timing.start_grace_minutes`.
    pub settings: HostedSettings,
    /// The runner label the branch jobs run on.
    pub label: String,
    /// The hosted run of this job, which each request names as its driver; `None` outside a
    /// hosted job, where nothing is placed.
    pub driver: Option<HostedRun>,
    /// The class of this job's subject ([`class_of_subject`]), which each request records.
    pub class: WorkClass,
    /// How often an idle worker wakes to poll.
    pub tick: Duration,
    /// The user setting `github_lanes.job_budget`: on, the driver follows `fan.wait_policy`
    /// ([`Driver::with_budget`]) and so does a placement that fails for now
    /// ([`SeamConfig::not_placed`]), and the seam chooses the width of an auto fan from the caps
    /// and the last pass record; off, both fall back to running the fan inside the run, and an
    /// auto fan runs at its local width.
    pub budget: bool,
}

impl SeamConfig {
    /// What a placement that failed for now (the run branch's tip unread, the head not pushed,
    /// the request not written) answers, for `reason`: off the budget, or under the `local` wait
    /// policy, the fan is kept inside the run; under `wait` it waits (the seam tries it again
    /// once per `fan.poll_seconds`); under `give_back` the run gives its task back
    /// (`fan-waited`, which does not count).
    pub fn not_placed(&self, reason: String) -> Placed {
        if !self.budget {
            return Placed::Kept(reason);
        }
        let fan = &self.settings.fan;
        match fan.wait_policy {
            WaitPolicy::Local if fan.allow_local => Placed::Kept(reason),
            // `local` without `allow_local` never falls back silently, as in the driver.
            WaitPolicy::Local | WaitPolicy::Wait => Placed::Wait(reason),
            WaitPolicy::GiveBack => Placed::GiveBack {
                class: class_word(EndClass::FanWaited).to_string(),
                reason: format!("the fan was not placed: {reason}"),
            },
        }
    }

    /// What a placement whose worker stopped or did not answer in time answers, for `reason`: a
    /// transient failure like any other, so it follows the policy as [`Self::not_placed`] does.
    /// Under `wait` the seam tries it again once per `fan.poll_seconds` counted from when the
    /// wait for the answer ended ([`FanPlacement::place`]). A worker that did not answer holds the
    /// runtime's thread only that once: a later try takes its answer if it came by then and
    /// otherwise waits again without asking the worker, and no other placement of the run is sent
    /// to it meanwhile.
    pub fn worker_failed(&self, reason: String) -> Placed {
        self.not_placed(reason)
    }
}

/// A spread whose placement failed for now under the `wait` policy.
struct FanWait {
    /// When it first failed, in the seam clock's seconds.
    since: u64,
    /// When it is tried again.
    next: u64,
    /// Why it last failed.
    reason: String,
    /// The answer of a worker that did not answer in time, still awaited: its placement was
    /// sent once and is not sent again while this waits.
    answer: Option<Receiver<Placed>>,
    /// Whether the long wait was told already (once per wait).
    told: bool,
}

/// The class of a job's subject in the fair order: a fix job is `Fix`, every other job `Step`.
pub fn class_of_subject(subject: &RunSubject) -> WorkClass {
    match subject {
        RunSubject::Other(kind) if kind == "fix" => WorkClass::Fix,
        _ => WorkClass::Step,
    }
}

/// The placement seam of one engine. Clones share it.
#[derive(Clone)]
pub struct FanSeam {
    inner: Arc<Inner>,
}

struct Inner {
    config: SeamConfig,
    parts: PartsFactory,
    workers: Mutex<BTreeMap<String, Worker>>,
    outbox: Arc<Mutex<Outbox>>,
    /// What the waits of [`FanWait`] are timed by.
    clock: Arc<dyn FanClock + Send + Sync>,
    /// The spreads waiting to be tried again, by run and fan.
    waits: Mutex<BTreeMap<(String, NodeKey), FanWait>>,
    /// How `place` waits for a worker's answer ([`wait_for_answer`]).
    answer_wait: AnswerWait,
}

/// A run's worker as the seam holds it.
#[derive(Clone)]
struct Worker {
    commands: Sender<Command>,
    stopped: Arc<Stopped>,
}

impl Worker {
    fn is_stopped(&self) -> bool {
        *lock(&self.stopped.done)
    }

    /// Hands `command` to the worker, unless it takes no more commands: then the command comes
    /// back. The worker stops taking them under the same lock ([`work`]), so a command it took
    /// is never left unread.
    fn send(&self, command: Command) -> Result<(), Command> {
        let done = lock(&self.stopped.done);
        if *done {
            return Err(command);
        }
        self.commands
            .send(command)
            .map_err(|mpsc::SendError(command)| command)
    }
}

/// Set once a worker takes no more commands (its thread is ending), however it ended.
#[derive(Default)]
struct Stopped {
    done: Mutex<bool>,
    changed: Condvar,
}

impl Stopped {
    /// Waits up to `limit` for the thread to end; whether it has.
    fn wait(&self, limit: Duration) -> bool {
        let done = lock(&self.done);
        let (done, _) = self
            .changed
            .wait_timeout_while(done, limit, |done| !*done)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *done
    }
}

/// Marks its worker stopped when the thread ends, a panic included.
struct StopOnDrop(Arc<Stopped>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        *lock(&self.0.done) = true;
        self.0.changed.notify_all();
    }
}

/// What the workers hand the runtime's thread.
#[derive(Default)]
struct Outbox {
    news: Vec<FanNews>,
    /// The progress of each run's fans.
    fans: BTreeMap<String, Vec<FanProgress>>,
}

/// Why a command did not reach a run's worker.
enum Undelivered {
    /// No worker could be started: this is why.
    NoWorker(String),
    /// The worker stopped taking commands again and again.
    Stopped,
}

impl std::fmt::Display for Undelivered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Undelivered::NoWorker(why) => f.write_str(why),
            Undelivered::Stopped => f.write_str("the placement worker stopped"),
        }
    }
}

enum Command {
    Place(Box<FanSpec>, Sender<Placed>),
    /// Takes up a request an earlier engine placed.
    Adopt(Box<Adopt>),
    /// Ends the run's fans; the answer is what failed.
    Cancel(Option<Sender<Vec<String>>>),
    /// Polls once now.
    Poll(Sender<()>),
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl FanSeam {
    /// The seam, its waits timed by the system clock.
    pub fn new(config: SeamConfig, parts: PartsFactory) -> Self {
        Self::with_clock(config, parts, Arc::new(SystemClock))
    }

    /// The seam, its waits timed by `clock`.
    pub fn with_clock(
        config: SeamConfig,
        parts: PartsFactory,
        clock: Arc<dyn FanClock + Send + Sync>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                config,
                parts,
                workers: Mutex::new(BTreeMap::new()),
                outbox: Arc::default(),
                clock,
                waits: Mutex::new(BTreeMap::new()),
                answer_wait: Arc::new(wait_for_answer),
            }),
        }
    }

    /// The seam, waiting for a worker's answer by `wait` instead of up to [`PLACE_LIMIT`]; only
    /// right after it is made.
    #[cfg(test)]
    pub(crate) fn with_answer_wait(mut self, wait: AnswerWait) -> Self {
        Arc::get_mut(&mut self.inner)
            .expect("the seam is not shared yet")
            .answer_wait = wait;
        self
    }

    /// The progress of the fans `run` placed and has not ended, in placement order.
    pub fn fans(&self, run: &str) -> Vec<FanProgress> {
        lock(&self.inner.outbox)
            .fans
            .get(run)
            .cloned()
            .unwrap_or_default()
    }

    /// The runs whose worker still runs.
    pub fn runs(&self) -> Vec<String> {
        let mut workers = lock(&self.inner.workers);
        workers.retain(|_, worker| !worker.is_stopped());
        workers.keys().cloned().collect()
    }

    /// Ends the fans of `run` now and answers what failed (an empty answer: all is gone, or the
    /// run placed nothing). A failure is tried again by the worker and at the next call.
    pub fn cancel_now(&self, run: &str) -> Vec<String> {
        let (reply, answer) = mpsc::channel();
        if !self.send(run, Command::Cancel(Some(reply))) {
            return Vec::new();
        }
        answer.recv_timeout(CANCEL_LIMIT).unwrap_or_else(|_| {
            vec![format!(
                "run {run}: the placement worker did not answer the cancel"
            )]
        })
    }

    /// [`Self::cancel_now`] for every run with a worker; what failed, over all of them.
    pub fn cancel_all_now(&self) -> Vec<String> {
        self.runs()
            .iter()
            .flat_map(|run| self.cancel_now(run))
            .collect()
    }

    /// Polls the driver of `run` once now (it reads at most once per `fan.poll_seconds`) and
    /// waits for it; nothing when the run has no worker.
    pub fn poll_now(&self, run: &str) {
        let (reply, answer) = mpsc::channel();
        if self.send(run, Command::Poll(reply)) {
            answer.recv_timeout(CANCEL_LIMIT).ok();
        }
    }

    /// Waits up to `limit` for the worker of `run` to stop; whether it has (a run with no worker
    /// has).
    pub fn wait_stopped(&self, run: &str, limit: Duration) -> bool {
        // The seam's lock is not held while waiting: the runtime's calls go on meanwhile.
        let stopped = match lock(&self.inner.workers).get(run) {
            Some(worker) => worker.stopped.clone(),
            None => return true,
        };
        stopped.wait(limit)
    }

    /// Sends `command` to the live worker of `run`; whether there is one that took it.
    fn send(&self, run: &str, command: Command) -> bool {
        let workers = lock(&self.inner.workers);
        workers
            .get(run)
            .is_some_and(|worker| worker.send(command).is_ok())
    }

    /// Hands `command` to the live worker of `run`, started for `repository` when it has none or
    /// its worker stopped taking commands just now.
    fn deliver(
        &self,
        run: &str,
        repository: &str,
        mut command: Command,
    ) -> Result<(), Undelivered> {
        for _ in 0..2 {
            let worker = self
                .worker(run, repository)
                .map_err(Undelivered::NoWorker)?;
            match worker.send(command) {
                Ok(()) => return Ok(()),
                Err(back) => command = back,
            }
        }
        Err(Undelivered::Stopped)
    }

    /// The live worker of `run`, started for `repository` when it has none.
    fn worker(&self, run: &str, repository: &str) -> Result<Worker, String> {
        let mut workers = lock(&self.inner.workers);
        workers.retain(|_, worker| !worker.is_stopped());
        if let Some(worker) = workers.get(run) {
            return Ok(worker.clone());
        }
        let parts = (self.inner.parts)(repository)?;
        let (commands, receive) = mpsc::channel();
        let stopped = Arc::new(Stopped::default());
        let done = StopOnDrop(stopped.clone());
        let config = self.inner.config.clone();
        let outbox = self.inner.outbox.clone();
        let owner = run.to_string();
        let thread_stopped = stopped.clone();
        std::thread::Builder::new()
            .name("fan placement".to_string())
            .spawn(move || {
                let _done = done;
                work(&owner, &config, parts, &receive, &outbox, &thread_stopped);
            })
            .map_err(|error| format!("the placement worker did not start: {error}"))?;
        let worker = Worker { commands, stopped };
        workers.insert(run.to_string(), worker.clone());
        Ok(worker)
    }

    /// Places `spec` through its run's worker now. A worker whose parts cannot be built (a code
    /// repository not declared) keeps the fan inside the run; one that stops or does not answer
    /// answers [`SeamConfig::worker_failed`]. With the answer of a worker that did not answer in
    /// time, still to come.
    fn place_now(&self, spec: FanSpec) -> (Placed, Option<Receiver<Placed>>) {
        let run = spec.run.clone();
        let repository = spec.repository.clone();
        let (reply, answer) = mpsc::channel();
        match self.deliver(&run, &repository, Command::Place(Box::new(spec), reply)) {
            Ok(()) => {}
            Err(Undelivered::NoWorker(why)) => return (Placed::Kept(why), None),
            Err(stopped @ Undelivered::Stopped) => {
                return (self.inner.config.worker_failed(stopped.to_string()), None);
            }
        }
        match (self.inner.answer_wait)(&answer) {
            Some(placed) => (placed, None),
            None => (
                self.inner.config.worker_failed(NO_ANSWER.to_string()),
                Some(answer),
            ),
        }
    }

    /// Follows the wait of the spread `key` with the answer `placed` got at `now`: a wait is
    /// tried again after `fan.poll_seconds`, and gives the run's task back once it has lasted
    /// `fan.wait_minutes`, except under the `wait` policy, which keeps waiting and tells
    /// [`FanNews::WaitedLong`] once; any other answer ends the wait. A wait keeps `answer`, the answer
    /// still to come of a worker that did not answer in time; once `answer` drops, an answer
    /// sent later fails to send and the worker ends that request.
    fn follow_wait(
        &self,
        key: (String, NodeKey),
        now: u64,
        placed: Placed,
        answer: Option<Receiver<Placed>>,
    ) -> Placed {
        let mut waits = lock(&self.inner.waits);
        let Placed::Wait(reason) = placed else {
            waits.remove(&key);
            return placed;
        };
        let fan = &self.inner.config.settings.fan;
        let since = waits.get(&key).map_or(now, |wait| wait.since);
        let mut told = waits.get(&key).is_some_and(|wait| wait.told);
        let long = now.saturating_sub(since) >= u64::from(fan.wait_minutes) * 60;
        if long && fan.wait_policy == WaitPolicy::Wait {
            if !told {
                told = true;
                log::info!(
                    "fan placement: run {}: request {} waited {} minutes for a hosted job (wait)",
                    key.0,
                    key.1,
                    fan.wait_minutes
                );
                lock(&self.inner.outbox).news.push(FanNews::WaitedLong {
                    run: key.0.clone(),
                    request: key.1.to_string(),
                    minutes: u64::from(fan.wait_minutes),
                    policy: "wait".to_string(),
                });
            }
        } else if long {
            waits.remove(&key);
            return Placed::GiveBack {
                class: class_word(EndClass::FanWaited).to_string(),
                reason: format!(
                    "the fan was not placed within {} minutes: {reason}",
                    fan.wait_minutes
                ),
            };
        }
        let next = now + u64::from(fan.poll_seconds).max(1);
        waits.insert(
            key,
            FanWait {
                since,
                next,
                reason: reason.clone(),
                answer,
                told,
            },
        );
        Placed::Wait(reason)
    }
}

impl FanPlacement for FanSeam {
    /// [`Self::place_now`], except that a spread waiting under the `wait` policy is answered
    /// [`Placed::Wait`] without asking its worker until its next try is due. A due try of a
    /// spread whose worker did not answer in time takes that answer if it came, and otherwise
    /// waits again without asking the worker; while one does, no other spread of the run is sent
    /// to it. The next try is due `fan.poll_seconds` after the clock read once the try ended.
    fn place(&mut self, spec: FanSpec) -> Placed {
        let key = (spec.run.clone(), spec.fan.clone());
        let now = self.inner.clock.now();
        let (held, run_unanswered) = {
            let mut waits = lock(&self.inner.waits);
            let run_unanswered = waits
                .iter()
                .any(|((run, fan), wait)| *run == key.0 && *fan != key.1 && wait.answer.is_some());
            match waits.get_mut(&key) {
                Some(wait) if now < wait.next => return Placed::Wait(wait.reason.clone()),
                Some(wait) => (wait.answer.take(), run_unanswered),
                None => (None, run_unanswered),
            }
        };
        let no_answer = || self.inner.config.worker_failed(NO_ANSWER.to_string());
        let (placed, answer) = match held.map(|answer| (answer.try_recv(), answer)) {
            Some((Ok(placed), _)) => (placed, None),
            Some((Err(mpsc::TryRecvError::Empty), answer)) => (no_answer(), Some(answer)),
            // The worker ended without answering: the next worker is asked.
            Some((Err(mpsc::TryRecvError::Disconnected), _)) | None if !run_unanswered => {
                self.place_now(spec)
            }
            Some((Err(mpsc::TryRecvError::Disconnected), _)) | None => (no_answer(), None),
        };
        let now = self.inner.clock.now();
        self.follow_wait(key, now, placed, answer)
    }

    fn news(&mut self) -> Vec<FanNews> {
        std::mem::take(&mut lock(&self.inner.outbox).news)
    }

    fn cancel(&mut self, run: &str) {
        lock(&self.inner.waits).retain(|(waiting, _), _| waiting != run);
        self.send(run, Command::Cancel(None));
    }

    /// The width of an auto fan: the jobs free under the derived caps at the last pass (the fan
    /// cap less `fan_live`, and the total less `live`), between `min_width` and `max_width`. A
    /// pass record that is missing or cannot be read leaves no free job: the minimum. With the
    /// job budget off the seam does not choose.
    fn auto_width(
        &mut self,
        _run: &str,
        repository: &str,
        min_width: u32,
        max_width: u32,
    ) -> Option<u32> {
        let config = &self.inner.config;
        if !config.budget {
            return None;
        }
        let derived = derive(&config.settings, &[]);
        let free = (self.inner.parts)(repository)
            .ok()
            .and_then(|parts| {
                parts
                    .store
                    .read_fresh(&[RecordKey::Hosted(PASS_RECORD.to_string())])
                    .ok()
            })
            .and_then(|records| {
                records
                    .get(&RecordKey::Hosted(PASS_RECORD.to_string()))
                    .and_then(|stored| PassRecord::parse(&stored.body))
            })
            .and_then(|record| Some((record.live?, record.fan_live?)))
            .map_or(0, |(live, fan_live)| {
                derived
                    .fan_out
                    .number
                    .saturating_sub(fan_live)
                    .min(derived.total.number.saturating_sub(live))
            });
        Some(clamp_width(free, min_width, max_width))
    }

    /// Hands the fan to the run's worker without waiting; a fan whose worker does not start has
    /// its keys returned to the run.
    fn adopt(&mut self, fan: Adopt) {
        let sent = self.deliver(
            &fan.run,
            &fan.repository,
            Command::Adopt(Box::new(fan.clone())),
        );
        if let Err(why) = sent.map_err(|undelivered| undelivered.to_string()) {
            log::warn!(
                "fan placement: run {}: request {} not taken up: {why}",
                fan.run,
                fan.request
            );
            lock(&self.inner.outbox)
                .news
                .extend(returned(&fan.run, &fan.keys, &why));
        }
    }
}

/// The news that returns each of `keys` of `run` to it, lost, for `why`.
fn returned(run: &str, keys: &[NodeKey], why: &str) -> Vec<FanNews> {
    keys.iter()
        .map(|key| FanNews::Returned {
            run: run.to_string(),
            key: key.clone(),
            reason: format!("its placement was not taken up after a restart: {why}"),
            lost: true,
        })
        .collect()
}

/// One fan the worker placed.
struct PlacedFan {
    fan: NodeKey,
    node: String,
    keys: Vec<NodeKey>,
    items: Vec<Value>,
}

/// A run's worker: its driver and what it placed.
struct RunWorker<'a> {
    run: &'a str,
    config: &'a SeamConfig,
    git: &'a dyn SeamGit,
    clock: &'a dyn FanClock,
    driver: Driver<'a>,
    outbox: &'a Mutex<Outbox>,
    /// The live fans by request id, and the order they were placed in.
    fans: BTreeMap<String, PlacedFan>,
    order: Vec<String>,
    /// The branches whose news was told, by request and index.
    told: BTreeSet<(String, u32)>,
    /// The requests whose wait was told.
    waited: BTreeSet<String>,
    /// How each told branch came back.
    ended: BTreeMap<(String, u32), BranchState>,
    /// The requests being ended whose end has not succeeded yet.
    ending: BTreeSet<String>,
    /// The run was cancelled or ended: the worker stops once its fans are gone.
    stopping: bool,
    last_end: Option<u64>,
}

fn work(
    run: &str,
    config: &SeamConfig,
    parts: SeamParts,
    commands: &Receiver<Command>,
    outbox: &Mutex<Outbox>,
    stopped: &Stopped,
) {
    let SeamParts {
        store,
        git,
        clock,
        forge,
        repo,
        call,
    } = parts;
    let host = FanHost {
        forge: &*forge,
        repo,
        call,
    };
    let fan_git: &dyn FanGit = &*git;
    let mut worker = RunWorker {
        run,
        config,
        git: &*git,
        clock: &*clock,
        driver: Driver::new(&*store, fan_git, &*clock, host, &config.settings)
            .with_budget(config.budget),
        outbox,
        fans: BTreeMap::new(),
        order: Vec::new(),
        told: BTreeSet::new(),
        waited: BTreeSet::new(),
        ended: BTreeMap::new(),
        ending: BTreeSet::new(),
        stopping: false,
        last_end: None,
    };
    // A command that came just as the worker was to stop.
    let mut pending = None;
    loop {
        let next = match pending.take() {
            Some(command) => Ok(command),
            None => commands.recv_timeout(config.tick),
        };
        match next {
            Ok(Command::Place(spec, reply)) => {
                let placed = worker.place(*spec);
                // `place` gave up waiting and the run keeps the fan: the request is ended.
                if let Err(mpsc::SendError(Placed::Request(id))) = reply.send(placed) {
                    log::warn!(
                        "fan placement: run {run}: request {id} was placed too late and is ended"
                    );
                    worker.give_up(&id);
                    worker.end_fans();
                }
                // A run that placed nothing keeps no worker.
                if worker.fans.is_empty() {
                    worker.stopping = true;
                }
            }
            Ok(Command::Adopt(fan)) => {
                worker.adopt(*fan);
                if worker.fans.is_empty() {
                    worker.stopping = true;
                }
            }
            Ok(Command::Cancel(reply)) => {
                worker.stop();
                let problems = worker.end_fans();
                if let Some(reply) = reply {
                    reply.send(problems).ok();
                }
            }
            Ok(Command::Poll(reply)) => {
                worker.poll();
                reply.send(()).ok();
            }
            Err(RecvTimeoutError::Timeout) => {
                if worker.end_due() {
                    worker.end_fans();
                }
                worker.poll();
            }
            // The seam went away (the engine quits): what is placed stays for the pass's
            // cleanup of a driver that is gone.
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if worker.stopping && worker.ending.is_empty() && worker.fans.is_empty() {
            // The worker takes no more commands from here, under the lock the seam sends them
            // under ([`Worker::send`]): one sent before is taken first, one sent after goes to a
            // new worker.
            let mut done = lock(&stopped.done);
            match commands.try_recv() {
                Ok(command) => pending = Some(command),
                Err(_) => {
                    lock(outbox).fans.remove(run);
                    *done = true;
                    break;
                }
            }
        }
    }
    lock(outbox).fans.remove(run);
}

impl RunWorker<'_> {
    fn place(&mut self, spec: FanSpec) -> Placed {
        let Some(driver) = self.config.driver.clone() else {
            return Placed::Kept("this engine does not run in a hosted job".to_string());
        };
        let head = match self.git.tip(&spec.branch) {
            Ok(head) => head,
            Err(error) => {
                return self.config.not_placed(format!(
                    "the tip of the run branch '{}' was not read: {error}",
                    spec.branch
                ));
            }
        };
        // The shipped and profile layers record no commit: the branch job reads them as
        // shipped. Any other layer's branch job needs the commit to read the definition at.
        let definition_commit = match &spec.definition_commit {
            Some(commit) => commit.clone(),
            None if matches!(spec.layer.as_str(), "shipped" | "profile") => String::new(),
            None => {
                return Placed::Kept(format!(
                    "the run's record names no definition commit for its {} layer",
                    if spec.layer.is_empty() {
                        "unread"
                    } else {
                        spec.layer.as_str()
                    }
                ));
            }
        };
        // A list fan whose branches run different nodes names each index's node; a fan whose
        // indexes all run its node names none, so its request id is a per-item fan's.
        let nodes = if spec.nodes.iter().all(|listed| *listed == spec.node) {
            Vec::new()
        } else {
            spec.nodes.clone()
        };
        // The same request still being ended (canceled, its refs deleted) would lose a new
        // placement to that end.
        // Side nodes are hashed only when the fan has some, so a fan without sides keeps the
        // id it always had.
        let id = request_id_with_sides(
            &spec.run,
            spec.attempt,
            &spec.fan.to_string(),
            &spec.node,
            &head,
            &nodes,
            &spec.sides,
        );
        if self.ending.contains(&id) {
            return self.config.not_placed(format!(
                "request {id} of an earlier placement is still being ended"
            ));
        }
        // A side is one more branch job, so a fan of sides alone is placed like one with items.
        if spec.items.is_empty() && spec.sides.is_empty() {
            return Placed::Kept("no items".to_string());
        }
        let run_branch = spec.branch.clone();
        // A fan-out branch is named for the fan's node, as the run names the branches it runs
        // itself, so the join merges a placed branch as it merges its own.
        let fan_node = spec.fan.node.clone();
        let hosted = driver_fan::FanSpec {
            run: spec.run.clone(),
            attempt: spec.attempt,
            workflow: spec.workflow.clone(),
            layer: spec.layer.clone(),
            definition_commit,
            fan: spec.fan.to_string(),
            node: spec.node.clone(),
            head,
            repository: spec.repository.clone(),
            label: self.config.label.clone(),
            class: self.config.class,
            items: spec.items.clone(),
            inputs: spec.inputs.clone(),
            upstream: spec.upstream.clone(),
            driver,
            started_by: spec
                .started_by
                .and_then(|started_by| serde_json::to_value(started_by).ok())
                .and_then(|value| value.as_str().map(str::to_string))
                .unwrap_or_default(),
            nodes,
            // Each side node runs one more index, after the items', on its own branch job.
            sides: spec.sides.clone(),
            task: Some(spec.task_id.clone()).filter(|task| !task.is_empty()),
            results: spec.results.clone(),
            branch: spec.task_branch.clone(),
            run_branch: spec.branch.clone(),
            base_branch: spec.base_branch.clone(),
            frozen: spec.frozen.clone(),
            // Every node that writes file records names its files: while the request stands its
            // cleanup sweeps only the slots these declare.
            files: spec.files.clone(),
            local_branch: Box::new(move |index| fan_out_branch_name(&run_branch, &fan_node, index)),
        };
        match self.driver.place(hosted) {
            // With items, the driver keeps a fan only when a push or a write failed: for now.
            driver_fan::Placed::Kept(reason) => self.config.not_placed(reason),
            driver_fan::Placed::Request(id) => {
                self.track(
                    id.clone(),
                    PlacedFan {
                        fan: spec.fan,
                        node: spec.node,
                        keys: spec.keys,
                        items: spec.items,
                    },
                );
                Placed::Request(id)
            }
        }
    }

    /// Follows the placed request `id` from now on.
    fn track(&mut self, id: String, fan: PlacedFan) {
        if !self.fans.contains_key(&id) {
            self.order.push(id.clone());
            // A request placed again after its end starts over: its earlier news is not its.
            self.told.retain(|(request, _)| *request != id);
            self.ended.retain(|(request, _), _| *request != id);
            self.waited.remove(&id);
        }
        self.fans.insert(id, fan);
        // A run a retry reopened places again: it is not stopping any more.
        self.stopping = false;
        self.publish();
    }

    /// Takes up the request an earlier engine placed; its keys go back to the run, and the
    /// request is ended, when it cannot be followed.
    fn adopt(&mut self, fan: Adopt) {
        if self.fans.contains_key(&fan.request) {
            return;
        }
        let run_branch = fan.branch.clone();
        let fan_node = fan.fan.node.clone();
        let local_branch =
            Box::new(move |index| fan_out_branch_name(&run_branch, &fan_node, index));
        let adopted = if self.ending.contains(&fan.request) {
            Err(format!("request {} is being ended", fan.request))
        } else {
            self.driver.adopt(
                &fan.request,
                &fan.run,
                fan.attempt,
                self.config.driver.clone(),
                local_branch,
            )
        };
        match adopted {
            Ok(items) => self.track(
                fan.request,
                PlacedFan {
                    fan: fan.fan,
                    node: fan.node,
                    keys: fan.keys,
                    items,
                },
            ),
            Err(why) => {
                log::warn!(
                    "fan placement: run {}: request {} not taken up: {why}",
                    self.run,
                    fan.request
                );
                lock(self.outbox)
                    .news
                    .extend(returned(self.run, &fan.keys, &why));
                self.ending.insert(fan.request);
                self.end_fans();
            }
        }
    }

    /// Gives up the request `id`: from now on the worker only ends it.
    fn give_up(&mut self, id: &str) {
        self.fans.remove(id);
        self.order.retain(|placed| placed != id);
        self.ending.insert(id.to_string());
        self.publish();
    }

    /// Gives up every fan of the run: from now on the worker only ends them.
    fn stop(&mut self) {
        self.stopping = true;
        self.ending.extend(self.fans.keys().cloned());
        self.fans.clear();
        self.order.clear();
        self.publish();
    }

    /// Whether a failed end is due to be tried again: once per `fan.poll_seconds`.
    fn end_due(&self) -> bool {
        let period = u64::from(self.config.settings.fan.poll_seconds);
        !self.ending.is_empty()
            && self
                .last_end
                .is_none_or(|last| self.clock.now() >= last + period)
    }

    /// Ends each fan being ended; what failed (those are tried again).
    fn end_fans(&mut self) -> Vec<String> {
        self.last_end = Some(self.clock.now());
        let mut problems = Vec::new();
        let ids: Vec<String> = self.ending.iter().cloned().collect();
        for id in ids {
            let failed = self.driver.cancel(&id);
            if failed.is_empty() {
                self.ending.remove(&id);
            }
            for problem in &failed {
                log::warn!("fan placement: run {}: {problem}", self.run);
            }
            problems.extend(failed);
        }
        problems
    }

    fn poll(&mut self) {
        if self.fans.is_empty() {
            return;
        }
        let report = self.driver.poll();
        for problem in &report.problems {
            log::warn!("fan placement: run {}: {problem}", self.run);
        }
        let mut told = Vec::new();
        for news in report.news {
            told.extend(self.tell(news));
        }
        lock(self.outbox).news.extend(told);
        self.publish();
    }

    /// The runtime's news of one of the driver's, once per branch.
    fn tell(&mut self, news: News) -> Vec<FanNews> {
        // The driver gives these only under the hosted job budget, once per request: they mark
        // no branch told.
        match &news {
            News::WaitedLong {
                key,
                minutes,
                policy,
            } => {
                if !self.fans.contains_key(&key.request) {
                    return Vec::new();
                }
                log::info!(
                    "fan placement: run {}: request {} waited {minutes} minutes for a hosted job ({})",
                    self.run,
                    key.request,
                    policy.as_str()
                );
                return vec![FanNews::WaitedLong {
                    run: self.run.to_string(),
                    request: key.request.clone(),
                    minutes: u64::from(*minutes),
                    policy: policy.as_str().to_string(),
                }];
            }
            // The request is gone already (the driver ended it before telling): the worker no
            // longer follows it, and the run gives its task back.
            News::GiveBack { key, class, reason } => {
                if self.fans.remove(&key.request).is_none() {
                    return Vec::new();
                }
                self.order.retain(|placed| *placed != key.request);
                if self.fans.is_empty() {
                    self.stopping = true;
                }
                log::warn!(
                    "fan placement: run {}: request {} gives back ({}): {reason}",
                    self.run,
                    key.request,
                    class_word(*class)
                );
                return vec![FanNews::GiveBack {
                    run: self.run.to_string(),
                    request: key.request.clone(),
                    class: class_word(*class).to_string(),
                    reason: reason.clone(),
                }];
            }
            _ => {}
        }
        let branch = news.key().clone();
        let Some(fan) = self.fans.get(&branch.request) else {
            return Vec::new();
        };
        let Some(key) = fan.keys.get(branch.index as usize).cloned() else {
            return Vec::new();
        };
        // A restarted driver tells again what it adopted: each branch is told once.
        if !self.told.insert((branch.request.clone(), branch.index)) {
            return Vec::new();
        }
        let run = self.run.to_string();
        let slot = (branch.request.clone(), branch.index);
        match news {
            News::Finished {
                result,
                failure,
                cost_usd,
                elapsed_ms,
                bundle,
                files,
                key: _,
            } => {
                let outcome = match failure {
                    Some(failure) => Err(failure_of(&failure, &key)),
                    None => Ok(result.unwrap_or(Value::Null)),
                };
                let state = if outcome.is_ok() {
                    BranchState::Done
                } else {
                    BranchState::Failed
                };
                self.ended.insert(slot, state);
                vec![FanNews::Finished {
                    run,
                    key,
                    outcome,
                    cost_usd,
                    elapsed_ms,
                    bundle,
                    files,
                }]
            }
            News::Returned { reason, lost, .. } => {
                self.ended.insert(slot, BranchState::Local);
                vec![FanNews::Returned {
                    run,
                    key,
                    reason,
                    lost,
                }]
            }
            // The branch is local now: the runtime only logs a wait, so it is returned too.
            News::Waited { .. } => {
                let minutes = u64::from(self.config.settings.fan.wait_minutes);
                self.ended.insert(slot, BranchState::Local);
                let mut told = Vec::new();
                if self.waited.insert(branch.request.clone()) {
                    told.push(FanNews::Waited {
                        run: run.clone(),
                        fan: fan.fan.clone(),
                        minutes,
                    });
                }
                told.push(FanNews::Returned {
                    run,
                    key,
                    reason: format!("no hosted job took it within {minutes} minutes"),
                    lost: false,
                });
                told
            }
            News::WaitedLong { .. } | News::GiveBack { .. } => Vec::new(),
        }
    }

    /// Hands the progress of the run's fans to the seam.
    fn publish(&self) {
        let fans: Vec<FanProgress> = self
            .order
            .iter()
            .filter_map(|id| Some(self.progress_of(id, self.fans.get(id)?)))
            .collect();
        let mut outbox = lock(self.outbox);
        if fans.is_empty() {
            outbox.fans.remove(self.run);
        } else {
            outbox.fans.insert(self.run.to_string(), fans);
        }
    }

    fn progress_of(&self, id: &str, fan: &PlacedFan) -> FanProgress {
        let view = self.driver.view(id).unwrap_or_default();
        let jobs = self.driver.progress(id);
        let indexes = (0..fan.keys.len() as u32)
            .map(|index| {
                let state = view
                    .states
                    .get(index as usize)
                    .copied()
                    .unwrap_or(IndexState::Requested);
                // A side index has no item: its row names its side node.
                let side = (index as usize)
                    .checked_sub(fan.items.len())
                    .and_then(|side| view.sides.get(side))
                    .map(|node| Value::String(node.clone()));
                index_progress(
                    index,
                    fan.items.get(index as usize).or(side.as_ref()),
                    state,
                    self.ended.get(&(id.to_string(), index)).copied(),
                    jobs.get(&index),
                    &view.run_urls,
                )
            })
            .collect();
        FanProgress {
            request: id.to_string(),
            node: fan.node.clone(),
            indexes,
        }
    }
}

/// Whether a job's status means it has started.
fn started(status: &str) -> bool {
    !matches!(status, "queued" | "requested" | "pending" | "waiting")
}

/// Where one branch stands: `ended` (how it came back, when it did) over the request's `state`
/// and its job as the host last showed it.
fn index_progress(
    index: u32,
    item: Option<&Value>,
    state: IndexState,
    ended: Option<BranchState>,
    job: Option<&BranchProgress>,
    run_urls: &BTreeMap<u32, String>,
) -> IndexProgress {
    let round = match state {
        IndexState::Dispatched(round) => Some(round),
        _ => None,
    };
    let run_url = round.and_then(|round| run_urls.get(&round).cloned());
    // A job not listed yet shows its round's run link.
    let job_url = job
        .map(|job| job.url.clone())
        .filter(|url| Some(url) != run_url.as_ref());
    let branch = ended.unwrap_or(match state {
        IndexState::Requested => BranchState::Requested,
        IndexState::Dispatched(_) if job.is_some_and(|job| started(&job.status)) => {
            BranchState::Running
        }
        IndexState::Dispatched(_) => BranchState::Dispatched,
        IndexState::Retry => BranchState::Retry,
        IndexState::Local => BranchState::Local,
        IndexState::Canceled => BranchState::Canceled,
    });
    IndexProgress {
        index,
        item: item.map(item_text).unwrap_or_default(),
        state: branch,
        round,
        run_url,
        job_url,
        started_at: job
            .and_then(|job| job.started_at.as_deref())
            .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
            .map(|time| time.timestamp_millis()),
    }
}

/// An item as its branch row shows it: its text, or its compact JSON.
fn item_text(item: &Value) -> String {
    match item {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// The run's failure of a branch job's: its reason by label or by name. A reason not known
/// here (a cancel record's [`CANCELLED`] among them) keeps its text in the detail.
pub(crate) fn failure_of(failure: &bongos_hosted_model::fan::Failure, key: &NodeKey) -> Failure {
    let text = failure.reason.trim();
    // The branch job records the reason's label (`FailureReason::label`); a name is read too.
    let by_label = FailureReason::ALL
        .iter()
        .copied()
        .find(|reason| reason.label() == text);
    let by_name = || {
        let name = text.to_ascii_lowercase().replace([' ', '-'], "_");
        serde_json::from_value::<FailureReason>(Value::String(name)).ok()
    };
    match by_label.or_else(by_name) {
        Some(reason) => Failure::new(reason, Some(key.clone()), failure.detail.clone()),
        None => {
            let reason = if failure.reason == CANCELLED {
                FailureReason::InterruptedNotResumed
            } else {
                FailureReason::AgentExitedNonzero
            };
            let detail = if failure.detail.is_empty() {
                failure.reason.clone()
            } else {
                format!("{}: {}", failure.reason, failure.detail)
            };
            Failure::new(reason, Some(key.clone()), detail)
        }
    }
}

/// The unix time now, in seconds.
pub struct SystemClock;

impl FanClock for SystemClock {
    fn now(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs())
    }
}

/// The clone of a declared code repository as the driver uses it, through [`SafeGit`] with the
/// repository's token given to git alone and the engine's own credential helper. Every call
/// blocks the calling thread.
pub struct RepositoryGit {
    git_dir: PathBuf,
    token: Option<(String, OsString)>,
    helper: Option<String>,
}

impl RepositoryGit {
    /// The clone whose git directory is `git_dir`; its token is the value of `token_variable`
    /// in this process's environment, answered to git by `headless --git-credential`.
    pub fn new(git_dir: PathBuf, token_variable: Option<&str>, headless: Option<&Path>) -> Self {
        let token = token_variable.and_then(|name| {
            let value = std::env::var_os(name).filter(|value| !value.is_empty())?;
            Some((name.to_string(), value))
        });
        let helper = match (&token, headless) {
            (Some((name, _)), Some(headless)) => {
                bongos_hosted::checkouts::credential_helper(headless, name)
                    .map_err(|error| log::warn!("fan placement: no credential for git: {error:#}"))
                    .ok()
            }
            _ => None,
        };
        Self {
            git_dir,
            token,
            helper,
        }
    }

    fn git(&self) -> SafeGit {
        let mut git = SafeGit::without_work_tree(&self.git_dir)
            .env("GIT_ASKPASS", "")
            .config("core.askPass", "");
        if let Some(helper) = &self.helper {
            git = git
                .config("credential.helper", "")
                .config("credential.helper", helper);
        }
        if let Some((name, value)) = &self.token {
            git = git.token_variable(name, value);
        }
        git
    }

    fn redact(&self, text: &str) -> String {
        match self.token.as_ref().and_then(|(_, value)| value.to_str()) {
            Some(token) if !token.is_empty() => text.replace(token, "<redacted>"),
            _ => text.to_string(),
        }
    }

    /// Runs git with `args`; its standard output, or its standard error.
    fn run(&self, args: &[&str]) -> Result<String, String> {
        let subcommand = args.first().copied().unwrap_or_default();
        smol::block_on(async {
            let mut command = self
                .git()
                .command(args)
                .await
                .map_err(|error| format!("{error:#}"))?;
            command
                .stdin(util::command::Stdio::null())
                .stdout(util::command::Stdio::piped())
                .stderr(util::command::Stdio::piped());
            let output = command
                .output()
                .await
                .map_err(|error| format!("cannot run git: {error}"))?;
            if output.status.success() {
                Ok(String::from_utf8_lossy(&output.stdout).into_owned())
            } else {
                let stderr = self.redact(String::from_utf8_lossy(&output.stderr).trim());
                Err(format!("git {subcommand} failed: {stderr}"))
            }
        })
    }

    /// The remote refs `pattern` names, by name with their commits.
    fn remote_refs(&self, pattern: &str) -> Result<Vec<(String, String)>, String> {
        let listing = self.run(&["ls-remote", "origin", pattern])?;
        Ok(listing
            .lines()
            .filter_map(|line| {
                let (sha, name) = line.split_once('\t')?;
                Some((name.trim().to_string(), sha.trim().to_string()))
            })
            .collect())
    }

    fn remote_tip(&self, ref_name: &str) -> Result<Option<String>, String> {
        Ok(self
            .remote_refs(ref_name)?
            .into_iter()
            .find(|(name, _)| name == ref_name)
            .map(|(_, sha)| sha))
    }
}

impl FanGit for RepositoryGit {
    fn push_create(&self, ref_name: &str, commit: &str) -> Result<(), String> {
        let lease = format!("--force-with-lease={ref_name}:");
        let refspec = format!("{commit}:{ref_name}");
        match self.run(&["push", "--quiet", &lease, "origin", &refspec]) {
            Ok(_) => Ok(()),
            // A ref already at the commit (an earlier try that landed) is success.
            Err(error) => match self.remote_tip(ref_name) {
                Ok(Some(at)) if at == commit => Ok(()),
                _ => Err(error),
            },
        }
    }

    fn fetch(&self, ref_name: &str, branch: &str) -> Result<(), String> {
        let refspec = format!("+{ref_name}:refs/heads/{branch}");
        self.run(&["fetch", "--quiet", "origin", &refspec])
            .map(drop)
    }

    fn list_refs(&self, prefix: &str) -> Result<Vec<String>, String> {
        Ok(self
            .remote_refs(&format!("{prefix}*"))?
            .into_iter()
            .map(|(name, _)| name)
            .filter(|name| name.starts_with(prefix))
            .collect())
    }

    fn delete_ref(&self, ref_name: &str) -> Result<(), String> {
        let refspec = format!(":{ref_name}");
        match self.run(&["push", "--quiet", "origin", &refspec]) {
            Ok(_) => Ok(()),
            // A ref already gone is deleted.
            Err(error) => match self.remote_tip(ref_name) {
                Ok(None) => Ok(()),
                _ => Err(error),
            },
        }
    }
}

impl SeamGit for RepositoryGit {
    fn tip(&self, branch: &str) -> Result<String, String> {
        let reference = format!("refs/heads/{branch}^{{commit}}");
        let tip = self.run(&["rev-parse", "--verify", "--quiet", &reference])?;
        let tip = tip.trim();
        if tip.is_empty() {
            return Err(format!("no branch {branch}"));
        }
        Ok(tip.to_string())
    }
}
