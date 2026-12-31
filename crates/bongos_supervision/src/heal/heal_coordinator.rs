//! The heal coordinator's bookkeeping: whether healing is on for a run, the healer line of each
//! workflow, the queue that serializes the heals of one workflow, the bounds on how many heals
//! a job gets, and the counts the ledger shows. Rows are in the `kv` namespace `heal` (see
//! [`bongos_supervision_model::heal`]).
//!
//! No heal run starts here: an admitted heal is recorded, and the engine port's `start_heal` is
//! told. A start that fails is logged and the heal is not counted.
//!
//! Every trigger is decided in one pass over the rows and written in one transaction:
//!
//! 1. an alert about the environment goes to the environment handler and is never a heal;
//! 2. a stall stops the stalled try (so the node's own retries follow) when healing is on, and is
//!    never a heal by itself: only a stall on every retry fails the run as a definition failure,
//!    and that failure is the trigger;
//! 3. a run that healing never applies to (started by the healer, in test mode) goes to the
//!    person;
//! 4. an alert on a run whose only attention is a prerequisite wait is shown, never queued or
//!    counted, and does not touch the key streak;
//! 5. the key a heal of the run is handling is muted by it; another key waits in the workflow's
//!    queue while a heal of the workflow runs;
//! 6. otherwise the bounds decide ([`admit`]): a refused trigger goes to the person with a log
//!    row, an admitted one is counted and recorded as the workflow's heal. While self-healing is
//!    on, the stop's fix-queue item bounds it too (`ProjectPort::heal_budget`): before anything
//!    here is counted, the stop is filed and the heal counted and claimed on the item in one write; a
//!    spent or held item, or a begin that fails, starts no heal. The heal's end settles the item
//!    when it healed and releases it to the fix workflow otherwise, through the queue and engine
//!    the claim was made with; an end that cannot reach the queue keeps the claim's row, tried
//!    again at the next end or start, and a start releases the claims of this engine no row
//!    names (a crash between the begin and the commit). `heal: now` is not bounded by the item.
//!
//! An `overrun` line is a healer trigger like any alert on a live run; before it is decided, it
//! is recorded and may stop the overrunning try (see [`crate::heal::heal_overrun`]).
//!
//! When a heal ends, the alerts it muted are shown again and the next queued item is released.
//! A landed fix reruns the failed node and the heal verifies the rerun (see
//! [`crate::heal::heal_rerun`]); a heal past its wall time is cancelled.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use bongos_hosted_model::healing::{HealBegin, HealClaim, StopFacts};
use bongos_supervision_model::bookkeeping::{Admission, JobRows, Limits, Reason, admit};
use bongos_supervision_model::context::next_generation;
use bongos_supervision_model::heal::{
    ACTIVE_PREFIX, ActiveHeal, COUNT_PREFIX, ENDED_PREFIX, HealLine, HealLogRow, HealNow,
    LINE_PREFIX, NEXT_KEY, PAUSED_KEY, QUEUE_PREFIX, QueueItem, RUN_PREFIX, RunSwitch,
    STREAK_PREFIX, Streak, Trigger, active_key, count_key, line_key, log_key, parse_queue_number,
    queue_key, run_key, streak_key,
};
use bongos_supervision_model::router::{AlertRow, AlertState, RoutedTo, parse_alert_key};
use bongos_supervision_model::snapshot::Timestamp;
use bongos_supervision_model::watchers::{Target, To};
use bongos_workflow_model::FailureClass;

use crate::core::heal_error::HealError;
use crate::core::heal_store::{HEAL_NAMESPACE, HealOp, HealStore, json_of};
use crate::core::ports::{EnginePort, ProjectPort};
#[cfg(test)]
use crate::heal::heal_seams::DefinitionHeal;
use crate::heal::heal_seams::{JobHeals, RunFacts};
use crate::heal::heal_starter::{HealEngine, HealWorkingCopies};
use crate::router::router_seams::{INBOX_KIND, InboxAlert, InboxSink};
use crate::router::router_store::SUPERVISION_NAMESPACE;
use crate::watch::supervision_participant::Clock;

impl crate::core::heal_hub::HubCoordinator for Coordinator {
    #[cfg(test)]
    fn project(&self) -> &str {
        Coordinator::project(self)
    }

    fn on_alert(&self, row: &AlertRow) -> Result<(), HealError> {
        Coordinator::on_alert(self, row).map(|_| ())
    }

    fn healing_on(&self, run_id: &str) -> bool {
        Coordinator::healing_on(self, run_id)
    }
}

const ALERT_PREFIX: &str = "supervision/alert/";
/// `watch.interval_seconds` when none is known, in milliseconds.
pub(crate) const DEFAULT_OVERRUN_INTERVAL_MS: i64 = 60_000;
/// The watcher whose alerts stop a try instead of starting a heal.
pub(crate) const STALL_WATCHER: &str = "stall";
/// The prefix of the key of a failure of the environment class.
const ENVIRONMENT_KEY_PREFIX: &str = "environment:";

/// What the coordinator did with one trigger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// `supervision.enabled` is off, or healing is not on for the run: nothing happened.
    Ignored,
    /// Handed to the environment handler; never counted.
    Environment,
    /// A stall: the try was stopped as `Stalled` (healing is on); no heal.
    Stalled,
    /// Shown only: a prerequisite wait.
    Shown,
    /// Healing never applies to the run; the person was told.
    Person,
    /// Muted by the heal in progress.
    Muted { heal_id: String },
    /// Waits for the heal in progress in the workflow.
    Queued,
    /// A heal was recorded (nothing runs yet).
    Started { heal_id: String },
    /// A bound refused it; the person was told.
    Refused { reason: String },
    /// `heal: now` started nothing; `message` says why.
    Declined { message: String },
}

/// One trigger.
pub(crate) struct Input<'a> {
    pub(crate) trigger: Trigger,
    pub(crate) run: String,
    pub(crate) key: String,
    row: Option<&'a AlertRow>,
    /// The person whose yes lets this heal edit although the failure is not of the definition
    /// class.
    edit_by: Option<String>,
    /// The log row text of the heal whose rerun failed with this trigger, for the person.
    heal_row: Option<String>,
    /// The text of the overrun line this trigger is, for an overrun heal.
    overrun_line: Option<String>,
    /// The watcher of the alert a queued trigger came from, as its queue item recorded it (the
    /// alert's row may be gone by the time it is released).
    watcher: Option<String>,
}

/// What the coordinator calls out to, and its clock.
#[derive(Clone)]
pub(crate) struct CoordinatorSeams {
    /// What the coordinator asks of the project: the effective bounds, the heal budgets and where
    /// an alert about the environment goes.
    pub project: Arc<dyn ProjectPort>,
    /// What the coordinator asks of the engine: run facts, starting a heal, stopping tries and the
    /// overrun lines. (Named `engine_port` while [`HealEngine`] still holds the name.)
    pub engine_port: Arc<dyn EnginePort>,
    pub inbox: Arc<dyn InboxSink>,
    pub jobs: Arc<dyn JobHeals>,
    #[cfg(test)]
    pub definitions: Arc<dyn DefinitionHeal>,
    /// What a heal run and its working copy are told after triage.
    pub engine: Arc<dyn HealEngine>,
    pub copies: Arc<dyn HealWorkingCopies>,
    /// What a heal run did, its change and the change's landing, once triage sent it to fix.
    pub landing: Arc<dyn crate::heal::heal_landing::HealLandingSeam>,
    /// Which commit a healed run's lane may take now.
    pub roll: Arc<dyn crate::core::rerun::HealRoll>,
    /// Reruns a healed run's failed node on a fresh definition.
    pub rerun: Arc<dyn crate::core::rerun::HealRerunEngine>,
    /// Whether `supervision.enabled` is on.
    pub enabled: Arc<dyn Fn() -> bool + Send + Sync>,
}

/// The rows the coordinator decides from.
#[derive(Default)]
pub(crate) struct State {
    pub(crate) paused: bool,
    switches: BTreeMap<String, bool>,
    pub(crate) lines: BTreeMap<String, HealLine>,
    pub(crate) active: BTreeMap<String, ActiveHeal>,
    pub(crate) queue: BTreeMap<String, Vec<(u64, QueueItem)>>,
    streaks: BTreeMap<String, Streak>,
    counts: BTreeMap<String, u32>,
    ended: BTreeSet<String>,
    next: u64,
}

fn decode<T>(value: &toml::Value, from_json: fn(&str) -> Result<T, String>) -> Option<T> {
    from_json(json_of(value)?).ok()
}

impl State {
    pub(crate) fn load(store: &dyn HealStore) -> Result<State, HealError> {
        let mut state = State::default();
        for (key, value) in store.scan(HEAL_NAMESPACE, "")? {
            if key == PAUSED_KEY {
                state.paused = true;
            } else if key == NEXT_KEY {
                state.next = value
                    .get("n")
                    .and_then(toml::Value::as_integer)
                    .unwrap_or(0) as u64;
            } else if let Some(run) = key.strip_prefix(RUN_PREFIX) {
                if let Some(switch) = decode(&value, RunSwitch::from_json) {
                    state.switches.insert(run.to_string(), switch.on);
                }
            } else if let Some(workflow) = key.strip_prefix(LINE_PREFIX) {
                if let Some(line) = decode(&value, HealLine::from_json) {
                    state.lines.insert(workflow.to_string(), line);
                }
            } else if key.starts_with(ACTIVE_PREFIX) {
                if let Some(heal) = decode(&value, ActiveHeal::from_json) {
                    state.active.insert(heal.workflow.clone(), heal);
                }
            } else if let Some(rest) = key.strip_prefix(QUEUE_PREFIX) {
                let parsed = rest.rsplit_once('/').and_then(|(workflow, _)| {
                    let n = parse_queue_number(&key, workflow)?;
                    Some((workflow.to_string(), n))
                });
                if let (Some((workflow, n)), Some(item)) =
                    (parsed, decode(&value, QueueItem::from_json))
                {
                    state.queue.entry(workflow).or_default().push((n, item));
                }
            } else if let Some(job) = key.strip_prefix(STREAK_PREFIX) {
                if let Some(streak) = decode(&value, Streak::from_json) {
                    state.streaks.insert(job.to_string(), streak);
                }
            } else if let Some(job) = key.strip_prefix(COUNT_PREFIX) {
                let count = value.get("n").and_then(toml::Value::as_integer);
                state
                    .counts
                    .insert(job.to_string(), count.unwrap_or(0) as u32);
            } else if let Some(job) = key.strip_prefix(ENDED_PREFIX) {
                state.ended.insert(job.to_string());
            }
        }
        for items in state.queue.values_mut() {
            items.sort_by_key(|(n, _)| *n);
        }
        Ok(state)
    }

    fn job_rows(&self, job: &str) -> JobRows {
        JobRows {
            count: self.counts.get(job).copied().unwrap_or(0),
            streak: self.streaks.get(job).cloned(),
            ended: self.ended.contains(job),
        }
    }

    /// Whether healing is on for a run of `facts`' workflow.
    pub(crate) fn healing_on(&self, run: &str, facts: &RunFacts, enabled: bool) -> bool {
        !self.paused
            && !facts.healer_started
            && !facts.test_mode
            && self.switches.get(run).copied().unwrap_or(enabled)
    }
}

fn int_value(n: i64) -> toml::Value {
    let mut table = toml::Table::new();
    table.insert("n".into(), toml::Value::Integer(n));
    toml::Value::Table(table)
}

/// The prefix of the row that holds the claim a heal has on its fix-queue item:
/// `budget/<heal id>`, with the item (`queue#seq`), the engine the claim was made for and the
/// claim's run id, so the claim ends where it was made whatever the settings say by then, and
/// never ends a later claim of the same engine on the same item.
pub(crate) const BUDGET_PREFIX: &str = "budget/";

pub(crate) fn budget_key(heal_id: &str) -> String {
    format!("{BUDGET_PREFIX}{heal_id}")
}

fn budget_op(heal_id: &str, claim: &HealClaim) -> HealOp {
    let mut table = toml::Table::new();
    table.insert("item".into(), toml::Value::String(claim.item.clone()));
    table.insert("engine".into(), toml::Value::String(claim.engine.clone()));
    table.insert("run".into(), toml::Value::String(claim.run.clone()));
    HealOp::Put {
        namespace: HEAL_NAMESPACE,
        key: budget_key(heal_id),
        value: toml::Value::Table(table),
    }
}

/// The claim a `budget/` row holds; `None` for a row that names no item, engine or run.
fn claim_of(value: &toml::Value) -> Option<HealClaim> {
    let item = value.get("item")?.as_str()?;
    // An item the queue could never end (`queue#seq`) is no claim: its row would be swept for
    // good.
    let (queue, seq) = item.rsplit_once('#')?;
    if queue.is_empty() || seq.parse::<u64>().is_err() {
        return None;
    }
    Some(HealClaim {
        item: item.to_string(),
        engine: value.get("engine")?.as_str()?.to_string(),
        run: value.get("run")?.as_str()?.to_string(),
    })
}

/// What the budget said of a heal about to start.
enum Budgeted {
    /// No budget bounds it: the coordinator's own count does.
    Unbounded,
    /// Counted on the claim's fix item, which is claimed for it.
    Allowed(HealClaim),
    /// No heal starts; why.
    Refused(String),
}

/// What [`Coordinator::sweep_claims`] ended.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct SweptClaims {
    /// Claims whose `budget/` row outlived its heal (an end that could not reach the queue), now
    /// ended, by heal id.
    pub ended: Vec<String>,
    /// Heal claims of this engine no heal holds a row for (a crash between the begin and the
    /// heal's record), now released, by item.
    pub released: Vec<String>,
}

fn count_op(job: &str, n: u32) -> HealOp {
    HealOp::Put {
        namespace: HEAL_NAMESPACE,
        key: count_key(job),
        value: int_value(i64::from(n)),
    }
}

/// The heal coordinator of one project.
pub(crate) struct Coordinator {
    project: String,
    pub(crate) store: Arc<dyn HealStore>,
    pub(crate) seams: CoordinatorSeams,
    pub(crate) clock: Clock,
    /// Reads the notes from master and attaches them to a failure; none: nothing is filed.
    pub(crate) learning: Option<Arc<dyn crate::heal::heal_notes::HealLearning>>,
    /// Lists and abandons the healer's working copies at a restart; none: none is touched.
    pub(crate) recovery: Option<Arc<dyn crate::heal::heal_recovery::HealRecovery>>,
    /// `watch.interval_seconds`, in milliseconds: at most one overrun stop per interval.
    pub(crate) overrun_interval_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
    /// Serializes the passes: the rows are read, decided on and written under it.
    pass: Mutex<()>,
    /// Whether a sweep of the fix-queue claims ([`Self::sweep_claims`]) has reached the queue and
    /// ended everything it found since the last claim end that failed; until it has, every pass
    /// of the timer sweeps again ([`Self::sweep_claims_due`]).
    claims_swept: AtomicBool,
}

impl Coordinator {
    pub fn new(
        project: impl Into<String>,
        store: Arc<dyn HealStore>,
        seams: CoordinatorSeams,
        clock: Clock,
    ) -> Self {
        Self {
            project: project.into(),
            store,
            seams,
            clock,
            learning: None,
            recovery: None,
            overrun_interval_ms: Arc::new(|| DEFAULT_OVERRUN_INTERVAL_MS),
            pass: Mutex::new(()),
            claims_swept: AtomicBool::new(false),
        }
    }

    /// The coordinator files what each heal learned through `learning`.
    pub fn with_learning(
        mut self,
        learning: Arc<dyn crate::heal::heal_notes::HealLearning>,
    ) -> Self {
        self.learning = Some(learning);
        self
    }

    /// At most one overrun stop is made per `interval_ms` (`watch.interval_seconds`).
    pub fn with_overrun_interval(
        mut self,
        interval_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) -> Self {
        self.overrun_interval_ms = interval_ms;
        self
    }

    pub fn project(&self) -> &str {
        &self.project
    }

    fn enabled(&self) -> bool {
        (self.seams.enabled)()
    }

    pub(crate) fn lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.pass.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn workflow_enabled(&self, workflow: &str) -> bool {
        self.seams
            .project
            .effective_heal(&self.project, workflow)
            .enabled
            .value
    }

    /// Whether healing is on for `run_id`: not paused, not a run healing never applies to, and
    /// the run's override (else its workflow's effective `[heal] enabled`) says on.
    pub fn healing_on(&self, run_id: &str) -> bool {
        if !self.enabled() {
            return false;
        }
        let Some(facts) = self.seams.engine_port.run_facts(&self.project, run_id) else {
            return false;
        };
        let Ok(state) = State::load(self.store.as_ref()) else {
            return false;
        };
        state.healing_on(run_id, &facts, self.workflow_enabled(&facts.workflow))
    }

    /// A healer alert the router delivered (the entry point of [`ProjectPort::alert_healer`]).
    pub fn on_alert(&self, row: &AlertRow) -> Result<Outcome, HealError> {
        if !self.enabled() {
            return Ok(Outcome::Ignored);
        }
        let run = match &row.line.target {
            Target::Run(id) => id.clone(),
            _ => String::new(),
        };
        let trigger = if row.line.watcher == bongos_supervision_model::router::HALT_WATCHER {
            Trigger::Failure
        } else {
            Trigger::Alert
        };
        let overrun_line = (row.line.watcher == bongos_supervision_model::overrun::WATCHER)
            .then(|| row.line.text.clone());
        let _guard = self.lock();
        self.decide(Input {
            trigger,
            run,
            key: row.line.key.clone(),
            row: Some(row),
            edit_by: None,
            heal_row: None,
            overrun_line,
            watcher: None,
        })
    }

    /// `heal: now` for `run_id`: a heal of the run's failure, whether or not healing is on for
    /// it. It is counted only when its fix lands ([`Self::fix_landed`]).
    #[cfg(test)]
    pub fn heal_now(&self, run_id: &str) -> Result<Outcome, HealError> {
        self.heal_now_with(&HealNow {
            run: run_id.to_string(),
            person: None,
            allow_edit: false,
        })
    }

    /// `heal: now` from a person or the CLI. A run parked on a prerequisite with no failure
    /// starts nothing. A heal of a failure not of the definition class may edit only when
    /// `now.allow_edit` is set by a person (the window with the keyboard marker); otherwise it
    /// may only retry, revise or send the run to the person.
    pub fn heal_now_with(&self, now: &HealNow) -> Result<Outcome, HealError> {
        if !self.enabled() {
            return Ok(Outcome::Ignored);
        }
        let run_id = &now.run;
        let facts = self
            .seams
            .engine_port
            .run_facts(&self.project, run_id)
            .ok_or_else(|| HealError::NoRun {
                run: run_id.to_string(),
            })?;
        // A live run with an overrun line: the overrun heal starts at once.
        let live_overrun = match facts.failure_key {
            Some(_) => None,
            None => self.live_overrun_line(run_id, &facts)?,
        };
        let overrun_line = live_overrun.as_ref().map(|(_, text)| text.clone());
        let Some(key) = facts
            .failure_key
            .clone()
            .or_else(|| live_overrun.map(|(key, _)| key))
        else {
            if let Some(target) = &facts.waits_on {
                return Ok(Outcome::Declined {
                    message: format!(
                        "this run waits on {target} (a prerequisite, not a failure); answer it from the Waits tab or adopt the target"
                    ),
                });
            }
            return Err(HealError::RunHasNoFailure {
                run: run_id.to_string(),
            });
        };
        let edit_by = match (&now.person, now.allow_edit, facts.failure_class) {
            (Some(person), true, class) if class != Some(FailureClass::Definition) => {
                Some(person.clone())
            }
            _ => None,
        };
        let _guard = self.lock();
        self.decide(Input {
            trigger: Trigger::Now,
            run: run_id.clone(),
            key,
            row: None,
            edit_by,
            heal_row: None,
            overrun_line,
            watcher: None,
        })
    }

    fn decide(&self, input: Input<'_>) -> Result<Outcome, HealError> {
        let now = (self.clock)();
        let state = State::load(self.store.as_ref())?;
        let mut ops: Vec<HealOp> = Vec::new();
        let mut notices: Vec<InboxAlert> = Vec::new();

        if let Some(row) = input.row {
            let environment = row.routed_to == RoutedTo::Environment
                || row.line.to == To::Environment
                || input.key.starts_with(ENVIRONMENT_KEY_PREFIX);
            if environment {
                self.seams.project.alert_environment(&self.project, row);
                return Ok(Outcome::Environment);
            }
        }
        let Some(facts) = self.seams.engine_port.run_facts(&self.project, &input.run) else {
            return Ok(Outcome::Ignored);
        };
        let enabled = self.workflow_enabled(&facts.workflow);
        let now_trigger = input.trigger == Trigger::Now;

        if let Some(row) = input.row
            && row.line.watcher == bongos_supervision_model::overrun::WATCHER
            && let Some(outcome) = self.overrun_alert(row, &input, &facts, &state, enabled, now)?
        {
            return Ok(outcome);
        }

        if let Some(row) = input.row
            && row.line.watcher == STALL_WATCHER
        {
            if !state.healing_on(&input.run, &facts, enabled) {
                return Ok(Outcome::Ignored);
            }
            let Some(node) = input.key.splitn(3, ':').nth(2) else {
                log::error!(
                    "supervision: no node in the stall key {} of {}",
                    input.key,
                    input.run
                );
                return Ok(Outcome::Ignored);
            };
            if let Err(error) = self
                .seams
                .engine_port
                .stop_stalled(&self.project, &input.run, node)
            {
                log::error!(
                    "supervision: stopping the stalled try {node} of {}: {error}",
                    input.run
                );
            }
            return Ok(Outcome::Stalled);
        }

        if facts.healer_started || facts.test_mode {
            if !now_trigger && !state.switches.get(&input.run).copied().unwrap_or(enabled) {
                return Ok(Outcome::Ignored);
            }
            let why = if facts.healer_started {
                "the run was started by the healer"
            } else {
                "the run is a test-mode run"
            };
            self.refuse(&input, &facts, why, now, &mut ops, &mut notices);
            self.store.commit(&ops)?;
            self.notify(notices);
            return Ok(Outcome::Person);
        }

        if facts.prerequisite_only {
            if let Some(row) = input.row {
                self.put_alert_state(row, AlertState::Shown, &mut ops)?;
                self.store.commit(&ops)?;
            }
            return Ok(Outcome::Shown);
        }

        let workflow = facts.workflow.clone();
        if let Some(active) = state.active.get(&workflow)
            && active.rerun.is_some()
            && active.run == input.run
            && input.trigger == Trigger::Failure
            && active.overrun_line.is_some()
            && facts.status == Some(bongos_workflow::RunStatus::Running)
        {
            // The stop that restarted an overrunning try on the fix failed the run for a moment;
            // the rerun runs again, so the failure is stale.
            return Ok(Outcome::Ignored);
        }
        if let Some(active) = state.active.get(&workflow)
            && active.rerun.is_some()
            && active.run == input.run
            && input.trigger == Trigger::Failure
        {
            // The rerun of a landed fix failed: verify ends the heal, then decides the failure.
            // This comes before the healing-on and paused gates so a heal in verify always ends,
            // even when a person paused healing or turned it off for the run meanwhile.
            return self.rerun_failed(active.clone(), input, now);
        }

        if !now_trigger && !state.healing_on(&input.run, &facts, enabled) {
            return Ok(Outcome::Ignored);
        }
        if now_trigger && state.paused {
            return Ok(Outcome::Ignored);
        }

        if let Some(active) = state.active.get(&workflow) {
            if active.run == input.run && active.key == input.key && !now_trigger {
                let mut active = active.clone();
                active.muted += 1;
                let heal_id = active.heal_id.clone();
                if let Some(row) = input.row {
                    self.put_alert_state(
                        row,
                        AlertState::Muted {
                            heal_id: Some(heal_id.clone()),
                        },
                        &mut ops,
                    )?;
                }
                ops.push(HealOp::put_heal(active_key(&workflow), active.to_json()));
                self.store.commit(&ops)?;
                return Ok(Outcome::Muted { heal_id });
            }
            let n = state
                .queue
                .get(&workflow)
                .and_then(|items| items.last())
                .map_or(0, |(n, _)| *n)
                + 1;
            let item = QueueItem {
                run: input.run.clone(),
                key: input.key.clone(),
                alert_seq: input.row.map_or(0, |row| row.line.seq),
                trigger: input.trigger,
                edit_by: input.edit_by.clone(),
                overrun_line: input.overrun_line.clone(),
                watcher: input
                    .row
                    .map(|row| row.line.watcher.clone())
                    .or_else(|| input.watcher.clone()),
            };
            ops.push(HealOp::put_heal(queue_key(&workflow, n), item.to_json()));
            self.store.commit(&ops)?;
            return Ok(Outcome::Queued);
        }

        self.admit_and_start(&input, &facts, &state, now, ops)
    }

    /// The rerun of `heal`'s landed fix failed with `input`: the heal ends (its log row says
    /// how), then the failure is decided as a new trigger. The same key meets the streak the
    /// landed fix counted, so at `same_key_limit` healing ends for the run and it goes to the
    /// person with the heal's row; another key is a new trigger under the bounds. When no new
    /// heal of the workflow started, the next item of its queue is released.
    fn rerun_failed(
        &self,
        heal: ActiveHeal,
        input: Input<'_>,
        now: Timestamp,
    ) -> Result<Outcome, HealError> {
        let why = if input.key == heal.key {
            "escalated: the rerun failed with the same key".to_string()
        } else {
            format!(
                "escalated: the rerun failed with another key: {}",
                input.key
            )
        };
        let change_id = heal
            .landing
            .as_ref()
            .map(|landing| landing.change_id.clone())
            .filter(|id| !id.is_empty());
        let commit = heal.rerun.as_ref().map(|rerun| rerun.commit.clone());
        let (op, row) = self.end_row_op(&heal, &why, change_id.as_deref(), commit);
        let state = State::load(self.store.as_ref())?;
        let notes_lines = self.file_notes(&heal, &row);
        let mut ops = self.end_ops(&state, &heal, now, notes_lines)?;
        ops.push(op);
        self.store.commit(&ops)?;
        let outcome = self.decide(Input {
            heal_row: Some(row.text()),
            ..input
        })?;
        let state = State::load(self.store.as_ref())?;
        if !state.paused && !state.active.contains_key(&heal.workflow) {
            self.release_next(&state, &heal.workflow, now, Vec::new())?;
        }
        Ok(outcome)
    }

    /// Admits the trigger and starts the workflow's heal, or hands it to the person; `ops` are
    /// the writes the caller already decided, committed in the same transaction.
    fn admit_and_start(
        &self,
        input: &Input<'_>,
        facts: &RunFacts,
        state: &State,
        now: Timestamp,
        mut ops: Vec<HealOp>,
    ) -> Result<Outcome, HealError> {
        let mut notices: Vec<InboxAlert> = Vec::new();
        let effective = self
            .seams
            .project
            .effective_heal(&self.project, &facts.workflow);
        let limits = Limits {
            max_per_job: effective.max_per_job.value,
            same_key_limit: effective.same_key_limit.value,
        };
        let rows = state.job_rows(&facts.job);
        if let Admission::Refuse(reason) = admit(&facts.job, &input.key, &rows, &limits) {
            if let Reason::SameKey { .. } = reason {
                // A fix that reproduces its key ends healing for the run: its later alerts are
                // only shown (until a person turns healing on for it again).
                ops.push(HealOp::put_heal(
                    run_key(&input.run),
                    RunSwitch { on: false }.to_json(),
                ));
            }
            let reason = reason.to_string();
            self.refuse(input, facts, &reason, now, &mut ops, &mut notices);
            self.store.commit(&ops)?;
            self.notify(notices);
            return Ok(Outcome::Refused { reason });
        }
        // With self-healing on, the heals of the stop are counted on its fix-queue item before
        // anything here is counted or started, so a crash from here on costs a heal and never
        // adds one.
        let claim = match self.begin_budget(input) {
            Budgeted::Unbounded => None,
            Budgeted::Allowed(item) => Some(item),
            Budgeted::Refused(reason) => {
                self.refuse(input, facts, &reason, now, &mut ops, &mut notices);
                self.store.commit(&ops)?;
                self.notify(notices);
                return Ok(Outcome::Refused { reason });
            }
        };
        let counted = input.trigger != Trigger::Now;
        let count = rows.count + u32::from(counted);
        let heal_id = format!("heal-{}", state.next + 1);
        let heal = ActiveHeal {
            heal_id: heal_id.clone(),
            workflow: facts.workflow.clone(),
            run: input.run.clone(),
            job: facts.job.clone(),
            key: input.key.clone(),
            trigger: input.trigger,
            started_at: now,
            muted: 0,
            heal_number: rows.count + 1,
            of: limits.max_per_job,
            class: facts.failure_class,
            edit_by: input.edit_by.clone(),
            cause: None,
            landing: None,
            rerun: None,
            recurring: self.recurs(&facts.workflow, &input.run, &input.key, now),
            overrun_line: input.overrun_line.clone(),
        };
        let mut line = state
            .lines
            .get(&facts.workflow)
            .cloned()
            .unwrap_or_default();
        line.generation += 1;
        line.assigned_at = now;
        let streak = match rows.streak {
            Some(streak) if streak.key == input.key => streak,
            _ => Streak {
                key: input.key.clone(),
                count: 0,
            },
        };
        // `next` is a counter row, not JSON.
        ops.push(HealOp::Put {
            namespace: HEAL_NAMESPACE,
            key: NEXT_KEY.to_string(),
            value: int_value((state.next + 1) as i64),
        });
        ops.push(HealOp::put_heal(
            active_key(&facts.workflow),
            heal.to_json(),
        ));
        ops.push(HealOp::put_heal(line_key(&facts.workflow), line.to_json()));
        ops.push(HealOp::put_heal(streak_key(&facts.job), streak.to_json()));
        if counted {
            ops.push(count_op(&facts.job, count));
        }
        if let Some(claim) = &claim {
            ops.push(budget_op(&heal_id, claim));
        }
        if let Err(error) = self.store.commit(&ops) {
            // Nothing was recorded: the item goes back to the fix workflow. A release that fails
            // leaves a claim no row holds, which the sweep at the next start releases.
            if let Some(claim) = &claim {
                self.end_budget_claim(&heal_id, claim, false);
            }
            return Err(error);
        }
        if counted && let Err(error) = self.seams.jobs.set_heals(&self.project, &facts.job, count) {
            log::error!(
                "supervision: setting the heal count of job {}: {error}",
                facts.job
            );
        }
        if let Err(error) = self.seams.engine_port.start_heal(&self.project, &heal) {
            log::error!(
                "supervision: starting {} of {} for {}: {error}",
                heal.workflow,
                self.project,
                heal.key
            );
            // The heal never ran: free the workflow's line and give back the count.
            let mut undo = vec![HealOp::delete_heal(active_key(&facts.workflow))];
            if counted {
                undo.push(count_op(&facts.job, rows.count));
            }
            // The item's count keeps the heal (it began), and its claim goes back to the fix
            // workflow; a release that fails keeps the claim's row for the next sweep.
            if let Some(claim) = &claim
                && self.end_budget_claim(&heal_id, claim, false)
            {
                undo.push(HealOp::delete_heal(budget_key(&heal_id)));
            }
            self.store.commit(&undo)?;
            if counted
                && let Err(error) = self
                    .seams
                    .jobs
                    .set_heals(&self.project, &facts.job, rows.count)
            {
                log::error!(
                    "supervision: setting the heal count of job {}: {error}",
                    facts.job
                );
            }
            return Ok(Outcome::Refused {
                reason: error.to_string(),
            });
        }
        Ok(Outcome::Started { heal_id })
    }

    /// The engine refused to start the heal run of `heal_id` after the heal was recorded (the
    /// start is asked of the engine on another thread): the heal's count is given back, its
    /// working copy abandoned, its log row says why, and the heal ends (its muted alerts shown
    /// again, its workflow's queue released).
    pub fn start_refused(&self, heal_id: &str, error: &str) -> Result<Option<Outcome>, HealError> {
        let _guard = self.lock();
        let state = State::load(self.store.as_ref())?;
        let Some(heal) = state
            .active
            .values()
            .find(|heal| heal.heal_id == heal_id)
            .cloned()
        else {
            return Ok(None);
        };
        let count = state.counts.get(&heal.job).copied().unwrap_or(0);
        if heal.trigger != Trigger::Now && count > 0 {
            self.store.commit(&[count_op(&heal.job, count - 1)])?;
            if let Err(error) = self
                .seams
                .jobs
                .set_heals(&self.project, &heal.job, count - 1)
            {
                log::error!(
                    "supervision: setting the heal count of job {}: {error}",
                    heal.job
                );
            }
        }
        if let Err(error) = self.seams.copies.abandon(&self.project, heal_id)
            && !crate::heal::heal_recovery::copy_gone(&error)
        {
            log::error!("supervision: abandoning the working copy of {heal_id}: {error}");
        }
        self.end_row(
            &heal,
            &format!("refused: the heal run did not start: {error}"),
            None,
            None,
        )?;
        // A heal that never ran learned nothing: no notes are filed, unlike `heal_ended`.
        let now = (self.clock)();
        let state = State::load(self.store.as_ref())?;
        let ops = self.end_ops(&state, &heal, now, None)?;
        if state.paused {
            self.store.commit(&ops)?;
            return Ok(Some(Outcome::Ignored));
        }
        let mut state = state;
        state.active.remove(&heal.workflow);
        Ok(Some(self.release_next(&state, &heal.workflow, now, ops)?))
    }

    /// A trigger the coordinator hands to the person: a log row and a notice.
    pub(crate) fn refuse(
        &self,
        input: &Input<'_>,
        facts: &RunFacts,
        reason: &str,
        now: Timestamp,
        ops: &mut Vec<HealOp>,
        notices: &mut Vec<InboxAlert>,
    ) {
        let log = HealLogRow {
            at: now,
            run: input.run.clone(),
            workflow: facts.workflow.clone(),
            key: input.key.clone(),
            action: format!("person: {reason}"),
            class: facts
                .failure_class
                .map(FailureClass::label)
                .unwrap_or_default()
                .to_string(),
            cause: String::new(),
            cost_usd: 0.0,
            ..HealLogRow::default()
        };
        let n = self.next_log_number();
        ops.push(HealOp::put_heal(log_key(n), log.to_json()));
        notices.push(InboxAlert {
            kind: INBOX_KIND,
            target: format!("run:{}", input.run),
            summary: format!("{} is not healed: {reason}", facts.workflow),
            body: match &input.heal_row {
                Some(text) => format!("{} ({}): {reason}\n\n{text}", facts.workflow, input.key),
                None => format!("{} ({}): {reason}", facts.workflow, input.key),
            },
            at: now,
        });
    }

    pub(crate) fn next_log_number(&self) -> u64 {
        let rows = self
            .store
            .scan(HEAL_NAMESPACE, bongos_supervision_model::heal::LOG_PREFIX)
            .unwrap_or_default();
        rows.iter()
            .filter_map(|(key, _)| key.rsplit('/').next()?.parse::<u64>().ok())
            .max()
            .unwrap_or(0)
            + 1
    }

    pub(crate) fn notify(&self, notices: Vec<InboxAlert>) {
        for notice in notices {
            if let Err(error) = self.seams.inbox.deliver(&self.project, &notice) {
                log::error!("supervision: notice for {}: {error}", self.project);
            }
        }
    }

    /// The row key of `row` in the router's namespace, found by the line it holds.
    fn alert_row_key(&self, row: &AlertRow) -> Result<Option<String>, HealError> {
        for (key, value) in self.store.scan(SUPERVISION_NAMESPACE, ALERT_PREFIX)? {
            if parse_alert_key(&key).is_none() {
                continue;
            }
            let Some(stored) = json_of(&value).and_then(|json| AlertRow::from_json(json).ok())
            else {
                continue;
            };
            if stored.line == row.line {
                return Ok(Some(key));
            }
        }
        Ok(None)
    }

    fn put_alert_state(
        &self,
        row: &AlertRow,
        state: AlertState,
        ops: &mut Vec<HealOp>,
    ) -> Result<(), HealError> {
        let Some(key) = self.alert_row_key(row)? else {
            return Ok(());
        };
        let mut updated = row.clone();
        updated.state = state;
        ops.push(HealOp::put_alert(key, updated.to_json()));
        Ok(())
    }

    /// The heal of `workflow` in progress, if any.
    #[cfg(test)]
    pub fn active_heal(&self, workflow: &str) -> Result<Option<ActiveHeal>, HealError> {
        Ok(State::load(self.store.as_ref())?.active.remove(workflow))
    }

    /// Whether a heal of any of `runs` is in progress or queued behind another heal of its
    /// workflow (it starts when that one ends); `false` while the rows cannot be read or the
    /// project has none.
    pub fn heal_in_flight(&self, runs: &[String]) -> bool {
        State::load(self.store.as_ref()).is_ok_and(|state| {
            state.active.values().any(|heal| runs.contains(&heal.run))
                || state
                    .queue
                    .values()
                    .flatten()
                    .any(|(_, item)| runs.contains(&item.run))
        })
    }

    /// The fix of heal `heal_id` landed. The streak of the heal's job counts it, and a
    /// `heal: now` heal is counted now (its count and the ledger's with it).
    #[cfg(test)]
    pub fn fix_landed(&self, heal_id: &str) -> Result<(), HealError> {
        let _guard = self.lock();
        self.fix_landed_locked(heal_id)
    }

    /// [`Self::fix_landed`] with the pass lock held.
    pub(crate) fn fix_landed_locked(&self, heal_id: &str) -> Result<(), HealError> {
        let state = State::load(self.store.as_ref())?;
        let Some(heal) = state.active.values().find(|heal| heal.heal_id == heal_id) else {
            return Ok(());
        };
        let mut ops = Vec::new();
        if let Some(mut streak) = state.streaks.get(&heal.job).cloned()
            && streak.key == heal.key
        {
            streak.count += 1;
            ops.push(HealOp::put_heal(streak_key(&heal.job), streak.to_json()));
        }
        let mut counted = None;
        if heal.trigger == Trigger::Now {
            let count = state.counts.get(&heal.job).copied().unwrap_or(0) + 1;
            ops.push(count_op(&heal.job, count));
            counted = Some((heal.job.clone(), count));
        }
        self.store.commit(&ops)?;
        if let Some((job, count)) = counted
            && let Err(error) = self.seams.jobs.set_heals(&self.project, &job, count)
        {
            log::error!("supervision: setting the heal count of job {job}: {error}");
        }
        Ok(())
    }

    /// Heal `heal_id` ended: the alerts it muted are shown again, and the next queued item of
    /// its workflow is released (decided like a new trigger).
    pub fn heal_ended(&self, heal_id: &str) -> Result<Option<Outcome>, HealError> {
        let _guard = self.lock();
        self.heal_ended_locked(heal_id)
    }

    /// [`Self::heal_ended`] with the pass lock held.
    pub(crate) fn heal_ended_locked(&self, heal_id: &str) -> Result<Option<Outcome>, HealError> {
        let now = (self.clock)();
        let state = State::load(self.store.as_ref())?;
        let Some(heal) = state
            .active
            .values()
            .find(|heal| heal.heal_id == heal_id)
            .cloned()
        else {
            return Ok(None);
        };
        let row = self.latest_log_row(&heal).unwrap_or_else(|| HealLogRow {
            outcome: "ended".to_string(),
            ..HealLogRow::default()
        });
        let notes_lines = self.file_notes(&heal, &row);
        let ops = self.end_ops(&state, &heal, now, notes_lines)?;
        if state.paused {
            // `heal: resume` releases what waits.
            self.store.commit(&ops)?;
            return Ok(Some(Outcome::Ignored));
        }
        let mut state = state;
        state.active.remove(&heal.workflow);
        Ok(Some(self.release_next(&state, &heal.workflow, now, ops)?))
    }

    /// The stop a heal of `input` files: the stop the router files for the same alert
    /// ([`crate::router::notices::watcher_stop`]), so a failure the router and a heal both file is one
    /// fix-queue item. A trigger with no alert row (none was found for a queued one) is the stop
    /// of its key, with the watcher its trigger names or its queue item recorded; `None` when
    /// neither names one (an item queued before the watcher was recorded whose alert row is
    /// gone): a stop under a guessed watcher would be another item than the router's.
    fn stop_of(&self, input: &Input<'_>) -> Option<StopFacts> {
        if let Some(row) = input.row {
            return Some(crate::router::notices::watcher_stop(row));
        }
        let watcher = if input.trigger == Trigger::Failure {
            bongos_supervision_model::router::HALT_WATCHER
        } else if input.overrun_line.is_some() {
            bongos_supervision_model::overrun::WATCHER
        } else {
            input
                .watcher
                .as_deref()
                .filter(|watcher| !watcher.is_empty())?
        };
        Some(crate::router::notices::alert_stop(
            Some(&input.run),
            &input.key,
            watcher,
        ))
    }

    /// The stored alert row a queued `item` came from, found by its line's sequence, key and run.
    fn queued_alert(&self, item: &QueueItem) -> Option<AlertRow> {
        if item.alert_seq == 0 {
            return None;
        }
        self.store
            .scan(SUPERVISION_NAMESPACE, ALERT_PREFIX)
            .ok()?
            .into_iter()
            .filter(|(key, _)| parse_alert_key(key).is_some())
            .filter_map(|(_, value)| AlertRow::from_json(json_of(&value)?).ok())
            .find(|row| {
                row.line.seq == item.alert_seq
                    && row.line.key == item.key
                    && row.line.target == Target::Run(item.run.clone())
            })
    }

    /// What the budget says of the heal `input` is about to start: unbounded while there is no
    /// budget (self-healing off) or for `heal: now`, which a person asked for.
    fn begin_budget(&self, input: &Input<'_>) -> Budgeted {
        if input.trigger == Trigger::Now {
            return Budgeted::Unbounded;
        }
        let Some(budget) = self.seams.project.heal_budget(&self.project) else {
            return Budgeted::Unbounded;
        };
        let Some(stop) = self.stop_of(input) else {
            log::error!(
                "supervision: no watcher is known for the queued heal of {} for {} (its alert row is gone): no stop is filed and no heal starts",
                input.run,
                input.key
            );
            return Budgeted::Refused(
                "the alert it was queued for is gone, so its fix-queue item is not known".into(),
            );
        };
        let begun = budget
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .begin_heal(&stop);
        match begun {
            Ok(HealBegin::Allowed {
                item, engine, run, ..
            }) => Budgeted::Allowed(HealClaim { item, engine, run }),
            Ok(HealBegin::Spent { item, heals }) => Budgeted::Refused(format!(
                "the heals of fix item {item} are spent ({heals} counted); the fix workflow takes it"
            )),
            Ok(HealBegin::Held { item, .. }) => Budgeted::Refused(format!(
                "fix item {item} is held by another heal or the fix workflow"
            )),
            Err(error) => {
                log::error!(
                    "supervision: counting the heal of {} for {}: {error}",
                    input.run,
                    input.key
                );
                Budgeted::Refused(format!("the fix queue could not count the heal: {error}"))
            }
        }
    }

    /// Settles (when `healed`) or releases the claim heal `heal_id` holds, through the queue and
    /// the engine the claim names; whether it ended. A failure is logged, the caller keeps the
    /// claim's row (when it has one), and the next pass of the timer sweeps again
    /// ([`Self::sweep_claims_due`]).
    fn end_budget_claim(&self, heal_id: &str, claim: &HealClaim, healed: bool) -> bool {
        let ended = self.try_end_budget_claim(heal_id, claim, healed);
        if !ended {
            self.claims_swept.store(false, Ordering::SeqCst);
        }
        ended
    }

    fn try_end_budget_claim(&self, heal_id: &str, claim: &HealClaim, healed: bool) -> bool {
        let Some(budget) = self.seams.project.heal_claims(&self.project) else {
            log::error!(
                "supervision: no fix queue to end the claim of {heal_id} on {} by {}: the queues cannot be reached; kept for the next sweep",
                claim.item,
                claim.engine
            );
            return false;
        };
        let ended = budget
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .end_heal(claim, healed);
        match ended {
            Ok(()) => true,
            Err(error) => {
                log::error!(
                    "supervision: ending the claim of {heal_id} on {} by {}: {error}; kept for the next sweep",
                    claim.item,
                    claim.engine
                );
                false
            }
        }
    }

    /// Heal `heal_id`'s `budget/` row, if it has one: the claim it holds, `None` for a row that
    /// names no item, engine and run. An error when the rows cannot be read.
    fn budget_row(&self, heal_id: &str) -> Result<Option<Option<HealClaim>>, HealError> {
        let key = budget_key(heal_id);
        Ok(self
            .store
            .scan(HEAL_NAMESPACE, &key)?
            .into_iter()
            .find(|(found, _)| *found == key)
            .map(|(_, value)| claim_of(&value)))
    }

    /// Whether a log row says heal `heal_id` healed (`heal_rerun` writes this outcome when the
    /// rerun of the landed fix succeeded).
    fn healed(&self, heal_id: &str) -> bool {
        self.store
            .scan(HEAL_NAMESPACE, bongos_supervision_model::heal::LOG_PREFIX)
            .unwrap_or_default()
            .iter()
            .filter_map(|(_, value)| HealLogRow::from_json(json_of(value)?).ok())
            .any(|row| row.heal_id.as_deref() == Some(heal_id) && row.outcome == "healed")
    }

    /// Ends the claim `heal` holds on its fix item, if it holds one: settled when the heal's last
    /// row says it healed, released otherwise. The write that drops the claim's row, `None` when
    /// it has none or the claim could not be ended (the row then stays for the next sweep).
    fn end_claim_of(&self, heal: &ActiveHeal) -> Option<HealOp> {
        let key = budget_key(&heal.heal_id);
        let claim = match self.budget_row(&heal.heal_id) {
            Ok(Some(Some(claim))) => claim,
            Ok(Some(None)) => {
                log::error!(
                    "supervision: the claim row of {} names no item, engine and run; dropped",
                    heal.heal_id
                );
                return Some(HealOp::delete_heal(key));
            }
            Ok(None) => return None,
            Err(error) => {
                log::error!(
                    "supervision: reading the claim row of {}: {error}; kept for the next sweep",
                    heal.heal_id
                );
                return None;
            }
        };
        let healed = self.latest_log_row(heal).is_some_and(|row| {
            row.heal_id.as_deref() == Some(heal.heal_id.as_str()) && row.outcome == "healed"
        });
        self.end_budget_claim(&heal.heal_id, &claim, healed)
            .then(|| HealOp::delete_heal(key))
    }

    /// Ends the claim of each `budget/` row whose heal is not in progress in `state` (its end
    /// could not reach the queue then), as the heal ended: settled when a log row says it healed.
    /// The writes that drop the rows ended (and those that cannot be read), the heals they were
    /// of, and the claims the rows that stay name.
    fn end_orphan_rows(
        &self,
        state: &State,
    ) -> Result<(Vec<HealOp>, Vec<String>, BTreeSet<HealClaim>), HealError> {
        let live: BTreeSet<&str> = state
            .active
            .values()
            .map(|heal| heal.heal_id.as_str())
            .collect();
        let mut named = BTreeSet::new();
        let mut ended = Vec::new();
        let mut ops = Vec::new();
        for (key, value) in self.store.scan(HEAL_NAMESPACE, BUDGET_PREFIX)? {
            let Some(heal_id) = key.strip_prefix(BUDGET_PREFIX) else {
                continue;
            };
            let Some(claim) = claim_of(&value) else {
                log::error!(
                    "supervision: the claim row of {heal_id} names no item, engine and run; dropped"
                );
                ops.push(HealOp::delete_heal(key.clone()));
                continue;
            };
            if !live.contains(heal_id)
                && self.end_budget_claim(heal_id, &claim, self.healed(heal_id))
            {
                ops.push(HealOp::delete_heal(key.clone()));
                ended.push(heal_id.to_string());
            } else {
                named.insert(claim);
            }
        }
        Ok((ops, ended, named))
    }

    /// Ends what fix-queue claims no heal in progress owns, under the pass lock: each `budget/`
    /// row whose heal is no longer in progress (its end could not reach the queue) is ended as
    /// the heal ended (settled when a log row says it healed) and dropped; then each claim a heal
    /// on this engine holds in the fix queue that no `budget/` row names (the process died
    /// between the begin and the commit that records the heal) is released to the fix workflow.
    /// A claim a heal in progress holds is never touched: its row is written with the heal's. Run
    /// after a restart ([`Self::started`]) and then on every pass of the timer until one sweep
    /// reached the queue and ended all it found ([`Self::sweep_claims_due`]); every heal's end
    /// also tries the rows again (only the first half, which needs no read of the fix queue).
    pub fn sweep_claims(&self) -> Result<SweptClaims, HealError> {
        let _guard = self.lock();
        self.sweep_claims_locked()
    }

    /// [`Self::sweep_claims`] while no sweep has done its work yet (the fix queue was not ready
    /// at the start, say, or a claim end failed since): `None` when there is nothing to sweep, or
    /// no fix queue to sweep with yet (asked again at the next pass).
    pub fn sweep_claims_due(&self) -> Option<Result<SweptClaims, HealError>> {
        if self.claims_swept.load(Ordering::SeqCst) {
            return None;
        }
        self.seams.project.heal_claims(&self.project)?;
        Some(self.sweep_claims())
    }

    /// Whether the last sweep did all its work: no claim is left due ([`Self::sweep_claims_due`]).
    pub fn claims_swept(&self) -> bool {
        self.claims_swept.load(Ordering::SeqCst)
    }

    /// [`Self::sweep_claims`] with the pass lock held.
    pub(crate) fn sweep_claims_locked(&self) -> Result<SweptClaims, HealError> {
        // Done unless something below fails (a failed end clears it as well).
        self.claims_swept.store(true, Ordering::SeqCst);
        let swept = self.sweep_claims_once();
        if !matches!(swept, Ok((_, true))) {
            self.claims_swept.store(false, Ordering::SeqCst);
        }
        swept.map(|(swept, _)| swept)
    }

    /// One sweep, and whether it did all its work.
    fn sweep_claims_once(&self) -> Result<(SweptClaims, bool), HealError> {
        let state = State::load(self.store.as_ref())?;
        let (ops, ended, named) = self.end_orphan_rows(&state)?;
        if !ops.is_empty() {
            self.store.commit(&ops)?;
        }
        let mut swept = SweptClaims {
            ended,
            released: Vec::new(),
        };
        let Some(budget) = self.seams.project.heal_claims(&self.project) else {
            return Ok((swept, false));
        };
        let mut budget = budget.lock().unwrap_or_else(|error| error.into_inner());
        let held = match budget.heal_claims() {
            Ok(held) => held,
            Err(error) => {
                log::error!(
                    "supervision: reading the heal claims of {} in the fix queue: {error}; swept again at the next pass",
                    self.project
                );
                return Ok((swept, false));
            }
        };
        let mut complete = true;
        for claim in held {
            if named.contains(&claim) {
                continue;
            }
            match budget.end_heal(&claim, false) {
                Ok(()) => {
                    log::info!(
                        "supervision: released {} of {}, claimed by a heal on {} that no heal holds",
                        claim.item,
                        self.project,
                        claim.engine
                    );
                    swept.released.push(claim.item);
                }
                Err(error) => {
                    complete = false;
                    log::error!(
                        "supervision: releasing {} of {}, claimed by a heal on {} that no heal holds: {error}",
                        claim.item,
                        self.project,
                        claim.engine
                    )
                }
            }
        }
        Ok((swept, complete))
    }

    /// The writes that end `heal`, whatever the end: its row goes (so its wall-time timer
    /// stops and its workflow's queue may move), its line becomes the next generation (no
    /// context used, no session; `notes_lines` is the size of the notes just filed) and records
    /// the end, and the alerts it muted are shown again. The key and count rows are not touched.
    pub(crate) fn end_ops(
        &self,
        state: &State,
        heal: &ActiveHeal,
        now: Timestamp,
        notes_lines: Option<u32>,
    ) -> Result<Vec<HealOp>, HealError> {
        let mut ops = vec![HealOp::delete_heal(active_key(&heal.workflow))];
        if let Some(op) = self.end_claim_of(heal) {
            ops.push(op);
        }
        // The claims earlier ends could not end are tried again with this one.
        match self.end_orphan_rows(state) {
            Ok((orphans, _, _)) => ops.extend(orphans),
            Err(error) => log::error!(
                "supervision: reading the claim rows of {}: {error}; kept for the next sweep",
                self.project
            ),
        }
        let line = state.lines.get(&heal.workflow).cloned().unwrap_or_default();
        let mut line = next_generation(&line, now);
        line.last_heal = Some(now);
        if let Some(lines) = notes_lines {
            line.notes_lines = lines;
        }
        ops.push(HealOp::put_heal(line_key(&heal.workflow), line.to_json()));
        for (key, value) in self.store.scan(SUPERVISION_NAMESPACE, ALERT_PREFIX)? {
            let Some(mut row) = json_of(&value).and_then(|json| AlertRow::from_json(json).ok())
            else {
                continue;
            };
            if row.state
                == (AlertState::Muted {
                    heal_id: Some(heal.heal_id.clone()),
                })
            {
                row.state = AlertState::Shown;
                ops.push(HealOp::put_alert(key, row.to_json()));
            }
        }
        Ok(ops)
    }

    /// Releases the first queued item of `workflow` (decided like a new trigger), committing
    /// `ops` with it; with nothing queued, only `ops` are committed.
    pub(crate) fn release_next(
        &self,
        state: &State,
        workflow: &str,
        now: Timestamp,
        mut ops: Vec<HealOp>,
    ) -> Result<Outcome, HealError> {
        let next = state
            .queue
            .get(workflow)
            .and_then(|items| items.first())
            .cloned();
        let Some((n, item)) = next else {
            self.store.commit(&ops)?;
            return Ok(Outcome::Ignored);
        };
        ops.push(HealOp::delete_heal(queue_key(workflow, n)));
        let Some(facts) = self.seams.engine_port.run_facts(&self.project, &item.run) else {
            self.store.commit(&ops)?;
            return Ok(Outcome::Ignored);
        };
        // The alert row it came from, so its heal files the stop the router files for it.
        let row = self.queued_alert(&item);
        let input = Input {
            trigger: item.trigger,
            run: item.run.clone(),
            key: item.key,
            row: row.as_ref(),
            edit_by: item.edit_by,
            heal_row: None,
            overrun_line: item.overrun_line,
            watcher: item.watcher,
        };
        self.admit_and_start(&input, &facts, state, now, ops)
    }

    /// The job ended: no heal starts for it after.
    #[cfg(test)]
    pub fn job_ended(&self, job: &str) -> Result<(), HealError> {
        let _guard = self.lock();
        self.store.commit(&[HealOp::Put {
            namespace: HEAL_NAMESPACE,
            key: bongos_supervision_model::heal::ended_key(job),
            value: crate::core::heal_store::json_value("{}".into()),
        }])
    }

    /// `heal: toggle` on a run: flips the run's override (from what healing is now), and says
    /// whether healing is on for it now.
    pub fn toggle_run(&self, run_id: &str) -> Result<bool, HealError> {
        let _guard = self.lock();
        let facts = self
            .seams
            .engine_port
            .run_facts(&self.project, run_id)
            .ok_or_else(|| HealError::NoRun {
                run: run_id.to_string(),
            })?;
        let state = State::load(self.store.as_ref())?;
        let current = state
            .switches
            .get(run_id)
            .copied()
            .unwrap_or_else(|| self.workflow_enabled(&facts.workflow));
        let on = !current;
        self.store.commit(&[HealOp::put_heal(
            run_key(run_id),
            RunSwitch { on }.to_json(),
        )])?;
        Ok(on)
    }

    /// `heal: toggle` on a workflow definition: changes its `[heal] enabled` through the
    /// definition seam.
    #[cfg(test)]
    pub fn toggle_definition(&self, workflow: &str) -> Result<bool, HealError> {
        self.seams.definitions.toggle(&self.project, workflow)
    }

    /// `heal: pause`: no new heal starts; a run or a running heal goes on.
    pub fn pause(&self) -> Result<(), HealError> {
        let _guard = self.lock();
        self.store
            .commit(&[HealOp::put_heal(PAUSED_KEY.to_string(), "{}".to_string())])
    }

    /// `heal: resume`.
    /// It releases the first queued item of each workflow with no running heal.
    pub fn resume(&self) -> Result<(), HealError> {
        let _guard = self.lock();
        self.store
            .commit(&[HealOp::delete_heal(PAUSED_KEY.to_string())])?;
        let now = (self.clock)();
        let workflows: Vec<String> = State::load(self.store.as_ref())?
            .queue
            .keys()
            .cloned()
            .collect();
        for workflow in workflows {
            let state = State::load(self.store.as_ref())?;
            if state.active.contains_key(&workflow) {
                continue;
            }
            self.release_next(&state, &workflow, now, Vec::new())?;
        }
        Ok(())
    }
}
