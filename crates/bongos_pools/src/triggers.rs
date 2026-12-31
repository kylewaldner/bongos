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
use bongos_engine_host::{
    DrainChoice, EngineAccess, EngineAccesses, EngineHostProcess, HandoverRequest, HostCommand,
    LanesVerb, ProgramSpawner, default_host_log_path, start_handover,
};
use bongos_hosted_model::healing::{StopFacts, StopFired, StopSource};
use bongos_lanes::{
    JobEngine, LanesPayload, LanesSettings, LocationInputs, OFF_MESSAGE as LANES_OFF_MESSAGE,
    PROJECT_UNATTENDED, Problem, WindowLanes,
};
use bongos_lanes_model::short_run;
use bongos_pools_model::{Action, Item, On, QueueDecl, TriggerDecl, parse_triggers};
use bongos_project_repo::{ProjectRepositorySettings, StateRead, StateTx, StateWriter};
use bongos_workflow::lifecycle::RefusalKind;
use bongos_workflow::{Refusal, RunStatus, RunTree, StartRequest};
use bongos_workflow_model::record::StartedBy;
use bongos_workflow_model::{InputValue, RunOrigin, UnattendedChoice, UnattendedSource};
use chrono::{DateTime, SecondsFormat, Utc};
use futures::future::Either;
use gpui::{App, BackgroundExecutor, ForegroundExecutor, Global, Task};
use serde::{Deserialize, Serialize};
use settings::Settings as _;

use crate::hooks::PoolsProfileSource;
use crate::queues::{Clock as QueueClock, QueueBook, QueueLimits};
use crate::settings::TriggersSettings;
use crate::trigger_scheduler::Zone;
use bongos_pools_model::QUEUES_NAMESPACE;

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
    Started {
        run: String,
    },
    /// A `push` action pushed item `item` (its sequence number) onto `queue`.
    Pushed {
        queue: String,
        item: u64,
    },
    /// A `dispatcher` action asked for the lanes to start, recorded before it asked; a start
    /// that then fails replaces it with `Failed`.
    StartedDispatcher,
    Skipped {
        why: String,
    },
    Failed {
        why: String,
    },
}

impl FiringResult {
    /// The result as a line of text: `started run 0193abcd`, `pushed item 3 onto fixes`,
    /// `started the lanes`, `skipped: <why>`, `failed: <why>`.
    pub fn text(&self) -> String {
        match self {
            FiringResult::Started { run } => format!("started run {}", short_run(run)),
            FiringResult::Pushed { queue, item } => format!("pushed item {item} onto {queue}"),
            FiringResult::StartedDispatcher => "started the lanes".to_string(),
            FiringResult::Skipped { why } => format!("skipped: {why}"),
            FiringResult::Failed { why } => format!("failed: {why}"),
        }
    }
}

/// `RecordResult { name, run, result }` of the `trigger` host commands: the result of trigger
/// `name`'s firing that reserved `run`, recorded by the writer. A `dispatcher` firing whose lanes
/// start failed after its window handed the writer over sends it from the window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordResult {
    pub name: String,
    pub run: String,
    pub result: FiringResult,
}

/// The commands of the `trigger` namespace of the host commands, as their payload (`verb` names
/// the command, as the command line sends it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verb", rename_all = "snake_case")]
pub enum TriggersCommand {
    /// `trigger fire`: fires trigger `name` by hand, or with `scheduled` as its timer does, at
    /// the latest slot within the tolerance.
    Fire {
        name: String,
        #[serde(default)]
        scheduled: bool,
        /// The person at the sending window's keyboard; taken only from a window of this
        /// executable.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        person: Option<String>,
        /// The inputs a hosted firing stored (`hosted/firing-<id>`), as the texts the workflow
        /// starts with. When present they replace the sources of the declaration's `inputs`
        /// (which a push trigger's `push.sha` could not be read from here); absent, the
        /// declaration's sources are read.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inputs: Option<BTreeMap<String, String>>,
    },
    /// `trigger list`: the declared triggers and their records.
    List,
    RecordResult(RecordResult),
}

/// The namespace of the triggers' host commands.
pub const TRIGGERS_COMMANDS: &str = "trigger";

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
    /// The key of the pending condition row the firing fires (`pending/<name>/<generation>`),
    /// deleted in the transaction that records its result; a handed-back firing leaves it, so the
    /// condition fires again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<String>,
    /// A copying queue trigger's `copied_through` before the claim, given back with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_copied: Option<u64>,
    /// The branch tip a push trigger's claim recorded as `last_tip`, and the one it replaced
    /// (`previous_tip`), given back with the claim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_tip: Option<String>,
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
    /// The sequence number of the last item a copying queue trigger copied (at its first
    /// evaluation, the queue's last item then): it copies only items pushed after it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copied_through: Option<u64>,
    /// The branch tip a push trigger last fired for (at its first evaluation, the tip then,
    /// recorded without firing). Written in the claim's transaction, with the firing record, and
    /// never cleared: a tip equal to it is a duplicate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_tip: Option<String>,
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
    /// The firing's action did what it says, with no run of its own: an item pushed, or the
    /// lanes asked to start; `text` is its result's text.
    Acted {
        project: String,
        trigger: String,
        text: String,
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

    /// Where a push trigger asks for the tip of a branch of the declared code repository
    /// `repository`: its url and token. `None` (the default) when the repository is not declared
    /// here or has no url; the trigger is then not swept.
    fn push_remote(&self, _repository: &str, _cx: &App) -> Option<crate::trigger_push::PushRemote> {
        None
    }

    /// Whether a run is unattended when its trigger does not say.
    fn project_unattended(&self, _cx: &App) -> bool {
        PROJECT_UNATTENDED.value
    }

    /// The user setting `project_repository.secret_patterns`, which a pushed item's fields must
    /// not match.
    fn secret_patterns(&self, cx: &App) -> Vec<String> {
        ProjectRepositorySettings::try_get(cx)
            .map(|settings| settings.secret_patterns.clone())
            .unwrap_or_default()
    }

    /// The scrub of an item's text, which a hosted job sets; `None` (the default on the desktop)
    /// when none is set.
    fn item_scrub(&self, cx: &App) -> Option<Arc<dyn bongos_pools_model::ItemScrub>> {
        bongos_lanes::hosted_write_filter::item_scrub(cx)
    }

    /// Starts the lanes of `project` with no bound and `unattended` as the start's override (a
    /// `dispatcher` action), handing a window's writer to an engine host first; the reason when
    /// the start fails.
    fn start_lanes(
        &self,
        project: &str,
        unattended: Option<bool>,
        cx: &mut App,
    ) -> Task<Result<(), String>>;

    /// Sends `command` to the process that writes `project` now, when this one no longer does.
    fn send_to_writer(
        &self,
        project: &str,
        command: TriggersCommand,
        cx: &mut App,
    ) -> Task<Result<(), String>> {
        let Some(access) = EngineAccesses::get(project, cx) else {
            return Task::ready(Err(format!(
                "project {project} is not reached from this process"
            )));
        };
        let payload = match serde_json::to_value(&command) {
            Ok(payload) => payload,
            Err(error) => return Task::ready(Err(error.to_string())),
        };
        let sending = access.extension(TRIGGERS_COMMANDS, payload, cx);
        cx.spawn(async move |_| {
            sending
                .await
                .map(|_| ())
                .map_err(|error| format!("{error:#}"))
        })
    }
}

/// How a trigger's `dispatcher` action starts a project's lanes with no person and no window to
/// ask. [`init`](crate::init) installs [`start_lanes_engine`], which touches no window; the views'
/// half of the app may replace it with [`LanesStarter::install`]; a process with none installed
/// refuses the start.
#[derive(Clone)]
pub struct LanesStarter(Rc<dyn Fn(&str, Option<bool>, &mut App) -> Task<Result<String>>>);

impl Global for LanesStarter {}

impl LanesStarter {
    /// Installs [`start_lanes_engine`], which a headless engine host needs.
    pub fn install_engine(cx: &mut App) {
        Self::install(start_lanes_engine, cx);
    }

    /// Installs `start`, which resolves with the answer of the start.
    pub fn install(
        start: impl Fn(&str, Option<bool>, &mut App) -> Task<Result<String>> + 'static,
        cx: &mut App,
    ) {
        cx.set_global(LanesStarter(Rc::new(start)));
    }
}

/// `lanes: start` for `project` with no person and no window to ask: with no bound and
/// `unattended` as the start's override. Where the engine host holds the writer, or this process
/// is the engine host, the start is sent to it. A process that holds the writer hands it over to a
/// new engine host first, its runs finishing their current step there, and then sends the start
/// to the host. Resolves with the host's answer; refused at once when lanes are off, and with the
/// reason when the handover or the start fails.
pub fn start_lanes_engine(
    project: &str,
    unattended: Option<bool>,
    cx: &mut App,
) -> Task<Result<String>> {
    if !LanesSettings::try_get(cx).is_some_and(|settings| settings.enabled) {
        return Task::ready(Err(anyhow::anyhow!(LANES_OFF_MESSAGE)));
    }
    let Some(access) = EngineAccesses::get(project, cx) else {
        return Task::ready(Err(anyhow::anyhow!(
            "project {project} is not open in this process"
        )));
    };
    let payload = LanesPayload {
        unattended,
        ..LanesPayload::default()
    };
    let start = HostCommand::Lanes {
        verb: LanesVerb::Start,
        payload: serde_json::to_value(payload).unwrap_or_default(),
    };
    let repo = match &access {
        EngineAccess::Local(repo) if !EngineHostProcess::is_running(cx) => repo.clone(),
        _ => {
            let sending = access.request(start, cx);
            return cx.spawn(async move |_| Ok(answer_message(&sending.await?)));
        }
    };
    let spawner = match ProgramSpawner::current_exe() {
        Ok(spawner) => spawner,
        Err(error) => return Task::ready(Err(error)),
    };
    let log = default_host_log_path(&repo.location().id);
    let request = HandoverRequest {
        choice: DrainChoice::Wait,
        ask_again: None,
    };
    let handing = start_handover(&repo, Arc::new(spawner), log, request, cx);
    cx.spawn(async move |cx| {
        let client = handing.await?;
        // This process is a client of the engine host now; its lanes are the host's.
        let sending = cx.update(|cx| {
            cx.set_global(WindowLanes(None));
            EngineAccess::Remote(client).request(start, cx)
        });
        Ok(answer_message(&sending.await?))
    })
}

/// The text a host answered with.
fn answer_message(answer: &serde_json::Value) -> String {
    answer
        .get("message")
        .and_then(|text| text.as_str())
        .unwrap_or_default()
        .to_string()
}

/// The app's project repositories as the project's locations name them.
pub struct AppTriggerHost {
    pub project: String,
}

impl TriggerHost for AppTriggerHost {
    fn project_unattended(&self, cx: &App) -> bool {
        bongos_workflow::ProjectUnattended::choice(&self.project, cx).value
    }

    fn push_remote(&self, repository: &str, cx: &App) -> Option<crate::trigger_push::PushRemote> {
        crate::hosted_pass::declared_push_remote(&self.project, repository, cx)
    }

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

    fn start_lanes(
        &self,
        project: &str,
        unattended: Option<bool>,
        cx: &mut App,
    ) -> Task<Result<(), String>> {
        let Some(starter) = cx.try_global::<LanesStarter>().cloned() else {
            return Task::ready(Err(
                "lanes cannot be started from a process with no lanes start installed".to_string(),
            ));
        };
        let starting = (starter.0)(project, unattended, cx);
        cx.spawn(async move |_| match starting.await {
            Ok(answer) => {
                log::info!("triggers: the lanes: {answer}");
                Ok(())
            }
            Err(error) => Err(format!("{error:#}")),
        })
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

/// The note of a scheduled firing from outside the scheduler that found no slot in its window.
pub const OUTSIDE_SLOT: &str = "scheduled firing outside its slot";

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
    /// The project's queues, which `push` actions and queue triggers use; none: no queue.
    queues: RefCell<Option<TriggerQueues>>,
    /// The marks of the scheduled firings on the remote authority; none: this engine's own record
    /// alone decides which slot is due.
    remote_marks: RefCell<Option<Arc<crate::remote_triggers::RemoteTriggerMarks>>>,
    /// The project's queues on the remote authority, which `push` actions push onto and copying
    /// queue triggers read; none: the queues are this engine's store's.
    remote_queues: RefCell<Option<Arc<crate::remote_queues::RemoteQueueStore>>>,
    /// Where the condition triggers are kept for the state apply hooks; none: not kept.
    pub(crate) conditions: RefCell<Option<crate::trigger_conditions::ConditionDecls>>,
    /// A drain moves the writer away: no firing claims anything until a take-back.
    drained: Cell<bool>,
    /// Where a failed trigger run is filed as a stop; none: never filed.
    pub(crate) stop_gate: RefCell<Option<crate::trigger_stops::StopGateSource>>,
    /// Which part of a hosted project's engines this process is; decides whether the timers are
    /// swept here.
    role: Cell<HostedRole>,
    /// The hosted run (`BONGOS_HOSTED_RUN_ID`) this engine runs under, when it is a hosted job.
    pub(crate) hosted_run: RefCell<Option<String>>,
    /// The runner label of the lane kind the hosted dispatcher runs workflow firings in (the
    /// `trigger_kind` of `github/github.toml`); `None` when it names no hosted kind.
    pub(crate) hosted_trigger_runner: RefCell<Option<String>>,
}

/// The environment variable that names the role of an engine under a runner label.
pub const HOSTED_ROLE_VARIABLE: &str = "BONGOS_HOSTED_ROLE";

/// The role an engine has under hosted dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HostedRole {
    /// An engine that is not hosted: sweeps the timers and the push triggers itself.
    #[default]
    Unhosted,
    /// The engine of the dispatcher pass: the pass sweeps the timers and the push triggers (once,
    /// through the remote marks), so this engine's own scheduler does not. It still watches the
    /// queues, which the pass does not.
    Dispatcher,
    /// A lane job: no timer is swept here, only the `RunEnded` triggers of its own runs fire.
    Lane,
}

impl HostedRole {
    /// The role named by the value of [`HOSTED_ROLE_VARIABLE`]: `dispatcher` is the dispatcher
    /// pass's engine, any other value a lane job; no value means the engine is not hosted.
    pub fn from_value(value: Option<&str>) -> HostedRole {
        match value {
            None => HostedRole::Unhosted,
            Some("dispatcher") => HostedRole::Dispatcher,
            Some(_) => HostedRole::Lane,
        }
    }

    /// Whether the timers and the push triggers are swept by an engine of this role: only an
    /// engine that is not hosted does; under a runner label the dispatcher pass sweeps them.
    pub fn sweeps_timers(self) -> bool {
        self == HostedRole::Unhosted
    }

    /// Whether the queue and condition triggers are watched by an engine of this role.
    pub fn sweeps_triggers(self) -> bool {
        self != HostedRole::Lane
    }
}

/// What the triggers read of the project's queues.
#[derive(Clone)]
pub struct TriggerQueues {
    /// The queues of the verified commit.
    pub book: QueueBook,
    /// The `queues` settings a consumer's job end reads.
    pub limits: Rc<dyn Fn() -> QueueLimits>,
    /// Self-healing's repair rule while it is on, which a consumer's job end follows as a lane's
    /// does ([`crate::queues::QueuePulls::set_repair`]).
    pub repair: Rc<dyn Fn() -> Option<crate::queues::RepairRule>>,
    /// The time now, as the items keep it.
    pub now: QueueClock,
}

/// The triggers of one project this process is the writer of. Cheap to clone.
#[derive(Clone)]
pub struct Triggers(pub(crate) Rc<Inner>);

/// What a call of [`Triggers::fire`] came to at once; the result of a claimed firing's start
/// comes later, in its record and as a [`TriggerEvent`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FireOutcome {
    /// Nothing was written: no such trigger, a scheduled firing of a trigger with no timer, or a
    /// drained writer.
    Refused { why: String },
    /// A queue trigger found nothing to take now (no open item without a refused start, no item
    /// pushed since its last copy, or its last run still active); nothing was written.
    NothingToTake,
    /// The slot or key was fired already; nothing was written.
    Duplicate,
    /// Recorded as skipped, for `why`.
    Skipped { why: String },
    /// Claimed with run id `run`; its start is in flight.
    Claimed { run: String },
    /// The claim could not be written, so nothing was.
    Failed { why: String },
}

/// What a firing of a queue trigger or a condition carries besides its [`Firing`].
#[derive(Debug, Clone, Default)]
pub(crate) struct FireWith {
    /// The queue item the firing is about.
    pub(crate) item: Option<FiredItem>,
    /// The pending condition row the firing consumes (its key in the triggers namespace).
    pub(crate) pending: Option<String>,
    /// The item a queue trigger takes in the claim's transaction.
    pub(crate) take: Option<Take>,
    /// The branch tip a push trigger's firing is for (`push.sha`); the claim records it as the
    /// record's `last_tip`.
    pub(crate) tip: Option<String>,
    /// The texts the workflow starts with, in place of the declaration's sources (a hosted
    /// firing's stored inputs).
    pub(crate) inputs: Option<BTreeMap<String, String>>,
}

enum Claim {
    Duplicate,
    Skipped {
        why: String,
    },
    Claimed {
        run: String,
        item: Option<FiredItem>,
    },
    /// A queue trigger took nothing: no write at all (or only its first evaluation's).
    Nothing,
}

/// The item a queue trigger's firing takes in its claim.
#[derive(Debug, Clone)]
pub(crate) enum Take {
    /// A consumer claims the oldest open item of the queue without a refused start.
    Consume(QueueDecl),
    /// A copying trigger takes the oldest item pushed after the last one it copied.
    Copy(QueueDecl),
}

/// What a queue trigger's claim did on the remote authority, before its transaction: the
/// network step never runs inside the writer's transaction.
enum RemoteStep {
    /// A copying trigger's queue, read fresh.
    View(crate::remote_queues::RemoteQueueView),
    /// The item a consumer took for the reserved run; `None` when nothing was takeable or the
    /// trigger was busy.
    Taken(Option<Item>),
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

/// The queue item a firing of a queue trigger is about, with its queue's declaration.
#[derive(Debug, Clone, PartialEq)]
pub struct FiredItem {
    pub item: Item,
    /// `None` when the verified commit no longer declares the queue.
    pub queue: Option<QueueDecl>,
    /// Whether the firing claimed the item (a consumer) or works on a copy of its fields.
    pub consumed: bool,
}

/// The source of a push trigger's firing that reads the branch tip it fired for.
pub const PUSH_SHA_SOURCE: &str = "push.sha";

/// The overrides a hosted firing's stored inputs (`hosted/firing-<id>`) give: each must be an
/// input trigger `decl`'s workflow action declares (`push.sha` is stored under the input that
/// reads it), so a stored record cannot set an input the trigger never sets. Any other name is
/// refused, naming the inputs the trigger declares.
pub fn stored_overrides(
    decl: &TriggerDecl,
    stored: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, InputValue>, String> {
    let Action::Workflow { inputs, .. } = &decl.action else {
        return Err(format!("trigger {} has no workflow action", decl.name));
    };
    let undeclared: Vec<&str> = stored
        .keys()
        .filter(|name| !inputs.contains_key(*name))
        .map(String::as_str)
        .collect();
    if !undeclared.is_empty() {
        let declared: Vec<&str> = inputs.keys().map(String::as_str).collect();
        return Err(format!(
            "trigger {}: the stored inputs {} are not inputs the trigger declares ({})",
            decl.name,
            undeclared.join(", "),
            if declared.is_empty() {
                "it declares none".to_string()
            } else {
                format!("it declares {}", declared.join(", "))
            }
        ));
    }
    Ok(stored
        .iter()
        .map(|(name, text)| (name.clone(), InputValue::Text(text.clone())))
        .collect())
}

/// The text one source of a trigger's `inputs` or push `fields` gives: `literal:<text>` is the
/// text, `item.<field>` the field of the item the firing took (`Ok(None)` when the item does
/// not set that field) and `push.sha` the branch tip a push trigger fired for. Any other source is refused: a trigger cannot set it, and the
/// `pool-references` landing check refuses it too.
pub fn source_text(
    trigger: &str,
    name: &str,
    source: &str,
    item: Option<&Item>,
    tip: Option<&str>,
) -> Result<Option<String>, String> {
    if let Some(text) = source.strip_prefix("literal:") {
        return Ok(Some(text.to_string()));
    }
    if source == PUSH_SHA_SOURCE {
        return match tip {
            Some(tip) => Ok(Some(tip.to_string())),
            None => Err(format!(
                "trigger {trigger}: `{name}` reads {source}, but the firing is not a push"
            )),
        };
    }
    if let Some(field) = source.strip_prefix("item.") {
        return match item {
            Some(item) => Ok(item.fields.get(field).cloned()),
            None => Err(format!(
                "trigger {trigger}: `{name}` reads {source}, but the firing took no queue item"
            )),
        };
    }
    log::warn!(
        "triggers: {trigger}: `{name}` reads \"{source}\", which a trigger cannot set; the \
         firing fails"
    );
    Err(format!(
        "trigger {trigger}: `{name}` reads \"{source}\"; a trigger sets only literal:<text> and \
         item.<field>"
    ))
}

/// The input values a trigger's `inputs` (input sources by input name) give its run, read with
/// [`source_text`]: an item field the item does not set is left to the workflow's own source.
pub fn trigger_overrides(
    trigger: &str,
    inputs: &BTreeMap<String, String>,
    item: Option<&Item>,
    tip: Option<&str>,
) -> Result<BTreeMap<String, InputValue>, String> {
    let mut overrides = BTreeMap::new();
    for (name, source) in inputs {
        if let Some(text) = source_text(trigger, name, source, item, tip)? {
            overrides.insert(name.clone(), InputValue::Text(text));
        }
    }
    Ok(overrides)
}

/// The fields a `push` action's `fields` (sources by field name) give the pushed item, read with
/// [`source_text`]; a field whose item field is not set is left out.
pub fn push_fields(
    trigger: &str,
    fields: &BTreeMap<String, String>,
    item: Option<&Item>,
    tip: Option<&str>,
) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    for (name, source) in fields {
        if let Some(text) = source_text(trigger, name, source, item, tip)? {
            out.insert(name.clone(), text);
        }
    }
    Ok(out)
}

/// The unattended choice of a consumer's run on an item: the item's, else the trigger's, else the
/// queue's, else the project's default.
pub fn consumer_unattended(
    item: Option<bool>,
    trigger: Option<bool>,
    queue: Option<bool>,
    project_default: bool,
) -> UnattendedChoice {
    match (item, trigger, queue) {
        (Some(value), _, _) => UnattendedChoice {
            value,
            source: UnattendedSource::Queue,
        },
        (None, Some(value), _) => UnattendedChoice {
            value,
            source: UnattendedSource::Trigger,
        },
        (None, None, Some(value)) => UnattendedChoice {
            value,
            source: UnattendedSource::Queue,
        },
        (None, None, None) => UnattendedChoice {
            value: project_default,
            source: UnattendedSource::Project,
        },
    }
}

/// The start request of a `workflow` action's firing that reserved `run`. A consumer's run on
/// an item with a task (its queue's `task_field`) runs on that task; every other run on the
/// action's own task, or on the project.
pub fn workflow_request(
    project: &str,
    decl: &TriggerDecl,
    run: &str,
    fired: Option<&FiredItem>,
    tip: Option<&str>,
    stored: Option<&BTreeMap<String, String>>,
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
    let item_task = fired
        .filter(|fired| fired.consumed)
        .and_then(|fired| fired.item.task(fired.queue.as_ref()?))
        .map(str::to_string);
    let mut request = match item_task.as_ref().or(task.as_ref()) {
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
    request.overrides = match stored {
        Some(stored) => stored_overrides(decl, stored)?,
        None => trigger_overrides(&decl.name, inputs, fired.map(|fired| &fired.item), tip)?,
    };
    request.started_by = StartedBy::Trigger;
    request.run_id = Some(run.to_string());
    request.unattended = Some(match fired.filter(|fired| fired.consumed) {
        Some(fired) => consumer_unattended(
            fired.item.unattended,
            decl.unattended,
            fired.queue.as_ref().and_then(|queue| queue.unattended),
            host.project_unattended(cx),
        ),
        None => trigger_unattended(decl.unattended, host.project_unattended(cx)),
    });
    request.origin = Some(RunOrigin {
        trigger: decl.name.clone(),
        item: fired
            .filter(|fired| fired.consumed)
            .map(|fired| fired.item.id.clone()),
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
        let result = result.clone();
        self.settle_with(name, run, |_| Ok(result)).is_some()
    }

    /// [`Settler::settle`] of the result `act` gives, run in the same transaction (a push writes
    /// its item there, so the item is pushed exactly when the firing is recorded). An error of
    /// `act` writes nothing. The result recorded, `None` when nothing was.
    fn settle_with(
        &self,
        name: &str,
        run: &str,
        act: impl FnOnce(&mut StateTx) -> Result<FiringResult>,
    ) -> Option<FiringResult> {
        let Some(writer) = self.writer.upgrade() else {
            log::warn!(
                "triggers: {}: {name}: the writer is gone before the result of run {} was \
                 recorded",
                self.project,
                short_run(run)
            );
            return None;
        };
        let settled = writer.transact(|tx| {
            let Some(mut record) = get_record(tx, name)? else {
                return Ok(None);
            };
            let Some(marker) = record.firing.clone().filter(|marker| marker.run == run) else {
                return Ok(None);
            };
            let result = act(tx)?;
            record.firing = None;
            set_result(&mut record, run, &result);
            put_record(tx, name, &record)?;
            // A condition's pending edge is consumed with the firing that started on it.
            if let Some(pending) = &marker.pending {
                tx.kv(TRIGGERS_NAMESPACE).delete(pending)?;
            }
            Ok(Some(result))
        });
        let result = match settled {
            Ok(Some(result)) => result,
            Ok(None) => {
                log::info!(
                    "triggers: {}: {name}: the firing of run {} was settled already",
                    self.project,
                    short_run(run)
                );
                return None;
            }
            // Nothing was recorded, so nothing is told.
            Err(error) => {
                log::error!(
                    "triggers: {}: {name}: recording the result of run {}: {error:#}",
                    self.project,
                    short_run(run)
                );
                return None;
            }
        };
        self.tell(name, &result);
        Some(result)
    }

    /// Logs `result` of trigger `name` and tells the listeners.
    fn tell(&self, name: &str, result: &FiringResult) {
        log::info!("triggers: {}: {name}: {}", self.project, result.text());
        let project = self.project.clone();
        let trigger = name.to_string();
        self.events.emit(match result {
            FiringResult::Started { run } => TriggerEvent::Fired {
                project,
                trigger,
                run: run.clone(),
            },
            FiringResult::Pushed { .. } | FiringResult::StartedDispatcher => TriggerEvent::Acted {
                project,
                trigger,
                text: result.text(),
            },
            FiringResult::Skipped { why } => TriggerEvent::Skipped {
                project,
                trigger,
                why: why.clone(),
            },
            FiringResult::Failed { why } => TriggerEvent::Failed {
                project,
                trigger,
                why: why.clone(),
            },
        });
    }

    /// Records `result` for the firing of `name` that reserved `run`, in place of the result it
    /// recorded (a `dispatcher` whose lanes did not start after all), in one transaction of the
    /// writer this process holds. A failed result reopens, with `refused` set, the queue item the
    /// firing consumed (stamped `now`, when this process keeps queues). `Ok(false)` when the
    /// record names no such firing.
    fn rewrite(
        &self,
        name: &str,
        run: &str,
        result: &FiringResult,
        now: Option<&str>,
    ) -> Result<bool> {
        let writer = self
            .writer
            .upgrade()
            .filter(|writer| !writer.is_released())
            .context("this process no longer writes the project")?;
        let rewritten = writer.transact(|tx| {
            let Some(mut record) = get_record(tx, name)? else {
                return Ok(false);
            };
            if record.last_run.as_deref() != Some(run)
                && !record
                    .history
                    .iter()
                    .any(|entry| entry.run.as_deref() == Some(run))
            {
                return Ok(false);
            }
            set_result(&mut record, run, result);
            put_record(tx, name, &record)?;
            if let (FiringResult::Failed { why }, Some(now)) = (result, now) {
                crate::queues::unconsume_trigger_item(tx, name, run, why, now)?;
            }
            Ok(true)
        })?;
        if rewritten {
            self.tell(name, result);
        }
        Ok(rewritten)
    }
}

/// Sets `result` as the result of the firing that reserved `run` in `record`: its `last_result`
/// while it is the last run, and its history entry.
fn set_result(record: &mut TriggerRecord, run: &str, result: &FiringResult) {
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
    /// `tip` is the branch tip a push trigger's claim recorded, given back here too.
    HandedBack {
        what: String,
        reopened: Vec<u64>,
        tip: Option<String>,
    },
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
    if let Some(previous) = marker.previous_copied {
        record.copied_through = Some(previous);
    }
    // A push claim's tip, only while it is still the one recorded.
    if marker.tip.is_some() && record.last_tip == marker.tip {
        record.last_tip = marker.previous_tip.clone();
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
            queues: RefCell::new(None),
            remote_marks: RefCell::new(None),
            remote_queues: RefCell::new(None),
            conditions: RefCell::new(None),
            drained: Cell::new(false),
            stop_gate: RefCell::new(None),
            role: Cell::new(HostedRole::default()),
            hosted_run: RefCell::new(None),
            hosted_trigger_runner: RefCell::new(None),
        }))
    }

    /// Files a trigger run that ends failed as a stop through the gate `source` gives.
    pub fn set_stop_gate(&self, source: crate::trigger_stops::StopGateSource) {
        *self.0.stop_gate.borrow_mut() = Some(source);
    }

    /// Pushes and takes items of `queues` from now on.
    pub fn set_queues(&self, queues: TriggerQueues) {
        *self.0.queues.borrow_mut() = Some(queues);
    }

    /// Marks every scheduled firing on the remote authority first, so two engines never fire one
    /// due time.
    pub fn set_remote_marks(&self, marks: Arc<crate::remote_triggers::RemoteTriggerMarks>) {
        *self.0.remote_marks.borrow_mut() = Some(marks);
    }

    pub(crate) fn remote_marks(&self) -> Option<Arc<crate::remote_triggers::RemoteTriggerMarks>> {
        self.0.remote_marks.borrow().clone()
    }

    /// Pushes the `push` actions' items onto `store`'s queues, and reads the items a copying
    /// queue trigger copies there.
    pub fn set_remote_queues(&self, store: Arc<crate::remote_queues::RemoteQueueStore>) {
        *self.0.remote_queues.borrow_mut() = Some(store);
    }

    pub(crate) fn remote_queues(&self) -> Option<Arc<crate::remote_queues::RemoteQueueStore>> {
        self.0.remote_queues.borrow().clone()
    }

    pub(crate) fn queues(&self) -> Option<TriggerQueues> {
        self.0.queues.borrow().clone()
    }

    /// While `drained`, every firing is refused before its claim ("the engine is moving to the
    /// host"): a drain sets it, a take-back clears it.
    pub fn set_drained(&self, drained: bool) {
        self.0.drained.set(drained);
    }

    /// Sets the role of this engine under hosted dispatch; a lane job sweeps no timer.
    pub fn set_hosted_role(&self, role: HostedRole) {
        self.0.role.set(role);
    }

    /// Sets the hosted run this engine runs under (the job's `BONGOS_HOSTED_RUN_ID`).
    pub fn set_hosted_run(&self, run: Option<String>) {
        *self.0.hosted_run.borrow_mut() = run;
    }

    /// Sets the runner label of the hosted lane kind that runs workflow firings; an engine that
    /// does not carry it leaves a workflow push trigger to the hosted dispatcher.
    pub fn set_hosted_trigger_runner(&self, runner: Option<String>) {
        *self.0.hosted_trigger_runner.borrow_mut() = runner;
    }

    pub fn hosted_trigger_runner(&self) -> Option<String> {
        self.0.hosted_trigger_runner.borrow().clone()
    }

    pub fn hosted_role(&self) -> HostedRole {
        self.0.role.get()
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

    /// Whether a trigger the scheduler sweeps is declared: a timer, or a push trigger while
    /// `github_lanes.enabled` is on (push triggers are swept only then).
    pub fn has_timer(&self, cx: &App) -> bool {
        let pushes = bongos_project_repo::GithubLanesSettings::try_get(cx)
            .is_some_and(|settings| settings.enabled);
        self.decls().iter().any(|decl| match decl.on {
            On::Timer(_) => true,
            On::Push { .. } => pushes,
            _ => false,
        })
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
        if let Some(conditions) = self.0.conditions.borrow().as_ref() {
            conditions.set(self.project(), &decls);
        }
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

    /// `RecordResult`: records `result` for the firing of `name` that reserved `run`, in place of
    /// the result it recorded, in one transaction (the window a `dispatcher` firing handed the
    /// writer over from sends it when the lanes did not start). `Ok(false)` when the record names
    /// no such firing.
    pub fn record_result(&self, name: &str, run: &str, result: &FiringResult) -> Result<bool> {
        let now = self.queues().map(|queues| (queues.now)());
        self.settler().rewrite(name, run, result, now.as_deref())
    }

    /// Records, in the history of trigger `name`, that a scheduled firing from outside the
    /// scheduler found no slot of the trigger within the tolerance: nothing fired and no slot is
    /// dealt with, so the next sweep or call is not affected.
    pub fn note_outside_slot(&self, name: &str) -> Result<()> {
        let writer = self
            .writer()
            .context("this process no longer writes the project")?;
        let at = stamp(&self.now());
        let limit = self.limits().history_limit;
        writer.transact(|tx| {
            let mut record = get_record(tx, name)?.unwrap_or_default();
            record.push_history(
                HistoryEntry {
                    at,
                    firing: FiringKind::Missed,
                    slot: None,
                    key: None,
                    by: None,
                    run: None,
                    result: None,
                    note: Some(OUTSIDE_SLOT.to_string()),
                },
                limit,
            );
            put_record(tx, name, &record)
        })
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
                Ok(Some(MarkerEnd::HandedBack {
                    what,
                    reopened,
                    tip,
                })) => {
                    log::info!(
                        "triggers: {}: {name}: firing of {what} handed back: {HANDED_BACK_WHY}",
                        self.project()
                    );
                    if let Some(tip) = tip {
                        self.give_back_remote_tip(&name, tip);
                    }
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
        let handed_back = writer.transact(|tx| {
            let Some(mut record) = get_record(tx, name)? else {
                return Ok(None);
            };
            let Some(marker) = record.firing.clone().filter(|marker| marker.run == run) else {
                return Ok(None);
            };
            let what = hand_back(&mut record, &marker, zone);
            let reopened = crate::queues::reopen_trigger_claims(tx, name, run)?;
            put_record(tx, name, &record)?;
            Ok(Some((what, reopened, marker.tip.clone())))
        })?;
        let Some((what, reopened, tip)) = handed_back else {
            return Ok(None);
        };
        // Under a remote authority the items reopen there too, for any engine to take.
        crate::queues::settle_remote_copies(self.remote_queues().as_deref(), &reopened);
        Ok(Some(MarkerEnd::HandedBack {
            what,
            reopened: reopened.iter().map(|item| item.seq).collect(),
            tip,
        }))
    }

    /// Under a remote authority, gives back on the remote the tip a push trigger's handed-back
    /// claim recorded ([`crate::RemoteTriggerMarks::give_back_tip`]), so the next sweep that sees
    /// it fires it, here or on another engine. A give-back that fails is logged; the mark then
    /// keeps the tip.
    fn give_back_remote_tip(&self, name: &str, tip: String) {
        let Some(marks) = self.remote_marks() else {
            return;
        };
        let project = self.project().to_string();
        let name = name.to_string();
        self.0
            .parts
            .background
            .spawn(async move {
                if let Err(error) = marks.give_back_tip(&name, &tip).await {
                    log::warn!(
                        "triggers: {project}: {name}: giving back tip {tip} on the remote: \
                         {error:#}"
                    );
                }
            })
            .detach();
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
        self.fire_with(name, firing, FireWith::default(), cx)
    }

    /// [`Triggers::fire`] with what a queue trigger or a condition adds: the item the firing is
    /// about, and the pending condition row it consumes.
    pub(crate) fn fire_with(
        &self,
        name: &str,
        firing: Firing,
        with: FireWith,
        cx: &mut App,
    ) -> FireOutcome {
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
        match self.claim(&writer, name, &firing, &with) {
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
            Ok(Claim::Claimed { run, item }) => {
                self.start(
                    decl,
                    run.clone(),
                    item.or(with.item),
                    with.tip,
                    with.inputs,
                    cx,
                );
                FireOutcome::Claimed { run }
            }
            Ok(Claim::Nothing) => FireOutcome::NothingToTake,
        }
    }

    /// The claim of a firing, in one transaction; see the module documentation.
    fn claim(
        &self,
        writer: &StateWriter,
        name: &str,
        firing: &Firing,
        with: &FireWith,
    ) -> Result<Claim> {
        let now = stamp(&self.now());
        let limit = self.limits().history_limit;
        let engine = self.0.parts.engine.clone();
        let run = bongos_work_model::new_id();
        // Under a remote authority a queue trigger's network step (the read of a copied queue,
        // the swap that takes a consumer's item) is done here, before the transaction, so the
        // writer is never held across it.
        let store = with.take.as_ref().and_then(|_| self.remote_queues());
        let remote = match (&with.take, &store) {
            (Some(take), Some(store)) => Some(self.remote_step(writer, store, name, take, &run)?),
            _ => None,
        };
        let claimed = writer.transact(|tx| {
            let mut record = get_record(tx, name)?.unwrap_or_default();
            if let Some(take) = &with.take {
                let busy = self.consumer_busy(&record, &tx.as_read())?;
                return self.claim_item(
                    tx,
                    name,
                    record,
                    take,
                    busy,
                    &now,
                    limit,
                    writer,
                    &run,
                    remote.as_ref(),
                );
            }
            let duplicate = match firing {
                Firing::Scheduled { slot } => record.last_slot().is_some_and(|last| *slot <= last),
                Firing::Event { key } => {
                    record
                        .history
                        .iter()
                        .any(|entry| entry.key.as_deref() == Some(key.as_str()))
                        || (with.tip.is_some() && record.last_tip == with.tip)
                }
                Firing::Manual { .. } => false,
            };
            // A pending condition row whose firing is dealt with (fired already, or skipped
            // below) is consumed in this transaction.
            let consume_pending = |tx: &mut StateTx| -> Result<()> {
                match &with.pending {
                    Some(pending) => tx.kv(TRIGGERS_NAMESPACE).delete(pending),
                    None => Ok(()),
                }
            };
            if duplicate {
                consume_pending(tx)?;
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
                if with.tip.is_some() {
                    record.last_tip = with.tip.clone();
                }
                let result = FiringResult::Skipped { why: why.clone() };
                entry.result = Some(result.clone());
                record.last_result = Some(result);
                record.push_history(entry, limit);
                put_record(tx, name, &record)?;
                consume_pending(tx)?;
                return Ok(Claim::Skipped { why });
            }
            let run = run.clone();
            record.firing = Some(FiringMarker {
                run: run.clone(),
                since: now.clone(),
                previous_slot: record.last_slot.clone(),
                previous_fired: record.last_fired.clone(),
                key: entry.key.clone(),
                pending: with.pending.clone(),
                previous_copied: None,
                tip: with.tip.clone(),
                previous_tip: record.last_tip.clone(),
            });
            if let Firing::Scheduled { slot } = firing {
                record.last_slot = Some(stamp(slot));
                record.last_fired = Some(stamp(slot));
            }
            if with.tip.is_some() {
                record.last_tip = with.tip.clone();
            }
            record.last_run = Some(run.clone());
            entry.run = Some(run.clone());
            record.push_history(entry, limit);
            put_record(tx, name, &record)?;
            Ok(Claim::Claimed { run, item: None })
        });
        // An item taken on the remote that the transaction did not keep (busy meanwhile, or
        // the transaction failed) is given back there, for any engine to take.
        if let (Some(RemoteStep::Taken(Some(taken))), Some(store)) = (&remote, &store) {
            let kept = matches!(
                &claimed,
                Ok(Claim::Claimed { item: Some(fired), .. })
                    if fired.item.id == taken.id && fired.item.seq == taken.seq
            );
            if !kept {
                crate::queues::give_back_remote_take(store, taken);
            }
        }
        claimed
    }

    /// Whether a queue trigger whose record is `record` is busy: a firing in progress, or the
    /// run it last started still active. A failed last run that still holds its item may be
    /// retried: the consumer waits until that run is closed and the item settled.
    fn consumer_busy(&self, record: &TriggerRecord, read: &StateRead) -> Result<bool> {
        Ok(match record.last_run.as_deref() {
            _ if record.firing.is_some() => true,
            None => false,
            Some(run) => match self.0.parts.engine.run_status(run) {
                None => false,
                Some(RunStatus::Failed) => crate::queues::trigger_claim_runs(read)?
                    .iter()
                    .any(|claimed| claimed == run),
                Some(status) => blocks_firing(status),
            },
        })
    }

    /// A queue trigger's step on the remote authority `store`, before the claim's transaction:
    /// a copying trigger's queue read fresh; a consumer's item taken for the reserved `run`,
    /// unless the trigger is busy by the store as it is now (the transaction checks again, and a
    /// taken item it does not keep is given back). Awaited on the calling thread, as the claim
    /// is synchronous, but never inside the writer's transaction.
    fn remote_step(
        &self,
        writer: &StateWriter,
        store: &crate::remote_queues::RemoteQueueStore,
        name: &str,
        take: &Take,
        run: &str,
    ) -> Result<RemoteStep> {
        match take {
            Take::Copy(queue) => Ok(RemoteStep::View(futures::executor::block_on(
                store.view(&queue.name),
            )?)),
            Take::Consume(queue) => {
                let record = read_trigger(writer, name)?.unwrap_or_default();
                if writer.read(|read| self.consumer_busy(&record, read))? {
                    return Ok(RemoteStep::Taken(None));
                }
                let queues = self
                    .queues()
                    .map(|queues| queues.book.queues(self.project()))
                    .unwrap_or_default();
                let master = writer.definitions();
                let taken = crate::queues::take_remote_for_trigger(
                    writer, store, queue, &queues, &master, name, run,
                )?;
                Ok(RemoteStep::Taken(taken))
            }
        }
    }

    /// The claim of a queue trigger's firing, in the claim's transaction `tx`: nothing while
    /// `busy` (a firing in progress, or the run it last started still active), so a consumer fires
    /// only once that run is over and a copying trigger copies one item at a time; else the item
    /// `take` names, the run id reserved and the marker set, as any claim. A consumer's item is
    /// claimed for the reserved run in this transaction (no duplicate check: the item's own claim
    /// keeps it from being taken twice, and a reopened item is taken again); under a remote
    /// authority it is taken on the remote first, and its claimed copy kept here. A copying trigger's
    /// key is the item id, and it moves `copied_through` to the item; its first evaluation only
    /// records the queue's last item, so it copies the items pushed from then on.
    #[allow(clippy::too_many_arguments)]
    fn claim_item(
        &self,
        tx: &mut StateTx,
        name: &str,
        mut record: TriggerRecord,
        take: &Take,
        busy: bool,
        now: &str,
        limit: u32,
        writer: &StateWriter,
        run: &str,
        remote: Option<&RemoteStep>,
    ) -> Result<Claim> {
        let mut entry = HistoryEntry {
            at: now.to_string(),
            firing: FiringKind::Event,
            slot: None,
            key: None,
            by: None,
            run: None,
            result: None,
            note: None,
        };
        let run = run.to_string();
        let mut marker = FiringMarker {
            run: run.clone(),
            since: now.to_string(),
            previous_slot: record.last_slot.clone(),
            previous_fired: record.last_fired.clone(),
            key: None,
            pending: None,
            previous_copied: None,
            tip: None,
            previous_tip: None,
        };
        let fired = match take {
            Take::Copy(queue) => {
                // Under a remote authority the items were read there, fresh, before this
                // transaction.
                let remote = match remote {
                    Some(RemoteStep::View(view)) => Some(view),
                    _ => None,
                };
                let Some(through) = record.copied_through else {
                    record.copied_through = Some(match remote {
                        Some(view) => view.sequence,
                        None => crate::queues::last_seq(&tx.as_read(), &queue.name)?,
                    });
                    put_record(tx, name, &record)?;
                    return Ok(Claim::Nothing);
                };
                if busy {
                    return Ok(Claim::Nothing);
                }
                let items = match remote {
                    Some(view) => view.items.iter().map(|shown| shown.item.clone()).collect(),
                    None => {
                        crate::queues::read_items(&tx.as_read().kv(QUEUES_NAMESPACE), &queue.name)?
                    }
                };
                let Some(item) = items.into_iter().find(|item| item.seq > through) else {
                    return Ok(Claim::Nothing);
                };
                entry.key = Some(item.id.clone());
                marker.key = Some(item.id.clone());
                marker.previous_copied = Some(through);
                record.copied_through = Some(item.seq);
                FiredItem {
                    item,
                    queue: Some(queue.clone()),
                    consumed: false,
                }
            }
            Take::Consume(queue) => {
                if busy {
                    return Ok(Claim::Nothing);
                }
                // Under a remote authority the item was taken there before this transaction, so
                // it is consumed once whichever engine fires; its claimed copy here settles it
                // back.
                let claimed = match remote {
                    Some(RemoteStep::Taken(taken)) => {
                        if let Some(item) = taken {
                            crate::queues::keep_remote_trigger_claim(tx, item)?;
                            log::info!(
                                "queues: trigger {name} claims item {} of {} on the remote",
                                item.seq,
                                queue.name
                            );
                        }
                        taken.clone()
                    }
                    _ => {
                        let queues = self
                            .queues()
                            .map(|queues| queues.book.queues(self.project()))
                            .unwrap_or_default();
                        let master = writer.definitions();
                        crate::queues::claim_for_trigger(
                            tx, queue, &queues, &master, name, &run, now,
                        )?
                    }
                };
                let Some(item) = claimed else {
                    return Ok(Claim::Nothing);
                };
                FiredItem {
                    item,
                    queue: Some(queue.clone()),
                    consumed: true,
                }
            }
        };
        entry.note = Some(format!("item {} of {}", fired.item.seq, fired.item.queue));
        entry.run = Some(run.clone());
        record.firing = Some(marker);
        record.last_run = Some(run.clone());
        record.push_history(entry, limit);
        put_record(tx, name, &record)?;
        Ok(Claim::Claimed {
            run,
            item: Some(fired),
        })
    }

    /// Starts the claimed firing of `decl` that reserved `run`: one task in the starts in flight
    /// that passes the preflight, does the action and records the result. A refused or timed-out
    /// preflight is recorded failed with nothing done.
    ///
    /// - `workflow`: one run engine call, its result recorded in the transaction that clears the
    ///   marker. A consumer's item whose start is refused (or skipped, or failed before the call)
    ///   reopens there with `refused` set and no attempt.
    /// - `push`: the item is pushed in the transaction that records the firing, so it is pushed
    ///   exactly once; a push the queue refuses is recorded failed. A consumer's item is `Done` in
    ///   the transaction of the push, or reopens with `refused` set when the push failed.
    /// - `dispatcher`: `StartedDispatcher` is recorded, a consumer's item made `Done` (reopened
    ///   with `refused` set by the rewrite to `Failed`), and the marker cleared, and the start taken
    ///   off the starts in flight, before the lanes are asked to start: in a window that hands
    ///   its writer to an engine host, the handover drain finds no firing in flight. When the
    ///   start fails, the record is rewritten `Failed` by the writer of the moment: here while
    ///   this process still writes the project, else by sending `RecordResult` to the engine host.
    fn start(
        &self,
        decl: TriggerDecl,
        run: String,
        fired: Option<FiredItem>,
        tip: Option<String>,
        stored: Option<BTreeMap<String, String>>,
        cx: &mut App,
    ) {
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
        let queues = self.queues();
        let remote_queues = self.remote_queues();
        let timeout = self.limits().preflight_timeout;
        let starts: Weak<RefCell<InFlight>> = Rc::downgrade(&parts.starts.0);
        let id = parts.starts.next_id();
        let name = decl.name.clone();
        let reserved = run.clone();
        let phase = Rc::new(Cell::new(StartPhase::Preflight));
        let task_phase = phase.clone();
        let async_cx = cx.to_async();
        let finish = move || {
            task_phase.set(StartPhase::Done);
            if let Some(starts) = starts.upgrade() {
                InFlightStarts(starts).finish(id);
            }
        };
        let calling = phase.clone();
        let task = parts.foreground.spawn(async move {
            // The preflight, between the claim and the start. It writes nothing: a writer that
            // dies here (or a drain that drops this task) leaves only the claim's marker.
            let checks =
                async_cx.update(|cx| TriggerPreflight::start(&settler.project, &decl.name, cx));
            let refused = preflight(checks, timeout, &background).await;
            let item = fired.as_ref().map(|fired| &fired.item);
            let consumed = fired
                .as_ref()
                .filter(|fired| fired.consumed)
                .map(|fired| fired.item.id.clone());
            let now = queues.as_ref().map(|queues| (queues.now)());
            // The consumer's item `reopen` settled locally, for the remote's settle.
            let settled: RefCell<Option<bongos_pools_model::Item>> = RefCell::new(None);
            // A consumer's item, in the transaction that records the firing: it stays with a
            // started run (whose end settles it), is consumed by an action done with no run
            // (`push`, `dispatcher`), and goes back to the queue, with the refusal, when the
            // firing ends with nothing done.
            let reopen = |tx: &mut StateTx, result: &FiringResult| -> Result<()> {
                settled.replace(None);
                let (Some(item), Some(now)) = (&consumed, &now) else {
                    return Ok(());
                };
                let why = match result {
                    FiringResult::Started { .. } => return Ok(()),
                    FiringResult::Skipped { why } | FiringResult::Failed { why } => why.clone(),
                    FiringResult::Pushed { .. } | FiringResult::StartedDispatcher => {
                        let ended = crate::queues::consume_trigger_claim(tx, item, &reserved, now)?;
                        settled.replace(ended);
                        return Ok(());
                    }
                };
                let workflow = match &decl.action {
                    Action::Workflow { workflow, .. } => Some(workflow.clone()),
                    _ => None,
                };
                let reopened =
                    crate::queues::refuse_trigger_claim(tx, item, &reserved, &why, workflow, now)?;
                settled.replace(reopened);
                Ok(())
            };
            // Under a remote authority, the item `reopen` settled in a firing just recorded
            // (`recorded`) is settled on the remote too: consumed there once, or open again.
            let settle_remote = |recorded: bool| {
                let item = settled.take().filter(|_| recorded);
                let store = remote_queues.clone();
                async move {
                    crate::queues::settle_remote_copy(store.as_deref(), item.as_ref()).await;
                }
            };
            if let Some(failed) = refused {
                let recorded = settler
                    .settle_with(&decl.name, &reserved, |tx| {
                        reopen(tx, &failed)?;
                        Ok(failed)
                    })
                    .is_some();
                settle_remote(recorded).await;
                finish();
                return;
            }
            match &decl.action {
                Action::Workflow { .. } => {
                    let call = async_cx.update(|cx| {
                        let mut request = workflow_request(
                            &settler.project,
                            &decl,
                            &reserved,
                            fired.as_ref(),
                            tip.as_deref(),
                            stored.as_ref(),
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
                        calling.set(StartPhase::Calling);
                        Ok((engine.start_async(request, cx), workflow))
                    });
                    let result = match call {
                        Err(failed) => failed,
                        Ok((call, workflow)) => match call.await {
                            Ok(run) => FiringResult::Started { run },
                            Err(refusal) => refusal_result(&refusal, engine.as_ref(), &workflow),
                        },
                    };
                    let recorded = settler
                        .settle_with(&decl.name, &reserved, |tx| {
                            reopen(tx, &result)?;
                            Ok(result)
                        })
                        .is_some();
                    settle_remote(recorded).await;
                }
                Action::Push { queue, fields, .. } => {
                    let by = format!("trigger {}", decl.name);
                    let checked = async_cx.update(|cx| {
                        let fields = push_fields(&decl.name, fields, item, tip.as_deref())?;
                        let queues = queues
                            .as_ref()
                            .ok_or_else(|| "this process keeps no queues".to_string())?;
                        let writer = settler.writer.upgrade().ok_or_else(|| {
                            "this process no longer writes the project".to_string()
                        })?;
                        // Read once: the check and the local push use this one (a remote store
                        // has its own).
                        let scrub = host.item_scrub(cx);
                        let check = crate::queues::Queues::new(crate::queues::QueuesParts {
                            project: settler.project.clone(),
                            writer,
                            book: queues.book.clone(),
                            secret_patterns: host.secret_patterns(cx),
                            item_scrub: scrub.clone(),
                            now: queues.now.clone(),
                        });
                        check
                            .check_push(queue, &fields, &crate::queue_links::Links::default())
                            .map_err(|refused| refused.to_string())?;
                        Ok::<_, String>((fields, (queues.now)(), scrub))
                    });
                    let fail = |why: String| {
                        let failed = FiringResult::Failed { why };
                        let recorded = settler
                            .settle_with(&decl.name, &reserved, |tx| {
                                reopen(tx, &failed)?;
                                Ok(failed)
                            })
                            .is_some();
                        settle_remote(recorded)
                    };
                    match (checked, &remote_queues) {
                        (Err(why), _) => fail(why).await,
                        // Under a remote authority the item is pushed onto the remote queue, and
                        // the firing recorded once that push is written.
                        (Ok((fields, _, _)), Some(store)) => {
                            let id = bongos_work_model::new_id();
                            match store.enqueue_with(queue, &id, fields, None, &by).await {
                                Err(error) => {
                                    fail(format!("pushing onto {queue} failed: {error:#}")).await
                                }
                                Ok(item) => {
                                    let pushed = FiringResult::Pushed {
                                        queue: queue.clone(),
                                        item: item.seq,
                                    };
                                    let recorded = settler
                                        .settle_with(&decl.name, &reserved, |tx| {
                                            reopen(tx, &pushed)?;
                                            Ok(pushed)
                                        })
                                        .is_some();
                                    settle_remote(recorded).await;
                                }
                            }
                        }
                        (Ok((fields, at, scrub)), None) => {
                            let pushed = settler.settle_with(&decl.name, &reserved, |tx| {
                                let item = crate::queues::push_in(
                                    tx,
                                    queue,
                                    fields,
                                    None,
                                    &crate::queue_links::Links::default(),
                                    &crate::queue_links::LinkTasks::default(),
                                    &by,
                                    at,
                                    scrub.as_deref(),
                                )?;
                                let pushed = FiringResult::Pushed {
                                    queue: queue.clone(),
                                    item: item.seq,
                                };
                                reopen(tx, &pushed)?;
                                Ok(pushed)
                            });
                            if pushed.is_none() {
                                // The push's transaction failed: nothing was written; the
                                // firing is recorded failed, once.
                                fail(format!("pushing onto {queue} failed")).await;
                            }
                        }
                    }
                }
                Action::Dispatcher => {
                    let recorded = settler
                        .settle_with(&decl.name, &reserved, |tx| {
                            let started = FiringResult::StartedDispatcher;
                            reopen(tx, &started)?;
                            Ok(started)
                        })
                        .is_some();
                    // Off the starts in flight before the start, which may hand the writer
                    // over: the drain neither waits for this task nor finds its marker.
                    finish();
                    settle_remote(recorded).await;
                    if !recorded {
                        return;
                    }
                    let project = settler.project.clone();
                    let starting =
                        async_cx.update(|cx| host.start_lanes(&project, decl.unattended, cx));
                    let Err(why) = starting.await else {
                        return;
                    };
                    let failed = FiringResult::Failed { why };
                    match settler.rewrite(&decl.name, &reserved, &failed, now.as_deref()) {
                        Ok(_) => {}
                        Err(_) => {
                            let command = TriggersCommand::RecordResult(RecordResult {
                                name: decl.name.clone(),
                                run: reserved.clone(),
                                result: failed,
                            });
                            let sending =
                                async_cx.update(|cx| host.send_to_writer(&project, command, cx));
                            if let Err(error) = sending.await {
                                log::error!(
                                    "triggers: {project}: {}: recording that the lanes did not \
                                     start: {error}",
                                    decl.name
                                );
                            }
                        }
                    }
                    return;
                }
            }
            finish();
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

/// The text one source of a halt or alert trigger gives for `stop`: `literal:<text>` is the text
/// and `run.<fact>` the fact of the stop (`Ok(None)` when the stop does not know it). Any other
/// source is refused.
pub fn stop_source_text(
    trigger: &str,
    name: &str,
    source: &str,
    stop: &StopFacts,
) -> Result<Option<String>, String> {
    if let Some(text) = source.strip_prefix("literal:") {
        return Ok(Some(text.to_string()));
    }
    Ok(match source {
        "run.id" => stop.run.clone(),
        "run.workflow" => stop.workflow.clone(),
        "run.task" => stop.task.clone(),
        "run.failure" => Some(stop.reason.clone()),
        "run.class" => Some(stop.class.clone()),
        "run.signature" => Some(stop.signature()),
        "run.evidence" => stop.evidence.clone(),
        _ => {
            return Err(format!(
                "trigger {trigger}: `{name}` reads \"{source}\"; a halt or alert trigger sets only \
                 literal:<text> and run.<fact>"
            ));
        }
    })
}

/// Whether the trigger `on` fires for `stop`: a halt trigger for a lane stop (a halt or a
/// deferral), an alert trigger for a watcher's alert (and, with a `watcher`, only for that one).
fn fires_for(on: &On, stop: &StopFacts) -> bool {
    match (on, &stop.source) {
        (On::Halt, StopSource::Halt | StopSource::Deferred { .. }) => true,
        (On::Alert { watcher }, StopSource::Watcher(name)) => {
            watcher.as_ref().is_none_or(|wanted| wanted == name)
        }
        _ => false,
    }
}

/// Fires the halt and alert triggers of `decls` that match `stop`: each reads its `fields`,
/// `before` and `after` sources against the stop and pushes one item, through the de-duplicating
/// push, onto the queue its push names, so a second stop with the same signature folds into the
/// live item. Files only to those queues; with no matching trigger it does nothing. A trigger
/// whose push is refused ends the call with its error; the ones before it have fired.
pub async fn fire_stop(
    decls: &[TriggerDecl],
    queues: &crate::queues::Queues,
    stop: &StopFacts,
) -> Result<Vec<StopFired>, String> {
    let mut fired = Vec::new();
    for decl in decls.iter().filter(|decl| fires_for(&decl.on, stop)) {
        let Action::Push {
            queue,
            fields,
            before,
            after,
        } = &decl.action
        else {
            continue;
        };
        let mut pushed_fields = BTreeMap::new();
        for (name, source) in fields {
            if let Some(text) = stop_source_text(&decl.name, name, source, stop)? {
                pushed_fields.insert(name.clone(), text);
            }
        }
        let links = |sources: &[String]| -> Result<Vec<String>, String> {
            let mut out = Vec::new();
            for source in sources {
                out.extend(stop_source_text(&decl.name, "link", source, stop)?);
            }
            Ok(out)
        };
        let links = crate::queue_links::Links {
            before: links(before)?,
            after: links(after)?,
            stopped: false,
            ..Default::default()
        };
        let by = format!("trigger {}", decl.name);
        let pushed = queues
            .push_shared_folding(queue, pushed_fields, None, links, &by)
            .await
            .map_err(|refused| format!("trigger {}: {refused}", decl.name))?;
        fired.push(StopFired {
            trigger: decl.name.clone(),
            item: format!("{}#{}", pushed.item.queue, pushed.item.seq),
            folded: pushed.folded,
        });
    }
    Ok(fired)
}
