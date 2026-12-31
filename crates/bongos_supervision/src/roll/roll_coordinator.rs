//! The roll coordinator: how landed definition changes reach running lanes, one lane at a time.
//!
//! - Classification: on every new verified commit (and at start, so a crash between a landing
//!   and its row loses nothing) every landed change after the last classified one gets a row
//!   `change/<seq>` in the `roll` namespace: its files classed by the project's compatibility
//!   declaration, its kind, and the mark its commit carries or a person set (row `mark/<seq>`).
//!   The first start records the verified commit as the fleet commit and classifies nothing
//!   before it.
//! - Pickup: [`RollCoordinator::commit_for_job`] answers the lanes' definition policy with the
//!   pure [`pickup::decide`]; each `Use` for a free lane is recorded in `lane/<lane id>`.
//!   Nothing ever stops a job: every answer applies at the lane's next job start.
//! - The canary: the first lane to ask while a change marked safe has not passed takes it; the
//!   others keep the last passed commit until one of its jobs passes verification (or, when
//!   verification did not run for it, ends `Succeeded`). Then the fleet commit advances. A
//!   definition failure of the canary's job holds the change and raises a healer alert.
//! - The routing table's commit ([`RollCoordinator::routing_commit`]) and a heal's rerun
//!   ([`HealRoll`]) walk the same rows.
//! - Stop-first changes: each gets one ask, row `stop/<seq>`, with a notice. Nothing stops until a
//!   person agrees ([`RollCoordinator::agree`], or [`RollCoordinator::apply`]); the rollout
//!   ([`crate::roll::roll_rollout`]) then stops every lane at its job boundary and restarts the
//!   dispatcher on master.
//!
//! Everything does nothing (answers master) while supervision is off.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard};

use bongos_lanes::{
    BeforeJob, JobCommit, JobDefinitionPolicies, JobDefinitionPolicy, JobEnd, JobHook, JobHookCx,
    JobHooks,
};
use bongos_lanes_model::{JobRecord, LaneId};
use bongos_project_repo::{HistoryKind, ProjectRepo, RepoEvent, StateWriter};
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, WORKFLOW_FILE, WORKFLOWS_DIR};
use bongos_project_repo_model::parse_trailers;
use bongos_supervision_model::FileSet;
use bongos_supervision_model::compat::{
    self, ChangeKind, DECLARATION_FILE, Declaration, Kind, Mark, PathClass, kind_of,
};
use bongos_supervision_model::pickup::{self, Answer, PickupInput, Point};
use bongos_supervision_model::roll::{
    APPLIED_UPTO_KEY, CANARY_KEY, CHANGE_PREFIX, CanaryRow, CanaryState, ChangeRow, CommitAt,
    FLEET_KEY, JsonRow, LANE_PREFIX, LaneCommit, MARK_PREFIX, MarkRow, RERUN_PREFIX,
    ROLL_NAMESPACE, RerunRow, Restart, STOP_PREFIX, SetBy, StopRow, StopState, agreed_stop_first,
    change_key, lane_key, mark_key, rerun_key, seq_of_key, stop_key,
};
use bongos_supervision_model::snapshot::Timestamp;
use bongos_unattended::{RoutingSource, RoutingSources, VerificationEvent, VerificationEvents};
use bongos_workflow::{RunStatus, WorkflowEngine, WorkflowEvent};
use bongos_workflow_model::FailureClass;
use bongos_workflow_model::record::{EndState, Lifecycle};
use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::{App, AppContext as _, Global, Task};

use crate::core::heal_store::{HealOp, HealStore, json_of};
use crate::core::rerun::{HealRerunEngine, HealRoll, RerunCommit};
use crate::core::run_facts::RunFactsSource;
use crate::roll::roll_error::RollError;
use crate::roll::roll_hub::RollHub;
use crate::roll::roll_mark::{RecordedAuthor, decide_landed_mark};
use crate::roll::roll_rollout::Agreement;
use crate::supervision_settings::RollSettings;

/// The note of a canary pass counted from a job's `Succeeded` end.
pub(crate) const PASSED_VERIFICATION_OFF: &str = "passed (job succeeded; verification off)";
/// The note of a canary pass counted from a verification event.
pub(crate) const PASSED_VERIFIED: &str = "passed (verification passed)";
/// The trailer of a landing's compatibility mark.
const COMPATIBILITY_TRAILER: &str = "Bongos-Compatibility";

/// One commit of master, in landing order (`seq` from 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Landing {
    pub seq: u64,
    pub commit: String,
    /// Empty for a commit that is not a landing.
    pub change_id: String,
    pub subject: String,
}

/// What the classification reads of one landing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LandingDetails {
    /// The commit message, whose trailers carry the author and the mark.
    pub message: String,
    /// The changed files, relative to the definitions folder.
    pub files: Vec<String>,
    /// The changed files, the compatibility declaration and every workflow definition, before
    /// and after the change.
    pub before: FileSet,
    pub after: FileSet,
    pub landed_at: Timestamp,
}

/// The project's master as the roll reads it.
pub(crate) trait RollRepo: Send + Sync {
    /// The verified commit; `None` before there is one.
    fn master(&self) -> Option<String>;
    /// Every commit landed on master, oldest first.
    fn landings(&self) -> Result<Vec<Landing>, RollError>;
    fn details(&self, landing: &Landing) -> Result<LandingDetails, RollError>;
}

/// What the roll reads of the lanes.
pub(crate) trait RollLanes: Send + Sync {
    /// How many lanes the project has; an error when the lanes' records cannot be read.
    fn lane_count(&self) -> Result<usize, RollError>;
    /// The commit the dispatcher reads the lane table at; `None` with no dispatcher record.
    fn table_commit(&self) -> Option<String>;
    /// Whether the lane holds a job (it asks for a commit it will not use now).
    fn has_job(&self, lane: &str) -> bool;
}

/// Whether the success-end checks ran for a run (its log has a `Verifying` event).
pub trait VerificationLog: Send + Sync {
    fn ran(&self, project: &str, run: &str) -> bool;
}

/// Raises an alert for the healer about a run.
pub trait RollAlerts: Send + Sync {
    fn healer(&self, project: &str, run: &str, key: &str, text: &str);
}

/// What a person is told of the stop-first rollout.
pub trait RollNotices: Send + Sync {
    /// A stop-first change asks a person to stop every lane; called once per change.
    fn ask(&self, project: &str, row: &StopRow);
    /// The rollout handled the rerun row `row` of a heal: `note` is
    /// "rerun after rollout: <outcome>".
    fn rerun_note(&self, project: &str, row: &RerunRow, note: &str);
    /// The rollout of the agreed ask `row` waits: its `note` says why. Called once per wait.
    fn waiting(&self, project: &str, row: &StopRow);
}

/// The live runs of a project no lane started, which a stop of every lane does not touch.
pub trait HandStartedRuns: Send + Sync {
    fn live(&self, project: &str) -> Vec<String>;
}

/// No hand-started run is known.
pub struct NoHandStartedRuns;

impl HandStartedRuns for NoHandStartedRuns {
    fn live(&self, _project: &str) -> Vec<String> {
        Vec::new()
    }
}

/// What the roll coordinator calls out to.
#[derive(Clone)]
pub(crate) struct RollSeams {
    /// `supervision.enabled`.
    pub enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    /// `supervision.roll`.
    pub settings: Arc<dyn Fn() -> RollSettings + Send + Sync>,
    pub repo: Arc<dyn RollRepo>,
    pub lanes: Arc<dyn RollLanes>,
    pub runs: Arc<dyn RunFactsSource>,
    pub verification: Arc<dyn VerificationLog>,
    pub alerts: Arc<dyn RollAlerts>,
    pub notices: Arc<dyn RollNotices>,
    pub hand_started: Arc<dyn HandStartedRuns>,
    /// Reruns a healed run's failed node once the rollout applied its fix.
    pub rerun: Arc<dyn HealRerunEngine>,
}

/// How a lane's job ended, as the canary counts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobOutcome {
    Succeeded,
    Failed,
    /// Cancelled, refused or dropped: nothing to count.
    Other,
}

/// The rows of the `roll` namespace.
#[derive(Debug, Default)]
struct Rows {
    changes: Vec<ChangeRow>,
    marks: BTreeMap<u64, MarkRow>,
    lanes: BTreeMap<String, LaneCommit>,
    fleet: Option<CommitAt>,
    canary: Option<CanaryRow>,
    applied_upto: Option<CommitAt>,
    stops: BTreeMap<u64, StopRow>,
    reruns: Vec<RerunRow>,
}

impl Rows {
    fn load(store: &dyn HealStore) -> Result<Self, RollError> {
        let mut rows = Rows::default();
        for (key, value) in store.scan(ROLL_NAMESPACE, "")? {
            let Some(json) = json_of(&value) else {
                continue;
            };
            let parsed = if key.starts_with(CHANGE_PREFIX) {
                ChangeRow::from_json(json).map(|row| rows.changes.push(row))
            } else if key.starts_with(MARK_PREFIX) {
                match seq_of_key(&key) {
                    Some(seq) => MarkRow::from_json(json).map(|row| {
                        rows.marks.insert(seq, row);
                    }),
                    None => Ok(()),
                }
            } else if let Some(lane) = key.strip_prefix(LANE_PREFIX) {
                LaneCommit::from_json(json).map(|row| {
                    rows.lanes.insert(lane.to_string(), row);
                })
            } else if key == FLEET_KEY {
                CommitAt::from_json(json).map(|row| rows.fleet = Some(row))
            } else if key == CANARY_KEY {
                CanaryRow::from_json(json).map(|row| rows.canary = Some(row))
            } else if key == APPLIED_UPTO_KEY {
                CommitAt::from_json(json).map(|row| rows.applied_upto = Some(row))
            } else if key.starts_with(STOP_PREFIX) {
                StopRow::from_json(json).map(|row| {
                    rows.stops.insert(row.seq, row);
                })
            } else if key.starts_with(RERUN_PREFIX) {
                RerunRow::from_json(json).map(|row| rows.reruns.push(row))
            } else {
                Ok(())
            };
            if let Err(error) = parsed {
                log::error!("supervision: the roll row {key} does not read: {error}");
            }
        }
        rows.changes.sort_by_key(|row| row.seq);
        Ok(rows)
    }

    /// The landing order of `commit`, when it is classified or the fleet commit.
    fn point_of(&self, commit: &str) -> Option<Point> {
        self.changes
            .iter()
            .rev()
            .find(|row| row.commit == commit)
            .map(|row| Point {
                seq: row.seq,
                commit: row.commit.clone(),
            })
            .or_else(|| {
                self.fleet
                    .as_ref()
                    .filter(|fleet| fleet.commit == commit)
                    .map(Point::from)
            })
    }

    fn last_classified(&self) -> Option<u64> {
        let changes = self.changes.last().map(|row| row.seq);
        let fleet = self.fleet.as_ref().map(|fleet| fleet.seq);
        changes.max(fleet)
    }
}

fn put(key: impl Into<String>, row: &impl JsonRow) -> HealOp {
    HealOp::put_roll(key.into(), row.to_json())
}

pub(crate) struct RollCoordinator {
    project: String,
    store: Arc<dyn HealStore>,
    seams: RollSeams,
    clock: Arc<dyn Fn() -> Timestamp + Send + Sync>,
    lock: Mutex<()>,
    /// Woken when a person agrees to a stop or a lane job ends: the rollout acts.
    agreed: Mutex<Vec<mpsc::UnboundedSender<()>>>,
}

/// What [`RollCoordinator::apply`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    /// Row `applied_upto`, now master.
    pub upto: Option<CommitAt>,
    /// The asks agreed to.
    pub agreed: Vec<u64>,
    /// Why the pending asks were not agreed to (the caller is not a person at a window).
    pub refused: Option<String>,
    /// A held canary was released.
    pub released: bool,
}

/// What a stop-first agreement says of what `apply` did.
pub fn roll_message(applied: &Applied) -> String {
    if let Some(refused) = &applied.refused {
        return refused.clone();
    }
    match applied.agreed.len() {
        0 => "No ask waits for an answer".to_string(),
        1 => format!(
            "Agreed to stop and restart for change {}",
            applied.agreed[0]
        ),
        n => format!("Agreed to stop and restart for {n} changes"),
    }
}

impl RollCoordinator {
    pub fn new(
        project: impl Into<String>,
        store: Arc<dyn HealStore>,
        seams: RollSeams,
        clock: Arc<dyn Fn() -> Timestamp + Send + Sync>,
    ) -> Self {
        Self {
            project: project.into(),
            store,
            seams,
            clock,
            lock: Mutex::new(()),
            agreed: Mutex::new(Vec::new()),
        }
    }

    pub fn project(&self) -> &str {
        &self.project
    }

    fn enabled(&self) -> bool {
        (self.seams.enabled)()
    }

    pub(crate) fn is_enabled(&self) -> bool {
        self.enabled()
    }

    fn guard(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// The writer started: the changes landed while no writer classified them are classified.
    pub fn started(&self) -> Result<Vec<u64>, RollError> {
        self.reconcile()
    }

    /// `RepoEvent::VerifiedCommitChanged`: the new landings are classified.
    pub fn verified_commit_changed(&self) -> Result<Vec<u64>, RollError> {
        self.reconcile()
    }

    /// Classifies every landing after the last classified one, each in its own transaction, and
    /// applies the person's marks set since. The sequence numbers classified now.
    pub fn reconcile(&self) -> Result<Vec<u64>, RollError> {
        if !self.enabled() {
            return Ok(Vec::new());
        }
        let _guard = self.guard();
        let rows = Rows::load(self.store.as_ref())?;
        let landings = self.seams.repo.landings()?;
        let now = (self.clock)();
        let Some(last) = rows.last_classified() else {
            // First start: the verified commit is where every lane is.
            let fleet = match landings.last() {
                Some(landing) => CommitAt {
                    commit: landing.commit.clone(),
                    seq: landing.seq,
                    at: now,
                },
                None => match self.seams.repo.master() {
                    Some(master) => CommitAt {
                        commit: master,
                        seq: 0,
                        at: now,
                    },
                    None => return Ok(Vec::new()),
                },
            };
            self.store.commit(&[put(FLEET_KEY, &fleet)])?;
            return Ok(Vec::new());
        };
        let mut canary = rows.canary.clone();
        let mut classified = Vec::new();
        for landing in landings.iter().filter(|landing| landing.seq > last) {
            let details = self.seams.repo.details(landing)?;
            let row = classify_landing(landing, &details, rows.marks.get(&landing.seq));
            let mut ops = vec![put(change_key(row.seq), &row)];
            // A held change is released by a newer change that is not live: the canary probes
            // again over the whole range.
            if matches!(row.kind, Kind::Marked | Kind::StopFirst)
                && canary
                    .as_ref()
                    .is_some_and(|canary| canary.state == CanaryState::Held && row.seq > canary.seq)
            {
                ops.push(HealOp::delete_roll(CANARY_KEY.to_string()));
                canary = None;
            }
            self.store.commit(&ops)?;
            classified.push(row.seq);
        }
        // Marks a person set after the change was classified.
        let mut ops = Vec::new();
        for row in &rows.changes {
            let Some(mark) = rows.marks.get(&row.seq) else {
                continue;
            };
            if mark.mark != row.mark {
                let updated = remarked(row, mark);
                ops.push(put(change_key(updated.seq), &updated));
            }
        }
        if !ops.is_empty() {
            self.store.commit(&ops)?;
        }
        self.ask_stop_first()?;
        Ok(classified)
    }

    /// Writes the ask of every stop-first change past the fleet commit that has none, once, and
    /// tells a person of it.
    fn ask_stop_first(&self) -> Result<(), RollError> {
        let rows = Rows::load(self.store.as_ref())?;
        let fleet = rows.fleet.as_ref().map_or(0, |fleet| fleet.seq);
        let now = (self.clock)();
        let mut hand_started = None;
        for change in rows.changes.iter().filter(|change| {
            change.kind == Kind::StopFirst
                && change.seq > fleet
                && !rows.stops.contains_key(&change.seq)
        }) {
            let hand_started = hand_started
                .get_or_insert_with(|| self.seams.hand_started.live(&self.project))
                .clone();
            let row = StopRow {
                seq: change.seq,
                commit: change.commit.clone(),
                reason: change.reason.clone(),
                state: StopState::Asked,
                asked_at: now,
                hand_started,
                restart: None,
                note: String::new(),
            };
            self.store.commit(&[put(stop_key(row.seq), &row)])?;
            self.seams.notices.ask(&self.project, &row);
        }
        Ok(())
    }

    /// The asks to stop every lane, in landing order.
    #[cfg(test)]
    pub fn stops(&self) -> Result<Vec<StopRow>, RollError> {
        Ok(Rows::load(self.store.as_ref())?
            .stops
            .into_values()
            .collect())
    }

    /// Woken each time a person agrees to a stop and at each lane job's end.
    pub fn wakes(&self) -> mpsc::UnboundedReceiver<()> {
        let (sender, receiver) = mpsc::unbounded();
        self.agreed
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(sender);
        receiver
    }

    pub(crate) fn wake(&self) {
        self.agreed
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .retain(|sender| sender.unbounded_send(()).is_ok());
    }

    /// A person agrees to the ask of change `seq`: from then on every lane stops at its job
    /// boundary. Refused unless `via` is a person at a window; an ask agreed to or applied
    /// already is answered as it is.
    #[cfg(test)]
    pub fn agree(&self, seq: u64, via: Agreement<'_>) -> Result<StopRow, RollError> {
        if !self.enabled() {
            return Err(RollError::SupervisionOff);
        }
        let by = via.person().map_err(|_| RollError::AgreeNeedsAWindow)?;
        let row = {
            let _guard = self.guard();
            let rows = Rows::load(self.store.as_ref())?;
            let Some(row) = rows.stops.get(&seq) else {
                return Err(RollError::NoStopAsked { seq });
            };
            if row.state != StopState::Asked {
                return Ok(row.clone());
            }
            let mut row = row.clone();
            row.state = StopState::Agreed {
                by,
                at: (self.clock)(),
            };
            self.store.commit(&[put(stop_key(seq), &row)])?;
            row
        };
        self.wake();
        Ok(row)
    }

    /// A person's `roll: apply`: row `applied_upto` moves to master, a held change is released,
    /// and every pending ask is agreed to as `via` when it is a person at a window.
    pub fn apply(&self, via: Agreement<'_>) -> Result<Applied, RollError> {
        if !self.enabled() {
            return Err(RollError::SupervisionOff);
        }
        let person = via.person();
        let master = self.seams.repo.master();
        if let Some(master) = &master {
            self.ensure_classified(master);
        }
        let applied = {
            let _guard = self.guard();
            let rows = Rows::load(self.store.as_ref())?;
            let now = (self.clock)();
            let mut ops = Vec::new();
            let upto = master
                .as_deref()
                .and_then(|master| rows.point_of(master))
                .map(|point| CommitAt {
                    commit: point.commit,
                    seq: point.seq,
                    at: now,
                });
            if let Some(upto) = &upto {
                ops.push(put(APPLIED_UPTO_KEY, upto));
            }
            let released = rows
                .canary
                .as_ref()
                .is_some_and(|canary| canary.state == CanaryState::Held);
            if released {
                ops.push(HealOp::delete_roll(CANARY_KEY.to_string()));
            }
            let mut agreed = Vec::new();
            let refused = match &person {
                Ok(by) => {
                    for row in rows
                        .stops
                        .values()
                        .filter(|row| row.state == StopState::Asked)
                    {
                        let mut row = row.clone();
                        row.state = StopState::Agreed {
                            by: by.clone(),
                            at: now,
                        };
                        ops.push(put(stop_key(row.seq), &row));
                        agreed.push(row.seq);
                    }
                    None
                }
                Err(reason) => rows
                    .stops
                    .values()
                    .any(|row| row.state == StopState::Asked)
                    .then(|| reason.clone()),
            };
            if !ops.is_empty() {
                self.store.commit(&ops)?;
            }
            Applied {
                upto,
                agreed,
                refused,
                released,
            }
        };
        if !applied.agreed.is_empty() {
            self.wake();
        }
        Ok(applied)
    }

    /// The agreed ask the rollout works on: the newest one.
    pub(crate) fn agreed_stop(&self) -> Result<Option<StopRow>, RollError> {
        Ok(Rows::load(self.store.as_ref())?
            .stops
            .into_values()
            .rfind(|row| matches!(row.state, StopState::Agreed { .. })))
    }

    /// An applied ask whose dispatcher is not restarted yet.
    pub(crate) fn pending_restart(&self) -> Result<Option<StopRow>, RollError> {
        Ok(Rows::load(self.store.as_ref())?
            .stops
            .into_values()
            .rfind(|row| {
                row.state == StopState::Applied
                    && row
                        .restart
                        .as_ref()
                        .is_some_and(|restart| !restart.restarted)
            }))
    }

    /// The rollout of `seq` asks the running dispatcher to stop, which it will restart with
    /// `restart`'s values.
    pub(crate) fn stopping(&self, seq: u64, restart: Restart) -> Result<(), RollError> {
        let _guard = self.guard();
        let rows = Rows::load(self.store.as_ref())?;
        let Some(row) = rows.stops.get(&seq) else {
            return Err(RollError::NoStopAsked { seq });
        };
        let mut row = row.clone();
        row.restart = Some(restart);
        Ok(self.store.commit(&[put(stop_key(seq), &row)])?)
    }

    /// Every lane is at rest (or none ran): the ask of `seq` and every older one still open are
    /// `Applied` with `note`, and the fleet commit moves to master, in one transaction.
    pub(crate) fn applied(&self, seq: u64, note: &str) -> Result<(), RollError> {
        let master = self.seams.repo.master();
        if let Some(master) = &master {
            self.ensure_classified(master);
        }
        let _guard = self.guard();
        let rows = Rows::load(self.store.as_ref())?;
        let now = (self.clock)();
        let mut ops = Vec::new();
        let fleet = master
            .as_deref()
            .and_then(|master| rows.point_of(master))
            .filter(|point| point.seq >= seq);
        let upto = fleet.as_ref().map_or(seq, |point| point.seq);
        for row in rows
            .stops
            .values()
            .filter(|row| row.seq <= upto && row.state != StopState::Applied)
        {
            let mut row = row.clone();
            row.state = StopState::Applied;
            if row.seq == seq {
                row.note = note.to_string();
            } else {
                // The rollout of a newer change applied it; only that one restarts.
                row.restart = None;
                row.note = format!("applied with change {seq}");
            }
            ops.push(put(stop_key(row.seq), &row));
        }
        if let Some(point) = fleet
            && rows
                .fleet
                .as_ref()
                .is_none_or(|fleet| fleet.seq < point.seq)
        {
            let fleet = CommitAt {
                commit: point.commit,
                seq: point.seq,
                at: now,
            };
            ops.push(put(FLEET_KEY, &fleet));
        }
        if ops.is_empty() {
            return Ok(());
        }
        Ok(self.store.commit(&ops)?)
    }

    /// Sets the note of the ask of `seq` to why its rollout waits, and tells a person once.
    pub(crate) fn waiting(&self, seq: u64, note: &str) -> Result<(), RollError> {
        let row = {
            let _guard = self.guard();
            let rows = Rows::load(self.store.as_ref())?;
            let Some(mut row) = rows.stops.get(&seq).cloned() else {
                return Ok(());
            };
            if row.note == note {
                return Ok(());
            }
            row.note = note.to_string();
            self.store.commit(&[put(stop_key(seq), &row)])?;
            row
        };
        self.seams.notices.waiting(&self.project, &row);
        Ok(())
    }

    /// The dispatcher of the rollout of `seq` started again.
    pub(crate) fn restarted(&self, seq: u64) -> Result<(), RollError> {
        let _guard = self.guard();
        let rows = Rows::load(self.store.as_ref())?;
        let Some(mut row) = rows.stops.get(&seq).cloned() else {
            return Ok(());
        };
        if let Some(restart) = &mut row.restart {
            restart.restarted = true;
        }
        Ok(self.store.commit(&[put(stop_key(seq), &row)])?)
    }

    /// After a rollout: each `rerun/<run id>` row whose run is still Failed is rerun on the
    /// commit its lane may take now, and its heal gets "rerun after rollout: <outcome>"; one whose
    /// run is no longer Failed (cancelled, restarted) is skipped. Each row is deleted once it is
    /// rerun or skipped, so a crash resumes where it stopped; a row whose rerun the engine refused,
    /// or whose lane may not take the fix yet, stays for the next rollout. The runs rerun.
    pub fn rerun_after_rollout(&self) -> Result<Vec<String>, RollError> {
        if !self.enabled() {
            return Ok(Vec::new());
        }
        let master = self.seams.repo.master();
        if let Some(master) = &master {
            self.ensure_classified(master);
        }
        let _guard = self.guard();
        let reruns = Rows::load(self.store.as_ref())?.reruns;
        let mut rerun = Vec::new();
        for row in reruns {
            let facts = self.seams.runs.facts(&self.project, &row.run);
            let failed = facts
                .as_ref()
                .is_some_and(|facts| facts.status == Some(bongos_workflow::RunStatus::Failed));
            if !failed {
                log::info!(
                    "supervision: {} is no longer failed; the rollout does not rerun it",
                    row.run
                );
                self.store
                    .commit(&[HealOp::delete_roll(rerun_key(&row.run))])?;
                continue;
            }
            let lane = facts.and_then(|facts| facts.lane);
            let decision = match (&master, &lane) {
                (None, _) => RerunCommit::Wait("the project's master commit cannot be read".into()),
                (Some(master), None) => RerunCommit::Use(master.clone()),
                (Some(master), Some(lane)) => self.rerun_commit_locked(lane, master),
            };
            let includes = |commit: &str| {
                Rows::load(self.store.as_ref())
                    .ok()
                    .and_then(|rows| includes_in(&rows, commit, &row.commit))
                    .unwrap_or(false)
            };
            let outcome = match decision {
                RerunCommit::Use(commit) if includes(&commit) => {
                    match self.seams.rerun.retry_fresh_at(
                        &self.project,
                        &row.run,
                        &row.key,
                        &commit,
                    ) {
                        Ok(()) => {
                            if let Some(lane) = &lane {
                                let at = LaneCommit {
                                    commit: commit.clone(),
                                    run: row.run.clone(),
                                    at: (self.clock)(),
                                };
                                self.store
                                    .commit(&[HealOp::put_roll(lane_key(lane), at.to_json())])?;
                            }
                            rerun.push(row.run.clone());
                            format!("rerun on {commit}")
                        }
                        Err(refusal) => {
                            // Kept: the next rollout tries it again.
                            self.seams.notices.rerun_note(
                                &self.project,
                                &row,
                                &format!(
                                    "rerun after rollout: refused: {}; tried again at the next \
                                     rollout",
                                    refusal.reason
                                ),
                            );
                            continue;
                        }
                    }
                }
                RerunCommit::Use(commit) => {
                    // The lane still may not take the fix: the row waits for the next rollout.
                    log::info!(
                        "supervision: {} waits: its lane may take only {commit}",
                        row.run
                    );
                    continue;
                }
                RerunCommit::Wait(why) => {
                    log::info!("supervision: {} waits: {why}", row.run);
                    continue;
                }
            };
            self.store
                .commit(&[HealOp::delete_roll(rerun_key(&row.run))])?;
            self.seams.notices.rerun_note(
                &self.project,
                &row,
                &format!("rerun after rollout: {outcome}"),
            );
        }
        Ok(rerun)
    }

    /// Classifies the verified commit `master` first when it is not classified yet.
    fn ensure_classified(&self, master: &str) {
        let known = Rows::load(self.store.as_ref())
            .map(|rows| rows.point_of(master).is_some())
            .unwrap_or(false);
        if !known && let Err(error) = self.reconcile() {
            log::error!(
                "supervision: classifying the changes of {}: {error}",
                self.project
            );
        }
    }

    fn input<'a>(
        &self,
        rows: &'a Rows,
        lane: Option<&'a str>,
        lane_commit: Option<Point>,
        master: &'a str,
        stop_first: &'a BTreeMap<u64, String>,
        may_be_canary: bool,
    ) -> Result<PickupInput<'a>, RollError> {
        let settings = (self.seams.settings)();
        let lanes = self
            .seams
            .lanes
            .lane_count()
            .map_err(|error| RollError::LanesUnreadable(Box::new(error)))?;
        Ok(PickupInput {
            lane,
            lane_commit,
            fleet_commit: rows.fleet.as_ref().map(Point::from),
            master,
            changes: &rows.changes,
            canary: rows.canary.as_ref(),
            stop_first,
            automatic: settings.automatic,
            applied_upto: rows.applied_upto.as_ref().map(|upto| upto.seq),
            lanes,
            may_be_canary,
        })
    }

    /// The commit the next job of `lane` reads its definitions at (`None`: the commit the lane
    /// table is read at), with `master` the verified commit.
    pub fn commit_for_job(&self, lane: Option<&str>, master: &str) -> JobCommit {
        if !self.enabled() {
            return JobCommit::Use(master.to_string());
        }
        self.ensure_classified(master);
        let _guard = self.guard();
        let rows = match Rows::load(self.store.as_ref()) {
            Ok(rows) => rows,
            Err(error) => {
                return JobCommit::Wait(format!("the roll's rows cannot be read: {error}"));
            }
        };
        let stop_first = agreed_stop_first(&rows.stops);
        let Some(lane) = lane else {
            let table = self
                .seams
                .lanes
                .table_commit()
                .and_then(|commit| rows.point_of(&commit));
            let decision = match self.input(&rows, None, table, master, &stop_first, false) {
                Ok(input) => pickup::decide(&input),
                Err(reason) => return JobCommit::Wait(reason.to_string()),
            };
            return match decision.answer {
                Answer::Use(commit) => JobCommit::Use(commit),
                Answer::Wait(reason) | Answer::StopFirst(reason) => JobCommit::Wait(reason),
            };
        };
        let lane_commit = rows
            .lanes
            .get(lane)
            .and_then(|row| rows.point_of(&row.commit));
        let free = !self.seams.lanes.has_job(lane);
        let decision = match self.input(&rows, Some(lane), lane_commit, master, &stop_first, free) {
            Ok(input) => pickup::decide(&input),
            Err(reason) => return JobCommit::Wait(reason.to_string()),
        };
        let commit = match decision.answer {
            Answer::Use(commit) => commit,
            Answer::Wait(reason) => return JobCommit::Wait(reason),
            Answer::StopFirst(reason) => return JobCommit::StopFirst(reason),
        };
        if free {
            let mut ops = Vec::new();
            if rows.lanes.get(lane).is_none_or(|row| row.commit != commit) {
                let row = LaneCommit {
                    commit: commit.clone(),
                    run: String::new(),
                    at: (self.clock)(),
                };
                ops.push(HealOp::put_roll(lane_key(lane), row.to_json()));
            }
            if let Some(canary) = &decision.canary {
                ops.push(put(CANARY_KEY, canary));
            }
            if !ops.is_empty()
                && let Err(error) = self.store.commit(&ops)
            {
                return JobCommit::Wait(format!("the roll's rows cannot be written: {error}"));
            }
        }
        JobCommit::Use(commit)
    }

    /// A job of `lane` starts as run `run` on `commit`: row `lane/<lane id>` names it.
    pub fn job_started(&self, lane: &str, run: &str, commit: &str) {
        if !self.enabled() {
            return;
        }
        let row = LaneCommit {
            commit: commit.to_string(),
            run: run.to_string(),
            at: (self.clock)(),
        };
        let _guard = self.guard();
        if let Err(error) = self
            .store
            .commit(&[HealOp::put_roll(lane_key(lane), row.to_json())])
        {
            log::error!("supervision: recording the commit of lane {lane}: {error}");
        }
    }

    /// A job of `lane` (run `run` of `workflow`, on `commit`) ended. For the canary lane on the
    /// canary's commit or later: a `Succeeded` end with no verification counts as a pass, and a
    /// failure of class Definition holds the change and alerts the healer.
    pub fn job_ended(
        &self,
        lane: &str,
        run: &str,
        workflow: &str,
        commit: Option<&str>,
        outcome: JobOutcome,
    ) -> Result<(), RollError> {
        if !self.enabled() || outcome == JobOutcome::Other {
            return Ok(());
        }
        let _guard = self.guard();
        let rows = Rows::load(self.store.as_ref())?;
        let Some(canary) = self.canary_of(&rows, lane, commit) else {
            return Ok(());
        };
        match outcome {
            JobOutcome::Succeeded => {
                if self.seams.verification.ran(&self.project, run) {
                    // Only verification's `Passed` counts.
                    return Ok(());
                }
                self.count_pass(&rows, canary, PASSED_VERIFICATION_OFF)
            }
            JobOutcome::Failed => self.hold(canary, lane, run, workflow),
            JobOutcome::Other => Ok(()),
        }
    }

    /// The canary's job `run` failed: with class Definition the change is held and the healer
    /// alerted, keyed `canary:<workflow>:<failure key>`.
    fn hold(
        &self,
        canary: CanaryRow,
        lane: &str,
        run: &str,
        workflow: &str,
    ) -> Result<(), RollError> {
        let facts = self.seams.runs.facts(&self.project, run);
        let Some(facts) =
            facts.filter(|facts| facts.failure_class == Some(FailureClass::Definition))
        else {
            return Ok(());
        };
        let failure = facts.failure_key.unwrap_or_default();
        let workflow = if facts.workflow.is_empty() {
            workflow.to_string()
        } else {
            facts.workflow
        };
        let mut held = canary;
        held.state = CanaryState::Held;
        held.note = format!("held: {run} failed on the change's definitions");
        self.store.commit(&[put(CANARY_KEY, &held)])?;
        let key = format!("canary:{workflow}:{failure}");
        let text = format!(
            "canary lane {lane} failed on change {} ({}); the other lanes stay on the last \
             passed commit",
            held.seq, held.commit
        );
        self.seams.alerts.healer(&self.project, run, &key, &text);
        Ok(())
    }

    /// Run `run` changed to Failed. A lane's failed job keeps its lane (halted) and its task, so
    /// its job end comes later or never; the application calls this from its run observer. The
    /// job's commit is the one its lane's row names for it.
    pub fn run_failed(&self, run: &str) -> Result<(), RollError> {
        if !self.enabled() {
            return Ok(());
        }
        let Some(facts) = self.seams.runs.facts(&self.project, run) else {
            return Ok(());
        };
        let Some(lane) = facts.lane.clone() else {
            return Ok(());
        };
        let _guard = self.guard();
        let rows = Rows::load(self.store.as_ref())?;
        let commit = rows
            .lanes
            .get(&lane)
            .filter(|row| row.run == run)
            .map(|row| row.commit.clone());
        match self.canary_of(&rows, &lane, commit.as_deref()) {
            Some(canary) => self.hold(canary, &lane, run, &facts.workflow),
            None => Ok(()),
        }
    }

    /// Verification passed for run `run` of `lane` on `commit`.
    pub fn verification_passed(&self, lane: &str, commit: Option<&str>) -> Result<(), RollError> {
        if !self.enabled() {
            return Ok(());
        }
        let _guard = self.guard();
        let rows = Rows::load(self.store.as_ref())?;
        match self.canary_of(&rows, lane, commit) {
            Some(canary) => self.count_pass(&rows, canary, PASSED_VERIFIED),
            None => Ok(()),
        }
    }

    /// The probing canary when `lane` is it and `commit` is at or after its change.
    fn canary_of(&self, rows: &Rows, lane: &str, commit: Option<&str>) -> Option<CanaryRow> {
        let canary = rows.canary.as_ref()?;
        if canary.state != CanaryState::Probing || canary.lane != lane {
            return None;
        }
        let at = rows.point_of(commit?)?;
        (at.seq >= canary.seq).then(|| canary.clone())
    }

    fn count_pass(&self, rows: &Rows, mut canary: CanaryRow, note: &str) -> Result<(), RollError> {
        canary.passes += 1;
        canary.note = note.to_string();
        let needed = (self.seams.settings)().canary_jobs.max(1);
        let mut ops = Vec::new();
        if canary.passes >= needed {
            canary.state = CanaryState::Passed;
            if rows
                .fleet
                .as_ref()
                .is_none_or(|fleet| fleet.seq < canary.seq)
            {
                let fleet = CommitAt {
                    commit: canary.commit.clone(),
                    seq: canary.seq,
                    at: (self.clock)(),
                };
                ops.push(put(FLEET_KEY, &fleet));
            }
        }
        ops.push(put(CANARY_KEY, &canary));
        Ok(self.store.commit(&ops)?)
    }

    /// The commit the routing table at `path` (relative to the definitions folder) is read at:
    /// from the fleet commit, past the changes to it that are live or whose canary passed.
    pub fn routing_commit(&self, path: &str) -> Option<String> {
        let master = self.seams.repo.master();
        if !self.enabled() {
            return master;
        }
        if let Some(master) = &master {
            self.ensure_classified(master);
        }
        let _guard = self.guard();
        let rows = match Rows::load(self.store.as_ref()) {
            Ok(rows) => rows,
            Err(error) => {
                log::error!("supervision: the roll's rows cannot be read: {error}");
                return master;
            }
        };
        let Some(fleet) = rows.fleet.as_ref().map(Point::from) else {
            return master;
        };
        Some(pickup::routing_commit(
            path,
            &fleet,
            Some(&fleet),
            &rows.changes,
            rows.canary.as_ref(),
            None,
        ))
    }

    /// A person's `roll: mark safe` on the landed change `seq`: when `author`, the author the
    /// project repository recorded for it, is `person` and no lane has taken the change, the
    /// person's mark row is written and the classifier applies it. What to say.
    pub fn mark_safe(
        &self,
        seq: u64,
        person: &str,
        reason: &str,
        author: Option<&RecordedAuthor>,
    ) -> Result<String, RollError> {
        if !self.enabled() {
            return Err(RollError::SupervisionOff);
        }
        {
            let _guard = self.guard();
            let rows = Rows::load(self.store.as_ref())?;
            let change = rows
                .changes
                .iter()
                .find(|change| change.seq == seq)
                .ok_or(RollError::NotClassified { seq })?;
            let taken_by: Vec<String> = rows
                .lanes
                .iter()
                .filter(|(_, lane)| {
                    rows.point_of(&lane.commit)
                        .is_some_and(|point| point.seq >= seq)
                })
                .map(|(lane, _)| lane.clone())
                .collect();
            let mark = decide_landed_mark(
                change,
                rows.marks.get(&seq),
                &taken_by,
                author,
                person,
                reason,
                (self.clock)(),
            )?;
            self.store.commit(&[put(mark_key(seq), &mark)])?;
        }
        self.reconcile()?;
        Ok(format!("Change {seq} is marked safe by {person}"))
    }

    /// The rows of the classified changes, in landing order.
    pub fn changes(&self) -> Result<Vec<ChangeRow>, RollError> {
        Ok(Rows::load(self.store.as_ref())?.changes)
    }

    #[cfg(test)]
    pub fn canary(&self) -> Result<Option<CanaryRow>, RollError> {
        Ok(Rows::load(self.store.as_ref())?.canary)
    }

    #[cfg(test)]
    pub fn fleet(&self) -> Result<Option<CommitAt>, RollError> {
        Ok(Rows::load(self.store.as_ref())?.fleet)
    }
}

impl HealRoll for RollCoordinator {
    /// The same walk as a job's, with the lane allowed to be the canary; the heal records the
    /// lane's new commit itself. A hand-started run takes master.
    fn commit_for_rerun(&self, _project: &str, lane: Option<&str>) -> RerunCommit {
        let Some(master) = self.seams.repo.master() else {
            return RerunCommit::Wait("the project's master commit cannot be read".into());
        };
        let Some(lane) = lane else {
            return RerunCommit::Use(master);
        };
        if !self.enabled() {
            return RerunCommit::Use(master);
        }
        self.ensure_classified(&master);
        let _guard = self.guard();
        self.rerun_commit_locked(lane, &master)
    }

    fn includes(&self, _project: &str, commit: &str, landed: &str) -> bool {
        if let Some(includes) = Rows::load(self.store.as_ref())
            .ok()
            .and_then(|rows| includes_in(&rows, commit, landed))
        {
            return includes;
        }
        if let Err(error) = self.reconcile() {
            log::error!(
                "supervision: classifying the changes of {}: {error}",
                self.project
            );
        }
        Rows::load(self.store.as_ref())
            .ok()
            .and_then(|rows| includes_in(&rows, commit, landed))
            .unwrap_or(false)
    }
}

/// Whether `commit` is `landed` or comes after it, when `rows` know both.
fn includes_in(rows: &Rows, commit: &str, landed: &str) -> Option<bool> {
    if commit == landed {
        return Some(true);
    }
    rows.point_of(commit)
        .zip(rows.point_of(landed))
        .map(|(commit, landed)| commit.seq >= landed.seq)
}

impl RollCoordinator {
    /// [`HealRoll::commit_for_rerun`] of `lane` with `master` classified, under the guard.
    fn rerun_commit_locked(&self, lane: &str, master: &str) -> RerunCommit {
        let rows = match Rows::load(self.store.as_ref()) {
            Ok(rows) => rows,
            Err(error) => {
                return RerunCommit::Wait(format!("the roll's rows cannot be read: {error}"));
            }
        };
        let lane_commit = rows
            .lanes
            .get(lane)
            .and_then(|row| rows.point_of(&row.commit));
        let stop_first = agreed_stop_first(&rows.stops);
        let decision = match self.input(&rows, Some(lane), lane_commit, master, &stop_first, true) {
            Ok(input) => pickup::decide(&input),
            Err(reason) => return RerunCommit::Wait(reason.to_string()),
        };
        match decision.answer {
            Answer::Use(commit) => {
                if let Some(canary) = &decision.canary
                    && let Err(error) = self.store.commit(&[put(CANARY_KEY, canary)])
                {
                    return RerunCommit::Wait(format!(
                        "the roll's rows cannot be written: {error}"
                    ));
                }
                RerunCommit::Use(commit)
            }
            Answer::Wait(reason) | Answer::StopFirst(reason) => RerunCommit::Wait(reason),
        }
    }
}

/// The mark of a landing's commit: its `Bongos-Compatibility` trailer.
fn trailer_mark(trailers: &[(String, String)]) -> (Mark, String) {
    let Some((_, value)) = trailers
        .iter()
        .rev()
        .find(|(key, _)| key.eq_ignore_ascii_case(COMPATIBILITY_TRAILER))
    else {
        return (Mark::None, String::new());
    };
    let (word, reason) = value.split_once(';').unwrap_or((value.as_str(), ""));
    let mark = match word.trim() {
        "safe" => Mark::Safe,
        "unsafe" => Mark::NeedsEveryLaneStopped,
        _ => Mark::None,
    };
    (mark, reason.trim().to_string())
}

fn trailer<'a>(trailers: &'a [(String, String)], key: &str) -> Option<&'a str> {
    trailers
        .iter()
        .rev()
        .find(|(name, _)| name.eq_ignore_ascii_case(key))
        .map(|(_, value)| value.as_str())
}

fn declaration(tree: &FileSet) -> Declaration {
    tree.get(DECLARATION_FILE)
        .and_then(|text| Declaration::parse(text).ok())
        .unwrap_or_default()
}

/// Why a change has its kind.
fn reason_of(kind: &ChangeKind, mark: Mark, mark_reason: &str) -> String {
    let with = |text: &str| {
        if mark_reason.is_empty() {
            text.to_string()
        } else {
            format!("{text}: {mark_reason}")
        }
    };
    match kind.kind {
        Kind::Outside => "outside the roll".to_string(),
        Kind::Live => "every file is live or outside the roll".to_string(),
        Kind::Marked => with("marked safe"),
        Kind::StopFirst => {
            if let Some(never_safe) = &kind.never_safe {
                format!("never safe: {never_safe}")
            } else if mark == Mark::NeedsEveryLaneStopped {
                with("marked as needing every lane stopped")
            } else {
                kind.per_file
                    .iter()
                    .find(|file| file.class == PathClass::StopFirst)
                    .map(|file| format!("{}: {}", file.path, file.reason))
                    .unwrap_or_else(|| "stop-first".to_string())
            }
        }
    }
}

/// The row of `landing`: classified with the declarations before and after it (the stronger
/// kind wins, so a change cannot unshare a path and pass as live), with the person's mark when
/// one is set, else its commit's.
pub(crate) fn classify_landing(
    landing: &Landing,
    details: &LandingDetails,
    person: Option<&MarkRow>,
) -> ChangeRow {
    let trailers = parse_trailers(&details.message);
    let (trailer_mark, trailer_reason) = trailer_mark(&trailers);
    let (mark, mark_reason, set_by) = match person {
        Some(row) => (row.mark, row.reason.clone(), row.by.clone()),
        None => (
            trailer_mark,
            trailer_reason,
            SetBy {
                kind: trailer(&trailers, "Bongos-Author-Kind")
                    .unwrap_or_default()
                    .to_string(),
                name: trailer(&trailers, "Bongos-Author")
                    .unwrap_or_default()
                    .to_string(),
            },
        ),
    };
    let kind = [declaration(&details.before), declaration(&details.after)]
        .iter()
        .map(|declared| {
            compat::classify(
                &details.files,
                &details.before,
                &details.after,
                declared,
                mark,
            )
        })
        .max_by_key(|kind| kind.kind)
        .unwrap_or_else(|| ChangeKind {
            kind: Kind::Outside,
            never_safe: None,
            per_file: Vec::new(),
        });
    ChangeRow {
        seq: landing.seq,
        commit: landing.commit.clone(),
        change_id: landing.change_id.clone(),
        subject: landing.subject.clone(),
        kind: kind.kind,
        mark,
        reason: reason_of(&kind, mark, &mark_reason),
        set_by,
        landed_at: details.landed_at,
        files: kind.per_file,
    }
}

/// `row` with the person's mark `mark` applied.
fn remarked(row: &ChangeRow, mark: &MarkRow) -> ChangeRow {
    let (kind, never_safe) = kind_of(&row.files, mark.mark);
    let change = ChangeKind {
        kind,
        never_safe,
        per_file: row.files.clone(),
    };
    ChangeRow {
        kind,
        mark: mark.mark,
        reason: reason_of(&change, mark.mark, &mark.reason),
        set_by: mark.by.clone(),
        ..row.clone()
    }
}

/// The lanes' definition policy over the roll coordinator.
pub struct RollPolicy(pub(crate) Arc<RollCoordinator>);

impl JobDefinitionPolicy for RollPolicy {
    fn commit_for_job(&self, lane: Option<&LaneId>, master: &str) -> JobCommit {
        let lane = lane.map(ToString::to_string);
        self.0.commit_for_job(lane.as_deref(), master)
    }
}

/// The job hook that records each job's commit and tells the canary of its end.
pub struct RollJobHook(pub(crate) Arc<RollCoordinator>);

impl JobHook for RollJobHook {
    fn before_job(
        &self,
        lane: &LaneId,
        job: &JobRecord,
        hcx: JobHookCx,
        _cx: &mut App,
    ) -> Task<BeforeJob> {
        if hcx.project() == self.0.project()
            && let Some(commit) = &job.definition_commit
        {
            self.0.job_started(&lane.to_string(), &job.run_id, commit);
        }
        Task::ready(BeforeJob::Go)
    }

    fn after_job(&self, lane: &LaneId, job: &JobRecord, end: &JobEnd, _cx: &mut App) -> Task<()> {
        let outcome = match end {
            JobEnd::Lifecycle(Lifecycle::Ended(EndState::Succeeded)) => JobOutcome::Succeeded,
            JobEnd::Lifecycle(Lifecycle::Ended(EndState::Failed) | Lifecycle::Halted) => {
                JobOutcome::Failed
            }
            _ => JobOutcome::Other,
        };
        if let Err(error) = self.0.job_ended(
            &lane.to_string(),
            &job.run_id,
            &job.workflow,
            job.definition_commit.as_deref(),
            outcome,
        ) {
            log::error!("supervision: the canary's count of {}: {error}", job.run_id);
        }
        // The lane may be at rest now: the rollout looks again.
        self.0.wake();
        Task::ready(())
    }
}

/// The routing table's commit through the roll coordinator; another project's is its verified
/// commit.
pub struct RollRouting {
    pub(crate) coordinator: Arc<RollCoordinator>,
    /// The routing table's path, relative to the definitions folder.
    pub table: Rc<dyn Fn(&App) -> String>,
}

impl RoutingSource for RollRouting {
    fn commit_for(&self, repo: &ProjectRepo, cx: &App) -> Option<String> {
        if repo.location().id == self.coordinator.project() {
            return self.coordinator.routing_commit(&(self.table)(cx));
        }
        repo.verified_commit().ok().flatten().map(|commit| commit.0)
    }
}

/// The routing table's path from `unattended_runs.routing.table`.
pub(crate) fn routing_table_path(cx: &App) -> String {
    use settings::Settings as _;
    bongos_unattended::UnattendedRunsSettings::try_get(cx)
        .map(|settings| settings.routing.table.clone())
        .unwrap_or_else(|| "routing/routing.toml".to_string())
}

/// The lanes' definition policy of one project: its roll coordinator in `hub` at each answer, or
/// master while it has none (supervision off, or the writer not started here yet).
pub(crate) struct HubRollPolicy {
    pub hub: Arc<RollHub>,
    pub project: String,
}

impl JobDefinitionPolicy for HubRollPolicy {
    fn commit_for_job(&self, lane: Option<&LaneId>, master: &str) -> JobCommit {
        match self.hub.roll(&self.project) {
            Some(roll) => RollPolicy(roll).commit_for_job(lane, master),
            None => JobCommit::Use(master.to_string()),
        }
    }
}

/// The routing table's commit through the roll coordinator in `hub` of the repository's project;
/// a project with none reads its verified commit.
pub(crate) struct HubRollRouting {
    pub hub: Arc<RollHub>,
    pub table: Rc<dyn Fn(&App) -> String>,
}

impl RoutingSource for HubRollRouting {
    fn commit_for(&self, repo: &ProjectRepo, cx: &App) -> Option<String> {
        match self.hub.roll(&repo.location().id) {
            Some(coordinator) => RollRouting {
                coordinator,
                table: self.table.clone(),
            }
            .commit_for(repo, cx),
            None => repo.verified_commit().ok().flatten().map(|commit| commit.0),
        }
    }
}

/// The job hook of every project's roll coordinator in `hub`: a job's end goes to the coordinator
/// its start went to.
pub(crate) struct HubRollJobHook {
    pub hub: Arc<RollHub>,
    /// The roll coordinator each started job's run was told to, by run id.
    started: Mutex<BTreeMap<String, Arc<RollCoordinator>>>,
}

impl HubRollJobHook {
    pub fn new(hub: Arc<RollHub>) -> Self {
        Self {
            hub,
            started: Mutex::new(BTreeMap::new()),
        }
    }
}

impl JobHook for HubRollJobHook {
    fn before_job(
        &self,
        lane: &LaneId,
        job: &JobRecord,
        hcx: JobHookCx,
        cx: &mut App,
    ) -> Task<BeforeJob> {
        let Some(roll) = self.hub.roll(hcx.project()) else {
            return Task::ready(BeforeJob::Go);
        };
        self.started
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(job.run_id.clone(), roll.clone());
        RollJobHook(roll).before_job(lane, job, hcx, cx)
    }

    fn after_job(&self, lane: &LaneId, job: &JobRecord, end: &JobEnd, cx: &mut App) -> Task<()> {
        let roll = self
            .started
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&job.run_id);
        match roll {
            Some(roll) => RollJobHook(roll).after_job(lane, job, end, cx),
            None => Task::ready(()),
        }
    }
}

/// Installs once per process what every project's roll coordinator in `hub` answers through: the
/// lanes' definition policy of each project's lanes, the routing table's source, the canary's
/// verification events, job hook and failed runs. Call before any lanes are made.
pub(crate) fn install_roll_seams(hub: &Arc<RollHub>, cx: &mut App) {
    struct Installed;
    impl Global for Installed {}
    if cx.has_global::<Installed>() {
        return;
    }
    cx.set_global(Installed);
    let policies = hub.clone();
    JobDefinitionPolicies::set_factory(
        Rc::new(move |project: &str| {
            Rc::new(HubRollPolicy {
                hub: policies.clone(),
                project: project.to_string(),
            }) as Rc<dyn JobDefinitionPolicy>
        }),
        cx,
    );
    RoutingSources::set(
        Rc::new(HubRollRouting {
            hub: hub.clone(),
            table: Rc::new(routing_table_path),
        }),
        cx,
    );
    let verified = hub.clone();
    VerificationEvents::subscribe(
        Rc::new(move |event: &VerificationEvent, cx: &mut App| {
            let VerificationEvent::Passed {
                run,
                lane: Some(lane),
                definition_commit,
            } = event
            else {
                return;
            };
            let Some(roll) = roll_of_run(&verified, run, cx) else {
                return;
            };
            if let Err(error) = roll.verification_passed(lane, definition_commit.as_deref()) {
                log::error!("supervision: the canary's count of {run}: {error}");
            }
        }),
        cx,
    );
    JobHooks::register(Arc::new(HubRollJobHook::new(hub.clone())), cx);
    let failed = hub.clone();
    WorkflowEngine::observe(cx, move |event, cx| {
        let WorkflowEvent::Changed { run, state, .. } = event;
        if *state != RunStatus::Failed {
            return;
        }
        let (run, hub) = (run.clone(), failed.clone());
        // After the engine's publish, like the other observers of run ends.
        cx.defer(move |cx| {
            if let Some(roll) = roll_of_run(&hub, &run, cx)
                && let Err(error) = roll.run_failed(&run)
            {
                log::error!("supervision: the canary's failure of {run}: {error}");
            }
        });
    });
}

/// The roll coordinator in `hub` of the project of run `run`.
fn roll_of_run(hub: &RollHub, run: &str, cx: &App) -> Option<Arc<RollCoordinator>> {
    let project = cx.try_global::<WorkflowEngine>()?.run_project_id(run)?;
    hub.roll(&project)
}

/// Installs the roll coordinator of its project: it answers the project's lanes, routing table,
/// canary events and `roll:` commands through the process's hub ([`install_roll_seams`]), it
/// classifies what landed while no writer did, and classifies again on every new verified commit
/// of `events`, until another coordinator replaces it or the writer moves away.
pub(crate) fn install_roll(
    coordinator: Arc<RollCoordinator>,
    events: Option<mpsc::UnboundedReceiver<RepoEvent>>,
    cx: &mut App,
) {
    let hub = RollHub::global(cx);
    install_roll_seams(&hub, cx);
    hub.attach(coordinator.clone());
    let started = coordinator.clone();
    cx.background_spawn(async move {
        if let Err(error) = started.started() {
            log::error!(
                "supervision: classifying the changes of {}: {error}",
                started.project()
            );
        }
    })
    .detach();
    if let Some(mut events) = events {
        cx.background_spawn(async move {
            while let Some(event) = events.next().await {
                let installed = hub
                    .roll(coordinator.project())
                    .is_some_and(|roll| Arc::ptr_eq(&roll, &coordinator));
                if !installed {
                    break;
                }
                if matches!(event, RepoEvent::VerifiedCommitChanged { .. })
                    && let Err(error) = coordinator.verified_commit_changed()
                {
                    log::error!(
                        "supervision: classifying the changes of {}: {error}",
                        coordinator.project()
                    );
                }
            }
        })
        .detach();
    }
}

/// The lanes of a project as its state writer records them.
pub(crate) struct WriterLanes(pub Arc<StateWriter>);

impl RollLanes for WriterLanes {
    fn lane_count(&self) -> Result<usize, RollError> {
        self.0
            .read(bongos_lanes::read_state)
            .map(|state| state.lanes.len())
            .map_err(RollError::LaneCount)
    }

    fn table_commit(&self) -> Option<String> {
        self.0
            .transact(bongos_lanes::dispatcher_record)
            .ok()
            .flatten()
            .and_then(|record| record.table_commit)
    }

    fn has_job(&self, lane: &str) -> bool {
        let Some(id) = LaneId::parse(lane) else {
            return false;
        };
        self.0
            .read(bongos_lanes::read_state)
            .ok()
            .and_then(|state| state.lanes.get(&id).map(|record| record.job.is_some()))
            .unwrap_or(false)
    }
}

/// Master of a project repository, read with git.
pub(crate) struct ProjectRepoRoll(pub ProjectRepo);

impl ProjectRepoRoll {
    fn git(&self, args: &[&str]) -> Result<String, RollError> {
        let repository = &self.0.location().repository;
        bongos_git::run_blocking(self.0.git().run(repository, args)).map_err(RollError::Git)
    }

    /// The definitions-relative contents of `paths` and every workflow definition at `rev`.
    fn tree(&self, rev: &str, paths: &[String]) -> FileSet {
        let mut tree = FileSet::default();
        let folder = format!("{DEFINITIONS_DIR}/{WORKFLOWS_DIR}");
        let definitions: Vec<String> = self
            .git(&["ls-tree", "-r", "--name-only", rev, &folder])
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.strip_prefix(&format!("{DEFINITIONS_DIR}/")))
            .filter(|path| path.split('/').count() == 3 && path.ends_with(WORKFLOW_FILE))
            .map(str::to_string)
            .collect();
        for path in paths
            .iter()
            .chain(&definitions)
            .map(String::as_str)
            .chain([DECLARATION_FILE])
        {
            let object = format!("{rev}:{DEFINITIONS_DIR}/{path}");
            if let Ok(text) = self.git(&["show", &object]) {
                tree.insert(path, text);
            }
        }
        tree
    }
}

impl RollRepo for ProjectRepoRoll {
    fn master(&self) -> Option<String> {
        self.0
            .verified_commit()
            .ok()
            .flatten()
            .map(|commit| commit.0)
    }

    fn landings(&self) -> Result<Vec<Landing>, RollError> {
        let history = self.0.history().map_err(RollError::History)?;
        Ok(history
            .into_iter()
            .rev()
            .enumerate()
            .map(|(index, row)| {
                let (change_id, subject) = match row.kind {
                    HistoryKind::Landing { change_id, subject } => (change_id, subject),
                    HistoryKind::SplitResolution { outside } => (
                        String::new(),
                        format!("resolution of a split master (outside commit {outside})"),
                    ),
                };
                Landing {
                    seq: index as u64 + 1,
                    commit: row.commit,
                    change_id,
                    subject,
                }
            })
            .collect())
    }

    fn details(&self, landing: &Landing) -> Result<LandingDetails, RollError> {
        let commit = landing.commit.as_str();
        let log = self.git(&["log", "-1", "--format=%ct%n%B", commit])?;
        let (time, message) = log.split_once('\n').unwrap_or((log.as_str(), ""));
        let landed_at = time.trim().parse::<Timestamp>().unwrap_or(0) * 1000;
        let parent = format!("{commit}^");
        let names = self
            .git(&["diff", "--name-only", "--no-renames", &parent, commit])
            .or_else(|_| self.git(&["show", "--pretty=format:", "--name-only", commit]))?;
        let prefix = format!("{DEFINITIONS_DIR}/");
        let files: Vec<String> = names
            .lines()
            .filter_map(|line| line.trim().strip_prefix(&prefix))
            .map(str::to_string)
            .collect();
        Ok(LandingDetails {
            message: message.to_string(),
            before: self.tree(&parent, &files),
            after: self.tree(commit, &files),
            files,
            landed_at,
        })
    }
}
