//! Triggers: the firing of a project's declared triggers, in the process that writes the project.
//!
//! - [`Triggers::fire`] fires one trigger with a [`Firing`]: a timer's slot, an event's key, or a
//!   manual firing. Its claim is one writer transaction on the record of the trigger (`kv`
//!   namespace `triggers`, key `<name>`, a [`TriggerRecord`]): the coalescing check (a slot at or
//!   before `last_slot`, or an event key already in `history`, is a duplicate and ends there with
//!   nothing written), the skip check (a `firing` marker on the record, or a last run that is
//!   still active, skips the firing and records why), then `last_slot` (or the event key, in the
//!   history entry), a run id reserved as `last_run`, and the `firing` marker with what the claim
//!   replaced. Two firings of one slot are serialized by these transactions: the second sees the
//!   first's `last_slot` and starts nothing. A manual firing skips the coalescing check and writes
//!   neither `last_slot` nor `last_fired`, so it never moves a timer's schedule.
//! - After the claim the start is one task kept in the project's [`InFlightStarts`] (the broker
//!   holds that list, so a drain can await it): it builds the run's start request (the trigger's
//!   workflow on its task, or on the project with a fresh tree of its `repo`), calls the run
//!   engine once, and records the result in one transaction that clears the marker: started, or
//!   skipped when the engine refused at the workflow's instance limit or because the task has an
//!   active run (never queued), or failed.
//! - Between the claim and the start the firing passes its preflight ([`TriggerPreflight`], the
//!   checks other features register; none registered: it passes), given at most
//!   `triggers.preflight_timeout_seconds`. A refusal or the timeout (the preflight's task is
//!   dropped) is recorded failed in the same one transaction that clears the marker, with no run.
//!   The preflight writes nothing, so a writer that dies during it leaves only the claim's marker.
//! - The run's environment gets the machine profile's edits for the trigger
//!   ([`PoolsProfileSource::trigger_env`]).
//! - While a firing is in progress (from its claim until its run started or it failed) its
//!   project's start is in the list of starts in flight, which keeps an engine host from its idle
//!   exit ([`crate::register_host_busy`]).
//! - The unattended choice of a trigger's run is the trigger's `unattended` (source `Trigger`),
//!   else the project's default (source `Project`).
//! - Every firing that is not a duplicate is told to the [`TriggerEvents`] listeners.
//! - At a writer start, before the first sweep, [`Triggers::settle_markers`] settles the markers
//!   a dead writer left by the run records alone: a reserved run with a record is cleared as
//!   started; one with none hands back what its claim wrote, so the sweep fires the slot again
//!   within the tolerance (or records it missed) and nothing runs twice.
//! - A handover drain gives the firings back ([`Triggers::drain_firings`]): once the timers are
//!   stopped it awaits the starts whose run engine call has begun, for at most
//!   `lanes.host.handover_timeout_seconds`, and settles every other marker as step 0 does.
//!
//! The timers that fire scheduled slots are in `trigger_scheduler`.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result};
use bongos_lanes::{JobEngine, LocationInputs, PROJECT_UNATTENDED, Problem};
use bongos_lanes_model::short_run;
use bongos_pools_model::{Action, On, TriggerDecl, parse_triggers};
use bongos_project_repo::{StateRead, StateTx, StateWriter};
use bongos_workflow::lifecycle::RefusalKind;
use bongos_workflow::{Refusal, RunStatus, RunTree, StartRequest};
use bongos_workflow_model::record::StartedBy;
use bongos_workflow_model::{InputValue, RunOrigin, UnattendedChoice, UnattendedSource};
use chrono::{DateTime, SecondsFormat, Utc};
use futures::future::Either;
use gpui::{App, BackgroundExecutor, ForegroundExecutor, Global, Task};
use serde::{Deserialize, Serialize};

use crate::hooks::PoolsProfileSource;
use crate::settings::TriggersSettings;
use crate::trigger_scheduler::Zone;

/// The namespace of the project state the trigger records are kept in, by trigger name.
pub const TRIGGERS_NAMESPACE: &str = "triggers";

/// The skip reason of a firing while another firing of the trigger has not finished starting.
pub const FIRING_IN_PROGRESS: &str = "a firing is in progress";

/// The time now. The scheduler and the records read only this clock.
pub type TriggerClock = Rc<dyn Fn() -> DateTime<Utc>>;

/// The clock of the system.
pub fn system_trigger_clock() -> TriggerClock {
    Rc::new(Utc::now)
}

/// A time as the records keep it: RFC 3339 in UTC, to the second.
pub fn stamp(time: &DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// A time the records keep; `None` when it does not parse.
pub fn parse_stamp(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

/// How one trigger is fired.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Firing {
    /// A slot of the trigger's timer (by its scheduler, or a scheduled call from outside).
    Scheduled { slot: DateTime<Utc> },
    /// An event with its coalescing key.
    Event { key: String },
    /// By hand, by `by`: no slot and no key, so no duplicate check.
    Manual { by: String },
}

/// What a firing came to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FiringResult {
    Started { run: String },
    Skipped { why: String },
    Failed { why: String },
}

impl FiringResult {
    /// The result as a line of text: `started run 0193abcd`, `skipped: <why>`, `failed: <why>`.
    pub fn text(&self) -> String {
        match self {
            FiringResult::Started { run } => format!("started run {}", short_run(run)),
            FiringResult::Skipped { why } => format!("skipped: {why}"),
            FiringResult::Failed { why } => format!("failed: {why}"),
        }
    }
}

/// The kind of a history entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FiringKind {
    Scheduled,
    Event,
    Manual,
    /// A slot that was missed and not caught up; nothing was started.
    Missed,
}

/// One firing (or missed slot) of a trigger, newest last.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub at: String,
    pub firing: FiringKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<String>,
    /// The coalescing key of an event firing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Who fired a manual firing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// The run id the firing reserved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    /// `None` while its start is in flight, and for a missed slot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<FiringResult>,
    /// The note of a missed slot, such as `missed 03:00, not caught up`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A firing claimed and not yet settled: its reserved run and what the claim replaced, so that
/// a firing whose run never started can be given back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FiringMarker {
    pub run: String,
    pub since: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_slot: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_fired: Option<String>,
    /// The event key the claim recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

/// The record of one trigger. Times are [`stamp`]s.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriggerRecord {
    /// The latest slot dealt with (fired, skipped or missed); a slot at or before it is a
    /// duplicate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_slot: Option<String>,
    /// The latest slot that fired; an `every` timer counts its slots from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_fired: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_result: Option<FiringResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run: Option<String>,
    /// The last value of a condition trigger's condition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<bool>,
    /// The latest firings, at most `triggers.history_limit`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<HistoryEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firing: Option<FiringMarker>,
    /// When the scheduler first evaluated the trigger; an `every` timer that never fired counts
    /// its slots from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_evaluated: Option<String>,
}

impl TriggerRecord {
    pub fn last_slot(&self) -> Option<DateTime<Utc>> {
        self.last_slot.as_deref().and_then(parse_stamp)
    }

    pub fn last_fired(&self) -> Option<DateTime<Utc>> {
        self.last_fired.as_deref().and_then(parse_stamp)
    }

    pub fn first_evaluated(&self) -> Option<DateTime<Utc>> {
        self.first_evaluated.as_deref().and_then(parse_stamp)
    }

    /// Adds `entry`, dropping the oldest entries past `limit`.
    pub(crate) fn push_history(&mut self, entry: HistoryEntry, limit: u32) {
        self.history.push(entry);
        let limit = (limit as usize).max(1);
        if self.history.len() > limit {
            let excess = self.history.len() - limit;
            self.history.drain(..excess);
        }
    }
}

pub(crate) fn get_record(tx: &mut StateTx, name: &str) -> Result<Option<TriggerRecord>> {
    tx.kv(TRIGGERS_NAMESPACE)
        .get(name)?
        .map(|value| {
            value
                .try_into::<TriggerRecord>()
                .with_context(|| format!("the record of trigger {name} cannot be read"))
        })
        .transpose()
}

pub(crate) fn put_record(tx: &mut StateTx, name: &str, record: &TriggerRecord) -> Result<()> {
    let value = toml::Value::try_from(record).context("serializing a trigger record")?;
    tx.kv(TRIGGERS_NAMESPACE).put(name, value)
}

/// The record of trigger `name` in the store `writer` writes; `None` before its first firing or
/// evaluation.
pub fn read_trigger(writer: &StateWriter, name: &str) -> Result<Option<TriggerRecord>> {
    writer.read(|read| {
        read.kv(TRIGGERS_NAMESPACE)
            .get(name)?
            .map(|value| {
                value
                    .try_into::<TriggerRecord>()
                    .with_context(|| format!("the record of trigger {name} cannot be read"))
            })
            .transpose()
    })
}

/// Whether `key` of the triggers namespace is a trigger's record (not a row under it, such as a
/// pending condition's).
pub(crate) fn is_record_key(key: &str) -> bool {
    !key.is_empty() && !key.contains('/')
}

/// Every trigger record of `read`, by name; a record that does not parse is logged and left out.
pub(crate) fn read_all_records(read: &StateRead) -> Result<Vec<(String, TriggerRecord)>> {
    Ok(read
        .kv(TRIGGERS_NAMESPACE)
        .scan("")?
        .into_iter()
        .filter(|(key, _)| is_record_key(key))
        .filter_map(|(name, value)| match value.try_into::<TriggerRecord>() {
            Ok(record) => Some((name, record)),
            Err(error) => {
                log::warn!("triggers: the record of trigger {name} cannot be read: {error}");
                None
            }
        })
        .collect())
}

/// The triggers whose record holds a `firing` marker, with the marker's run.
fn marked_triggers(writer: &StateWriter) -> Result<Vec<(String, String)>> {
    writer.read(|read| {
        Ok(read_all_records(read)?
            .into_iter()
            .filter_map(|(name, record)| record.firing.map(|marker| (name, marker.run)))
            .collect())
    })
}

/// What the triggers tell the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TriggerEvent {
    /// The firing started `run`.
    Fired {
        project: String,
        trigger: String,
        run: String,
    },
    /// The firing started nothing, for `why`.
    Skipped {
        project: String,
        trigger: String,
        why: String,
    },
    Failed {
        project: String,
        trigger: String,
        why: String,
    },
    /// A slot older than the tolerance was not fired and not caught up.
    Missed {
        project: String,
        trigger: String,
        slot: String,
        note: String,
    },
}

/// The listeners of [`TriggerEvent`]s. Cheap to clone; clones share their listeners.
#[derive(Clone, Default)]
pub struct TriggerEvents(Arc<Mutex<Vec<futures::channel::mpsc::UnboundedSender<TriggerEvent>>>>);

impl gpui::Global for TriggerEvents {}

impl TriggerEvents {
    /// The events of this app's triggers, once `pools.enabled` registered them.
    pub fn global(cx: &App) -> Option<TriggerEvents> {
        cx.try_global::<TriggerEvents>().cloned()
    }

    pub fn subscribe(&self) -> futures::channel::mpsc::UnboundedReceiver<TriggerEvent> {
        let (sender, receiver) = futures::channel::mpsc::unbounded();
        self.0.lock().unwrap().push(sender);
        receiver
    }

    pub fn emit(&self, event: TriggerEvent) {
        self.0
            .lock()
            .unwrap()
            .retain(|sender| sender.unbounded_send(event.clone()).is_ok());
    }
}

/// One preflight check of a firing: given the project and the trigger's name, a task that
/// resolves to `Err` with the problems that refuse the firing.
pub type PreflightCheck = Rc<dyn Fn(&str, &str, &mut App) -> Task<Result<(), Vec<Problem>>>>;

/// The checks every firing passes between its claim and its start (the verify of the machine's
/// project profile, for one). With none registered a firing passes.
#[derive(Default)]
pub struct TriggerPreflight(Vec<PreflightCheck>);

impl Global for TriggerPreflight {}

impl TriggerPreflight {
    /// Adds `check` after the checks registered before it.
    pub fn register(
        check: impl Fn(&str, &str, &mut App) -> Task<Result<(), Vec<Problem>>> + 'static,
        cx: &mut App,
    ) {
        cx.default_global::<Self>().0.push(Rc::new(check));
    }

    /// The registered checks of `trigger` of `project`, each started: the tasks to await.
    fn start(project: &str, trigger: &str, cx: &mut App) -> Vec<Task<Result<(), Vec<Problem>>>> {
        let checks = cx
            .try_global::<Self>()
            .map(|preflight| preflight.0.clone())
            .unwrap_or_default();
        checks
            .iter()
            .map(|check| check(project, trigger, cx))
            .collect()
    }
}

/// The failure of a firing whose preflight timed out after `timeout`.
pub fn preflight_timeout_text(timeout: Duration) -> String {
    format!("preflight timed out after {} s", timeout.as_secs())
}

/// The failure of a firing whose preflight refused it with `problems`: their messages.
pub fn preflight_refusal_text(problems: &[Problem]) -> String {
    if problems.is_empty() {
        return "the preflight refused the firing".to_string();
    }
    problems
        .iter()
        .map(|problem| problem.message.as_str())
        .collect::<Vec<_>>()
        .join("; ")
}

/// Awaits every check in `checks` for at most `timeout` on `background`'s clock: `None` when
/// all passed, else the failure to record. At the timeout the checks' tasks are dropped, which
/// cancels them.
async fn preflight(
    checks: Vec<Task<Result<(), Vec<Problem>>>>,
    timeout: Duration,
    background: &BackgroundExecutor,
) -> Option<FiringResult> {
    if checks.is_empty() {
        return None;
    }
    let all = Box::pin(futures::future::join_all(checks));
    let timer = background.timer(timeout);
    match futures::future::select(all, timer).await {
        Either::Left((results, _)) => {
            let mut refused = false;
            let mut problems = Vec::new();
            for result in results {
                if let Err(found) = result {
                    refused = true;
                    problems.extend(found);
                }
            }
            refused.then(|| FiringResult::Failed {
                why: preflight_refusal_text(&problems),
            })
        }
        Either::Right(((), all)) => {
            // The checks still running are cancelled here, once.
            drop(all);
            Some(FiringResult::Failed {
                why: preflight_timeout_text(timeout),
            })
        }
    }
}

/// One start in flight: the task that calls the run engine for a claimed firing and records
/// its result.
pub struct InFlightStart {
    pub trigger: String,
    pub run: String,
    pub task: Task<()>,
    id: u64,
    phase: Rc<Cell<StartPhase>>,
}

impl InFlightStart {
    /// Whether its run engine call has begun (its preflight passed): a drain awaits such a start
    /// and drops one still in its preflight.
    pub fn is_calling(&self) -> bool {
        self.phase.get() == StartPhase::Calling
    }

    /// Whether its task recorded its result (or found nothing to record) and ended.
    pub fn is_done(&self) -> bool {
        self.phase.get() == StartPhase::Done
    }
}

/// Where a start task is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StartPhase {
    /// Claimed, in its preflight: no run engine call yet.
    Preflight,
    /// The run engine was called; its result is not recorded yet.
    Calling,
    Done,
}

#[derive(Default)]
struct InFlight {
    next: u64,
    starts: BTreeMap<u64, InFlightStart>,
}

/// The starts of one project's firings that have not returned yet. A start leaves the list when
/// it has recorded its result; dropping a start's task (taken with [`InFlightStarts::take_all`])
/// cancels it, leaving its marker for the next writer start to settle.
#[derive(Clone, Default)]
pub struct InFlightStarts(Rc<RefCell<InFlight>>);

impl InFlightStarts {
    fn next_id(&self) -> u64 {
        let mut inner = self.0.borrow_mut();
        inner.next += 1;
        inner.next
    }

    fn insert(&self, id: u64, start: InFlightStart) {
        self.0.borrow_mut().starts.insert(id, start);
    }

    /// Takes start `id` off the list; its task goes on to its end.
    fn finish(&self, id: u64) {
        let start = self.0.borrow_mut().starts.remove(&id);
        if let Some(start) = start {
            start.task.detach();
        }
    }

    pub fn len(&self) -> usize {
        self.0.borrow().starts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether `other` is this list (a clone of it), not another broker's.
    pub fn is_same(&self, other: &InFlightStarts) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    /// The trigger and the reserved run of each start in flight, oldest first.
    pub fn runs(&self) -> Vec<(String, String)> {
        self.0
            .borrow()
            .starts
            .values()
            .map(|start| (start.trigger.clone(), start.run.clone()))
            .collect()
    }

    /// Takes every start in flight off the list, for a drain to await (or drop) their tasks.
    pub fn take_all(&self) -> Vec<InFlightStart> {
        std::mem::take(&mut self.0.borrow_mut().starts)
            .into_values()
            .collect()
    }

    /// Puts a start [`InFlightStarts::take_all`] took back on the list, unless its task ended
    /// (it then took itself off a list it was not on).
    fn put_back(&self, start: InFlightStart) {
        if start.is_done() {
            return;
        }
        self.0.borrow_mut().starts.insert(start.id, start);
    }
}

/// The starts a drain awaits. Dropped before they all ended (the drain cancelled while it
/// waits) it puts the ones still going back on the list, where they record their own result.
struct AwaitedStarts {
    list: InFlightStarts,
    starts: Vec<InFlightStart>,
}

impl Drop for AwaitedStarts {
    fn drop(&mut self) {
        for start in self.starts.drain(..) {
            self.list.put_back(start);
        }
    }
}

/// What the triggers ask of the app around them.
pub trait TriggerHost {
    /// The primary checkout of the project's repository `name`; with no name, its only one.
    fn project_repository(&self, name: Option<&str>, cx: &App) -> Option<PathBuf>;

    /// Whether a run is unattended when its trigger does not say.
    fn project_unattended(&self, _cx: &App) -> bool {
        PROJECT_UNATTENDED.value
    }
}

/// The app's project repositories as the project's locations name them.
pub struct AppTriggerHost {
    pub project: String,
}

impl TriggerHost for AppTriggerHost {
    fn project_repository(&self, name: Option<&str>, cx: &App) -> Option<PathBuf> {
        let inputs = LocationInputs::from_app(&self.project, cx).ok()?;
        match name {
            Some(name) => inputs
                .repositories
                .iter()
                .find(|place| place.name == name)
                .map(|place| place.path.clone()),
            None => match inputs.repositories.as_slice() {
                [only] => Some(only.path.clone()),
                _ => None,
            },
        }
    }
}

/// The settings the firings and the scheduler read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TriggerLimits {
    /// How old a slot may be and still be due (`triggers.scheduled_tolerance_minutes`).
    pub tolerance_minutes: u32,
    /// `triggers.history_limit`.
    pub history_limit: u32,
    /// How long a firing's preflight may take (`triggers.preflight_timeout_seconds`).
    pub preflight_timeout: Duration,
}

impl Default for TriggerLimits {
    fn default() -> Self {
        TriggerLimits {
            tolerance_minutes: 30,
            history_limit: 50,
            preflight_timeout: Duration::from_secs(120),
        }
    }
}

impl TriggerLimits {
    pub fn from_settings(settings: &TriggersSettings) -> TriggerLimits {
        TriggerLimits {
            tolerance_minutes: u32::try_from(settings.scheduled_tolerance.as_secs() / 60)
                .unwrap_or(u32::MAX),
            history_limit: settings.history_limit,
            preflight_timeout: settings.preflight_timeout,
        }
    }
}

/// Why a firing is refused while the writer drains.
pub const DRAINING: &str = "the engine is moving to the host";

/// What [`Triggers`] works with.
pub struct TriggersParts {
    pub project: String,
    /// Not kept alive by the triggers: once the writer is gone nothing fires.
    pub writer: std::sync::Weak<StateWriter>,
    pub engine: Rc<dyn JobEngine>,
    pub host: Rc<dyn TriggerHost>,
    /// The machine's profile, whose schedule of a trigger wins over its declaration's.
    pub profile: Option<Rc<dyn PoolsProfileSource>>,
    pub clock: TriggerClock,
    /// The time zone the `at` times of timers are in.
    pub zone: Zone,
    pub limits: TriggerLimits,
    /// The broker's list of starts in flight.
    pub starts: InFlightStarts,
    pub events: TriggerEvents,
    pub foreground: ForegroundExecutor,
    pub background: BackgroundExecutor,
}

pub(crate) struct Inner {
    pub(crate) parts: TriggersParts,
    decls: RefCell<Rc<Vec<TriggerDecl>>>,
    limits: Cell<TriggerLimits>,
    /// A drain moves the writer away: no firing claims anything until a take-back.
    drained: Cell<bool>,
}

/// The triggers of one project this process is the writer of. Cheap to clone.
#[derive(Clone)]
pub struct Triggers(pub(crate) Rc<Inner>);

/// What a call of [`Triggers::fire`] came to at once; the result of a claimed firing's start
/// comes later, in its record and as a [`TriggerEvent`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FireOutcome {
    /// Nothing was written: no such trigger, a scheduled firing of a trigger with no timer, or an
    /// action this version does not fire.
    Refused { why: String },
    /// The slot or key was fired already; nothing was written.
    Duplicate,
    /// Recorded as skipped, for `why`.
    Skipped { why: String },
    /// Claimed with run id `run`; its start is in flight.
    Claimed { run: String },
    /// The claim could not be written, so nothing was.
    Failed { why: String },
}

enum Claim {
    Duplicate,
    Skipped { why: String },
    Claimed { run: String },
}

/// Whether a last run in `status` keeps its trigger from firing: every status but ended
/// (succeeded or failed) and cancelled.
pub fn blocks_firing(status: RunStatus) -> bool {
    status.is_active() && status != RunStatus::Failed
}

/// The unattended choice of a trigger's run: the trigger's own `stated`, else the project's
/// default.
pub fn trigger_unattended(stated: Option<bool>, project_default: bool) -> UnattendedChoice {
    match stated {
        Some(value) => UnattendedChoice {
            value,
            source: UnattendedSource::Trigger,
        },
        None => UnattendedChoice {
            value: project_default,
            source: UnattendedSource::Project,
        },
    }
}

/// The result of a start the run engine refused: skipped at the workflow's instance limit
/// (naming the run that holds it) or for an active run on the task, failed otherwise.
pub fn refusal_result(refusal: &Refusal, engine: &dyn JobEngine, workflow: &str) -> FiringResult {
    match refusal.kind {
        RefusalKind::InstanceLimit => {
            let runs = engine.active_runs_of(workflow);
            let failed = runs
                .iter()
                .find(|run| engine.run_status(run) == Some(RunStatus::Failed));
            let why = match (failed, runs.first()) {
                (Some(run), _) => format!(
                    "instance limit (run {} failed and is not closed)",
                    short_run(run)
                ),
                (None, Some(run)) => {
                    format!("instance limit (run {} still active)", short_run(run))
                }
                (None, None) => format!("instance limit ({})", refusal.message),
            };
            FiringResult::Skipped { why }
        }
        RefusalKind::ActiveRun => FiringResult::Skipped {
            why: refusal.message.clone(),
        },
        _ => FiringResult::Failed {
            why: refusal.to_string(),
        },
    }
}

/// The input values a trigger's `inputs` (input sources by input name) give its run: a
/// `literal:<text>` source is the text. An `item.<field>` source reads the queue item a firing
/// took, which a workflow action fired here has none of; any other source is left to the
/// workflow's own.
pub fn trigger_overrides(
    trigger: &str,
    inputs: &BTreeMap<String, String>,
) -> BTreeMap<String, InputValue> {
    inputs
        .iter()
        .filter_map(|(name, source)| match source.strip_prefix("literal:") {
            Some(text) => Some((name.clone(), InputValue::Text(text.to_string()))),
            None => {
                log::debug!(
                    "triggers: {trigger}: input `{name}` reads \"{source}\", which no firing \
                     here sets"
                );
                None
            }
        })
        .collect()
}

/// The start request of a `workflow` action's firing that reserved `run`.
pub fn workflow_request(
    project: &str,
    decl: &TriggerDecl,
    run: &str,
    host: &dyn TriggerHost,
    cx: &App,
) -> Result<StartRequest, String> {
    let Action::Workflow {
        workflow,
        task,
        repo,
        base,
        merge_into,
        inputs,
    } = &decl.action
    else {
        return Err(format!("trigger {} has no workflow action", decl.name));
    };
    let mut request = match task {
        Some(task) => StartRequest::new(task.clone()),
        None => {
            let mut request = StartRequest::project(project);
            request.tree = if repo.is_none() && base.is_none() && merge_into.is_none() {
                RunTree::Fresh {
                    repo: None,
                    base: None,
                    merge_into: None,
                }
            } else {
                let path =
                    host.project_repository(repo.as_deref(), cx)
                        .ok_or_else(|| match repo {
                            Some(repo) => format!("the project has no repository {repo}"),
                            None => "the action names a base or a merge_into but no repo, and the \
                                 project does not have exactly one repository"
                                .to_string(),
                        })?;
                RunTree::Fresh {
                    repo: Some(path),
                    base: base.clone(),
                    merge_into: merge_into.clone(),
                }
            };
            request
        }
    };
    request.workflow = Some(workflow.clone());
    request.overrides = trigger_overrides(&decl.name, inputs);
    request.started_by = StartedBy::Trigger;
    request.run_id = Some(run.to_string());
    request.unattended = Some(trigger_unattended(
        decl.unattended,
        host.project_unattended(cx),
    ));
    request.origin = Some(RunOrigin {
        trigger: decl.name.clone(),
        item: None,
    });
    // At the instance limit a trigger's start is refused and recorded skipped, never queued.
    request.queue = false;
    Ok(request)
}

/// What a start task needs after its claim, kept apart from [`Triggers`] so the task does not
/// keep them alive.
#[derive(Clone)]
struct Settler {
    project: String,
    writer: std::sync::Weak<StateWriter>,
    events: TriggerEvents,
}

impl Settler {
    /// Records `result` of the firing that reserved `run` and clears its marker, in one
    /// transaction; a marker that is no longer this firing's (another settled it) is left alone.
    /// Whether this call settled it.
    fn settle(&self, name: &str, run: &str, result: &FiringResult) -> bool {
        let Some(writer) = self.writer.upgrade() else {
            log::warn!(
                "triggers: {}: {name}: the writer is gone before the result of run {} was \
                 recorded",
                self.project,
                short_run(run)
            );
            return false;
        };
        let settled = writer.transact(|tx| {
            let Some(mut record) = get_record(tx, name)? else {
                return Ok(false);
            };
            if record
                .firing
                .as_ref()
                .is_none_or(|marker| marker.run != run)
            {
                return Ok(false);
            }
            record.firing = None;
            if record.last_run.as_deref() == Some(run) {
                record.last_result = Some(result.clone());
            }
            if let Some(entry) = record
                .history
                .iter_mut()
                .rev()
                .find(|entry| entry.run.as_deref() == Some(run))
            {
                entry.result = Some(result.clone());
            }
            put_record(tx, name, &record)?;
            Ok(true)
        });
        match settled {
            Ok(true) => {}
            Ok(false) => {
                log::info!(
                    "triggers: {}: {name}: the firing of run {} was settled already",
                    self.project,
                    short_run(run)
                );
                return false;
            }
            // Nothing was recorded, so nothing is told.
            Err(error) => {
                log::error!(
                    "triggers: {}: {name}: recording the result of run {}: {error:#}",
                    self.project,
                    short_run(run)
                );
                return false;
            }
        }
        log::info!("triggers: {}: {name}: {}", self.project, result.text());
        self.events.emit(match result {
            FiringResult::Started { run } => TriggerEvent::Fired {
                project: self.project.clone(),
                trigger: name.to_string(),
                run: run.clone(),
            },
            FiringResult::Skipped { why } => TriggerEvent::Skipped {
                project: self.project.clone(),
                trigger: name.to_string(),
                why: why.clone(),
            },
            FiringResult::Failed { why } => TriggerEvent::Failed {
                project: self.project.clone(),
                trigger: name.to_string(),
                why: why.clone(),
            },
        });
        true
    }
}

/// The reason a firing's slot is handed back at a writer start.
pub const HANDED_BACK_WHY: &str = "the engine is moving";

/// What a writer start did with the `firing` markers a dead writer left (D13 step 0), by
/// trigger name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SettledMarkers {
    /// The reserved run has a record: cleared as started.
    pub started: Vec<String>,
    /// The reserved run has none: what the claim wrote was given back.
    pub handed_back: Vec<String>,
}

/// How one marker settled.
enum MarkerEnd {
    Started,
    HandedBack { what: String, reopened: Vec<u64> },
}

/// Gives back, in `record`, what the claim of the firing that reserved `marker.run` wrote: its
/// history entry (with its event key), `last_run`, and for a scheduled firing `last_slot` and
/// `last_fired` (each only while it is still the claimed slot, so a slot dealt with after the
/// claim stays dealt with); a manual firing never wrote a slot, so none is touched. Clears the
/// marker. What was handed back, as text: `03:00`, `event <key>` or `manual firing`.
pub(crate) fn hand_back(record: &mut TriggerRecord, marker: &FiringMarker, zone: Zone) -> String {
    let run = marker.run.as_str();
    let entry = record
        .history
        .iter()
        .rposition(|entry| entry.run.as_deref() == Some(run))
        .map(|index| record.history.remove(index));
    let kind = match &entry {
        Some(entry) => entry.firing,
        None if marker.key.is_some() => FiringKind::Event,
        // Only a scheduled claim writes `last_fired`, and nothing fires beside a marker.
        None if record.last_fired != marker.previous_fired => FiringKind::Scheduled,
        None => FiringKind::Manual,
    };
    let what = match kind {
        FiringKind::Scheduled => {
            let claimed = entry
                .as_ref()
                .and_then(|entry| entry.slot.clone())
                .or_else(|| record.last_fired.clone());
            if record.last_slot == claimed {
                record.last_slot = marker.previous_slot.clone();
            }
            if record.last_fired == claimed {
                record.last_fired = marker.previous_fired.clone();
            }
            claimed
                .as_deref()
                .and_then(parse_stamp)
                .map(|slot| crate::trigger_scheduler::slot_label(&slot, zone))
                .unwrap_or_else(|| "a slot".to_string())
        }
        FiringKind::Event => format!(
            "event {}",
            marker
                .key
                .clone()
                .or_else(|| entry.as_ref().and_then(|entry| entry.key.clone()))
                .unwrap_or_default()
        ),
        FiringKind::Manual | FiringKind::Missed => "a manual firing".to_string(),
    };
    if record.last_run.as_deref() == Some(run) {
        record.last_run = record
            .history
            .iter()
            .rev()
            .find_map(|entry| entry.run.clone());
    }
    record.firing = None;
    what
}

impl Triggers {
    pub fn new(parts: TriggersParts) -> Triggers {
        let limits = parts.limits;
        Triggers(Rc::new(Inner {
            parts,
            decls: RefCell::new(Rc::new(Vec::new())),
            limits: Cell::new(limits),
            drained: Cell::new(false),
        }))
    }

    /// While `drained`, every firing is refused before its claim ("the engine is moving to the
    /// host"): a drain sets it, a take-back clears it.
    pub fn set_drained(&self, drained: bool) {
        self.0.drained.set(drained);
    }

    /// Whether a drain refuses every firing now.
    pub fn is_drained(&self) -> bool {
        self.0.drained.get()
    }

    pub fn project(&self) -> &str {
        &self.0.parts.project
    }

    /// The broker's list of starts in flight these triggers add to.
    pub fn starts(&self) -> &InFlightStarts {
        &self.0.parts.starts
    }

    /// Whether a firing is in progress: claimed, and its run not started and the firing not
    /// failed yet.
    pub fn firing_in_progress(&self) -> bool {
        !self.starts().is_empty()
    }

    /// Whether a timer trigger is declared.
    pub fn has_timer(&self) -> bool {
        self.decls()
            .iter()
            .any(|decl| matches!(decl.on, On::Timer(_)))
    }

    pub fn limits(&self) -> TriggerLimits {
        self.0.limits.get()
    }

    pub fn set_limits(&self, limits: TriggerLimits) {
        self.0.limits.set(limits);
    }

    /// Declares the triggers of a verified commit's `triggers/triggers.toml` text (empty when it
    /// has none). A file that does not parse declares none; the landing check refuses such a file.
    pub fn set_text(&self, text: &str) {
        let decls = match parse_triggers(text) {
            Ok(parsed) => parsed.decls,
            Err(error) => {
                log::warn!(
                    "triggers: the triggers of {} do not parse (line {}: {}); none is declared",
                    self.project(),
                    error.line,
                    error.message
                );
                Vec::new()
            }
        };
        self.set_decls(decls);
    }

    pub fn set_decls(&self, decls: Vec<TriggerDecl>) {
        *self.0.decls.borrow_mut() = Rc::new(decls);
    }

    pub fn decls(&self) -> Rc<Vec<TriggerDecl>> {
        self.0.decls.borrow().clone()
    }

    pub fn decl(&self, name: &str) -> Option<TriggerDecl> {
        self.decls().iter().find(|decl| decl.name == name).cloned()
    }

    pub(crate) fn now(&self) -> DateTime<Utc> {
        (self.0.parts.clock)()
    }

    pub(crate) fn writer(&self) -> Option<Arc<StateWriter>> {
        self.0.parts.writer.upgrade()
    }

    /// The record of trigger `name`.
    pub fn record(&self, name: &str) -> Result<Option<TriggerRecord>> {
        let writer = self
            .writer()
            .context("this process no longer writes the project")?;
        read_trigger(&writer, name)
    }

    pub(crate) fn events(&self) -> &TriggerEvents {
        &self.0.parts.events
    }

    fn settler(&self) -> Settler {
        Settler {
            project: self.0.parts.project.clone(),
            writer: self.0.parts.writer.clone(),
            events: self.0.parts.events.clone(),
        }
    }

    /// The writer start's settle of the `firing` markers a dead writer left (D13 step 0), run
    /// before the start-up sweep and before any firing of this writer ([`TriggerBook::start`]
    /// calls it). It reads only the run records (the engine's `has_record`) and the store: when
    /// the reserved run has a record the marker is cleared as started (`Started { run }`), else
    /// the slot is handed back ([`hand_back`], and a queue item the firing consumed reopens with
    /// no attempt). Each marker is one transaction, so a crash here leaves the rest for the next
    /// writer start. A marker whose start is in flight in this process is not a dead writer's
    /// and is left alone. With no marker it writes nothing.
    ///
    /// [`TriggerBook::start`]: crate::TriggerBook::start
    pub fn settle_markers(&self, cx: &mut App) -> SettledMarkers {
        let in_flight: Vec<String> = self
            .starts()
            .runs()
            .into_iter()
            .map(|(_, run)| run)
            .collect();
        self.settle_markers_but(&in_flight, cx)
    }

    /// [`Triggers::settle_markers`] of every marker but those that reserved a run of `left`.
    fn settle_markers_but(&self, left: &[String], cx: &mut App) -> SettledMarkers {
        let mut settled = SettledMarkers::default();
        let Some(writer) = self.writer() else {
            return settled;
        };
        let marked = match marked_triggers(&writer) {
            Ok(marked) => marked,
            Err(error) => {
                log::error!(
                    "triggers: {}: reading the firing markers: {error:#}",
                    self.project()
                );
                return settled;
            }
        };
        for (name, run) in marked {
            if left.contains(&run) {
                continue;
            }
            match self.settle_marker(&writer, &name, &run, cx) {
                Ok(Some(MarkerEnd::Started)) => settled.started.push(name),
                Ok(Some(MarkerEnd::HandedBack { what, reopened })) => {
                    log::info!(
                        "triggers: {}: {name}: firing of {what} handed back: {HANDED_BACK_WHY}",
                        self.project()
                    );
                    if !reopened.is_empty() {
                        log::info!(
                            "triggers: {}: {name}: queue items {reopened:?} reopened with no \
                             attempt",
                            self.project()
                        );
                    }
                    settled.handed_back.push(name);
                }
                Ok(None) => {}
                Err(error) => log::error!(
                    "triggers: {}: {name}: settling the firing of run {}: {error:#}",
                    self.project(),
                    short_run(&run)
                ),
            }
        }
        settled
    }

    /// Settles the marker of trigger `name` that reserved `run`, in one transaction; `None` when
    /// the record holds that marker no longer.
    fn settle_marker(
        &self,
        writer: &StateWriter,
        name: &str,
        run: &str,
        cx: &mut App,
    ) -> Result<Option<MarkerEnd>> {
        let engine = self.0.parts.engine.clone();
        if engine.has_record(run, cx) {
            let started = FiringResult::Started {
                run: run.to_string(),
            };
            return Ok(self
                .settler()
                .settle(name, run, &started)
                .then_some(MarkerEnd::Started));
        }
        let zone = self.0.parts.zone;
        writer.transact(|tx| {
            let Some(mut record) = get_record(tx, name)? else {
                return Ok(None);
            };
            let Some(marker) = record.firing.clone().filter(|marker| marker.run == run) else {
                return Ok(None);
            };
            let what = hand_back(&mut record, &marker, zone);
            let reopened = crate::queues::reopen_trigger_claims(tx, name, run)?;
            put_record(tx, name, &record)?;
            Ok(Some(MarkerEnd::HandedBack { what, reopened }))
        })
    }

    /// The firings' part of a handover drain (D13 "Release"), called once the trigger and timer
    /// tasks are stopped ([`TriggerBook::stop`]), so no claim, preflight or start begins
    /// meanwhile. `None` when no firing is in flight: the drain then writes nothing.
    ///
    /// Takes every start in flight off the list. One still in its preflight is dropped (its
    /// preflight is cancelled; the run engine was never called). One whose run engine call has
    /// begun is awaited for at most `timeout` (`lanes.host.handover_timeout_seconds`) and records
    /// its result as the firing's step 3 does (started, or failed with the engine's reason),
    /// clearing its marker without handing the slot back, as a run record may exist. One still
    /// calling at the bound is dropped with its marker set, for the next writer's step 0 to settle
    /// by the run records. Then every other marker is settled as step 0 does, one transaction
    /// each: a reserved run with a record is started, one with none is handed back (`firing of
    /// 03:00 handed back: the engine is moving`), and the next writer's sweep fires it again
    /// within the tolerance. Recording a result writes only the trigger's record, so a halted
    /// lane's job is not released here. Dropped while it waits, the drain puts the starts still
    /// going back on the list, where they record their own result.
    ///
    /// [`TriggerBook::stop`]: crate::TriggerBook::stop
    pub fn drain_firings(&self, timeout: Duration, cx: &mut App) -> Option<Task<SettledMarkers>> {
        let taken = self.starts().take_all();
        if taken.is_empty() {
            return None;
        }
        let (calling, in_preflight): (Vec<_>, Vec<_>) =
            taken.into_iter().partition(InFlightStart::is_calling);
        // Cancels their preflights; their markers are settled below.
        drop(in_preflight);
        let mut awaited = AwaitedStarts {
            list: self.starts().clone(),
            starts: calling,
        };
        let triggers = self.clone();
        let background = self.0.parts.background.clone();
        Some(cx.spawn(async move |cx| {
            {
                let all = std::pin::pin!(futures::future::join_all(
                    awaited.starts.iter_mut().map(|start| &mut start.task)
                ));
                futures::future::select(all, background.timer(timeout)).await;
            }
            let starts = std::mem::take(&mut awaited.starts);
            let mut left = Vec::new();
            for start in &starts {
                if !start.is_done() {
                    log::warn!(
                        "triggers: {}: {}: the start of run {} is still going after {} s; its \
                         firing is left for the next writer",
                        triggers.project(),
                        start.trigger,
                        short_run(&start.run),
                        timeout.as_secs()
                    );
                    left.push(start.run.clone());
                }
            }
            // A start still going is cancelled here, once, with its marker set.
            drop(starts);
            cx.update(|cx| triggers.settle_markers_but(&left, cx))
        }))
    }

    /// Fires trigger `name`: the claim now, in one transaction, and for a claimed firing its
    /// start as a task in the starts in flight. See the module documentation.
    pub fn fire(&self, name: &str, firing: Firing, cx: &mut App) -> FireOutcome {
        let project = self.project().to_string();
        let Some(decl) = self.decl(name) else {
            return FireOutcome::Refused {
                why: format!("no trigger {name} is declared"),
            };
        };
        if matches!(firing, Firing::Scheduled { .. }) && !matches!(decl.on, On::Timer(_)) {
            return FireOutcome::Refused {
                why: format!("trigger {name} has no timer"),
            };
        }
        // The `push` and `dispatcher` actions are fired by a later version; nothing is claimed.
        match &decl.action {
            Action::Workflow { .. } => {}
            Action::Push { .. } => {
                return FireOutcome::Refused {
                    why: format!("trigger {name}: the push action is not supported yet"),
                };
            }
            Action::Dispatcher => {
                return FireOutcome::Refused {
                    why: format!("trigger {name}: the dispatcher action is not supported yet"),
                };
            }
        }
        if self.is_drained() {
            return FireOutcome::Refused {
                why: DRAINING.to_string(),
            };
        }
        let Some(writer) = self.writer() else {
            return FireOutcome::Failed {
                why: "this process no longer writes the project".to_string(),
            };
        };
        match self.claim(&writer, name, &firing) {
            Err(error) => {
                log::error!("triggers: {project}: claiming a firing of {name}: {error:#}");
                FireOutcome::Failed {
                    why: format!("{error:#}"),
                }
            }
            Ok(Claim::Duplicate) => {
                log::debug!("triggers: {project}: {name}: {firing:?} is a duplicate");
                FireOutcome::Duplicate
            }
            Ok(Claim::Skipped { why }) => {
                log::info!("triggers: {project}: {name}: skipped: {why}");
                self.events().emit(TriggerEvent::Skipped {
                    project,
                    trigger: name.to_string(),
                    why: why.clone(),
                });
                FireOutcome::Skipped { why }
            }
            Ok(Claim::Claimed { run }) => {
                self.start(decl, run.clone(), cx);
                FireOutcome::Claimed { run }
            }
        }
    }

    /// The claim of a firing, in one transaction; see the module documentation.
    fn claim(&self, writer: &StateWriter, name: &str, firing: &Firing) -> Result<Claim> {
        let now = stamp(&self.now());
        let limit = self.limits().history_limit;
        let engine = self.0.parts.engine.clone();
        writer.transact(|tx| {
            let mut record = get_record(tx, name)?.unwrap_or_default();
            let duplicate = match firing {
                Firing::Scheduled { slot } => record.last_slot().is_some_and(|last| *slot <= last),
                Firing::Event { key } => record
                    .history
                    .iter()
                    .any(|entry| entry.key.as_deref() == Some(key.as_str())),
                Firing::Manual { .. } => false,
            };
            if duplicate {
                return Ok(Claim::Duplicate);
            }
            let mut entry = HistoryEntry {
                at: now.clone(),
                firing: FiringKind::Manual,
                slot: None,
                key: None,
                by: None,
                run: None,
                result: None,
                note: None,
            };
            match firing {
                Firing::Scheduled { slot } => {
                    entry.firing = FiringKind::Scheduled;
                    entry.slot = Some(stamp(slot));
                }
                Firing::Event { key } => {
                    entry.firing = FiringKind::Event;
                    entry.key = Some(key.clone());
                }
                Firing::Manual { by } => entry.by = Some(by.clone()),
            }
            let busy = if record.firing.is_some() {
                Some(FIRING_IN_PROGRESS.to_string())
            } else {
                record
                    .last_run
                    .as_deref()
                    .filter(|run| engine.run_status(run).is_some_and(blocks_firing))
                    .map(|run| format!("run {} still active", short_run(run)))
            };
            if let Some(why) = busy {
                // The slot (or key) is dealt with: it does not fire later.
                if let Firing::Scheduled { slot } = firing {
                    record.last_slot = Some(stamp(slot));
                }
                let result = FiringResult::Skipped { why: why.clone() };
                entry.result = Some(result.clone());
                record.last_result = Some(result);
                record.push_history(entry, limit);
                put_record(tx, name, &record)?;
                return Ok(Claim::Skipped { why });
            }
            let run = bongos_work_model::new_id();
            record.firing = Some(FiringMarker {
                run: run.clone(),
                since: now.clone(),
                previous_slot: record.last_slot.clone(),
                previous_fired: record.last_fired.clone(),
                key: entry.key.clone(),
            });
            if let Firing::Scheduled { slot } = firing {
                record.last_slot = Some(stamp(slot));
                record.last_fired = Some(stamp(slot));
            }
            record.last_run = Some(run.clone());
            entry.run = Some(run.clone());
            record.push_history(entry, limit);
            put_record(tx, name, &record)?;
            Ok(Claim::Claimed { run })
        })
    }

    /// Starts the claimed firing of `decl` that reserved `run`: one task in the starts in flight
    /// that passes the preflight, calls the run engine once and records the result. A refused or
    /// timed-out preflight is recorded failed with no run.
    fn start(&self, decl: TriggerDecl, run: String, cx: &mut App) {
        let parts = &self.0.parts;
        let settler = Settler {
            project: parts.project.clone(),
            writer: parts.writer.clone(),
            events: parts.events.clone(),
        };
        let engine = parts.engine.clone();
        let host = parts.host.clone();
        let profile = parts.profile.clone();
        let background = parts.background.clone();
        let timeout = self.limits().preflight_timeout;
        let starts: Weak<RefCell<InFlight>> = Rc::downgrade(&parts.starts.0);
        let id = parts.starts.next_id();
        let name = decl.name.clone();
        let reserved = run.clone();
        let phase = Rc::new(Cell::new(StartPhase::Preflight));
        let task_phase = phase.clone();
        let async_cx = cx.to_async();
        let task = parts.foreground.spawn(async move {
            // The preflight, between the claim and the start. It writes nothing: a writer that
            // dies here (or a drain that drops this task) leaves only the claim's marker.
            let checks =
                async_cx.update(|cx| TriggerPreflight::start(&settler.project, &decl.name, cx));
            let refused = preflight(checks, timeout, &background).await;
            let result = match refused {
                Some(failed) => failed,
                None => {
                    let call = async_cx.update(|cx| {
                        let mut request = workflow_request(
                            &settler.project,
                            &decl,
                            &reserved,
                            host.as_ref(),
                            cx,
                        )
                        .map_err(|why| FiringResult::Failed { why })?;
                        request.env = profile
                            .as_ref()
                            .map(|profile| profile.trigger_env(&settler.project, &decl.name))
                            .unwrap_or_default();
                        let workflow = request.workflow.clone().unwrap_or_default();
                        // From here a drain awaits this start instead of dropping it.
                        task_phase.set(StartPhase::Calling);
                        Ok((engine.start_async(request, cx), workflow))
                    });
                    match call {
                        Err(failed) => failed,
                        Ok((call, workflow)) => match call.await {
                            Ok(run) => FiringResult::Started { run },
                            Err(refusal) => refusal_result(&refusal, engine.as_ref(), &workflow),
                        },
                    }
                }
            };
            settler.settle(&decl.name, &reserved, &result);
            task_phase.set(StartPhase::Done);
            if let Some(starts) = starts.upgrade() {
                InFlightStarts(starts).finish(id);
            }
        });
        parts.starts.insert(
            id,
            InFlightStart {
                trigger: name,
                run,
                task,
                id,
                phase,
            },
        );
    }
}
