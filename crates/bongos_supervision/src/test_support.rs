//! Plain rows for tests of the supervision sections, here and in `bongos_supervision_ui`, and the
//! shared fakes of the two ports, [`FakeProject`] and [`FakeEngine`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bongos_hosted_model::healing::{Filed, StopFacts, StopFired};
use bongos_lanes::DispatcherRecord;
use bongos_project_repo::StateWriter;
use bongos_project_repo_model::ChangeMeta;
use bongos_supervision_model::alert::{ALERT_SCHEMA, AlertLine};
use bongos_supervision_model::bounds::{AppHeal, EffectiveHeal, ProjectHeal, effective};
use bongos_supervision_model::brief::BriefInput;
use bongos_supervision_model::heal::{ActiveHeal, Trigger};
use bongos_supervision_model::heal_run::TestsReport;
use bongos_supervision_model::roll::{RerunRow, StopRow};
use bongos_supervision_model::router::{AlertRow, AlertState, RoutedTo};
use bongos_supervision_model::snapshot::Timestamp;
use bongos_supervision_model::watchers::{Severity, Target, To};
use bongos_unattended_model::ledger::JobRow;
use bongos_unattended_model::routing::RoutingTable;
use bongos_work_model::Author;
use bongos_workflow::StartRequest;
use bongos_workflow_model::StopOptions;
use bongos_workflow_model::record::{UnattendedChoice, UnattendedSource};
use gpui::App;

use crate::core::heal_error::HealError;
use crate::core::ports::{
    ChangeNow, CheckContext, CheckTrees, EnginePort, HealChange, HealFailure, HealRunRecord,
    HealerCopy, Landing, LandingDetails, ProjectPort, RepairClaim, SharedHealBudget,
};
use crate::core::project_reads;
use crate::core::rerun::{RerunCommit, RetryRefusal};
use crate::core::roll_error::RollError;
use crate::core::run_facts::RunFacts;
use crate::router::router_seams::FixQueueFiler;
use crate::sections::{LaneCounts, SectionsInput};
use crate::supervision_rows::SupervisionRows;
use crate::watch::host_port::HostError;

/// The injected clock's now.
pub const T0: Timestamp = 1_800_000_000_000;

/// The alert row `seq` of `watcher`, shown to the person.
pub fn alert(seq: u64, watcher: &str, text: &str, state: AlertState) -> (String, AlertRow) {
    (
        format!("supervision/alert/{seq}"),
        AlertRow {
            line: AlertLine {
                schema: ALERT_SCHEMA.into(),
                seq,
                at: T0 + seq as i64 * 1000,
                watcher: watcher.into(),
                kind: Severity::Alert,
                key: format!("{watcher}:{seq}"),
                target: Target::Project,
                severity: Severity::Alert,
                to: To::Person,
                text: text.into(),
                late: false,
                again: false,
                notified: false,
            },
            state,
            routed_to: RoutedTo::Shown,
            at: T0 + seq as i64 * 1000,
        },
    )
}

/// A heal of `workflow` running for an hour and a half.
pub fn active(workflow: &str) -> ActiveHeal {
    ActiveHeal {
        heal_id: format!("heal-{workflow}"),
        workflow: workflow.into(),
        run: "run-1".into(),
        job: "job-1".into(),
        key: "boom".into(),
        trigger: Trigger::Failure,
        started_at: T0 - 90 * 60_000,
        muted: 0,
        heal_number: 1,
        of: 3,
        class: None,
        edit_by: None,
        cause: Some("a bad prompt".into()),
        landing: None,
        rerun: None,
        recurring: false,
        overrun_line: None,
    }
}

/// The sections' input of `rows` at [`T0`], healing on, with some lanes.
pub fn input(rows: SupervisionRows) -> SectionsInput {
    SectionsInput {
        rows,
        lanes: LaneCounts {
            running: 2,
            waiting_on_environment: 1,
            waiting_on_you: 1,
            stopped: 0,
        },
        healing_on: true,
        now: T0,
        ..SectionsInput::default()
    }
}

/// The clock the coordinators take, as `Arc<dyn Clock>`; tests pass a
/// [`bongos_core::time::FakeClock`].
pub use bongos_core::time::Clock;

/// Makes the error a fake answers a refused method with.
type Refusal<E> = Box<dyn Fn() -> E + Send + Sync>;

/// The calls a fake took, in order, as `method(arg, ..)`.
#[derive(Default)]
struct CallLog(Mutex<Vec<String>>);

impl CallLog {
    fn push(&self, method: &str, args: &[&str]) {
        lock(&self.0).push(format!("{method}({})", args.join(", ")));
    }

    fn all(&self) -> Vec<String> {
        lock(&self.0).clone()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The refusals set on a fake, by method name.
struct Refusals<E>(Mutex<BTreeMap<&'static str, Refusal<E>>>);

impl<E> Default for Refusals<E> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}

impl<E> Refusals<E> {
    fn set(&self, method: &'static str, error: impl Fn() -> E + Send + Sync + 'static) {
        lock(&self.0).insert(method, Box::new(error));
    }

    /// The error `method` is refused with, when one is set.
    fn check(&self, method: &str) -> Result<(), E> {
        match lock(&self.0).get(method) {
            Some(error) => Err(error()),
            None => Ok(()),
        }
    }
}

/// What a [`FakeProject`] answers; a test sets the tables it needs. Tables keyed by a run, heal,
/// change, workflow or path id answer for every project.
#[derive(Default)]
#[cfg_attr(not(test), allow(dead_code, reason = "used by the crate's tests"))]
pub(crate) struct ProjectAnswers {
    /// The verified commit, by project.
    pub master: BTreeMap<String, String>,
    /// The landings of master, oldest first, with their details.
    pub landings: Vec<(Landing, LandingDetails)>,
    /// The path of each working copy `create_copy` makes, by name; a name with none fails with
    /// `NoWorkingCopy`.
    pub copies: BTreeMap<String, PathBuf>,
    /// The healer's open working copies.
    pub healer_copies: Vec<HealerCopy>,
    /// The replayed heal runs, by run id; a missing one is unreadable.
    pub heal_runs: BTreeMap<String, HealRunRecord>,
    /// The heals' changes, by heal id; a missing one is unreadable.
    pub heal_changes: BTreeMap<String, HealChange>,
    /// Where each change stands, by change id.
    pub change_now: BTreeMap<String, ChangeNow>,
    /// The changes whose landing stopped.
    pub landing_stopped: BTreeSet<String>,
    /// The heal run going for each heal, by heal id.
    pub heal_run_of: BTreeMap<String, String>,
    /// The effective bounds, by workflow; a missing one is the built-in defaults.
    pub effective: BTreeMap<String, EffectiveHeal>,
    /// `[heal] enabled` of each editable workflow; another is not editable.
    pub heal_enabled: BTreeMap<String, bool>,
    /// The failures, by heal id; a missing one is empty.
    pub failures: BTreeMap<String, HealFailure>,
    /// Whether projects run unattended; `None` is attended, decided by the project.
    pub unattended: Option<UnattendedChoice>,
    pub max_fix_rounds: Option<u32>,
    /// The notes files on master, by path.
    pub notes: BTreeMap<String, String>,
    /// The briefs' input, by heal id; a missing one is empty.
    pub briefs: BTreeMap<String, BriefInput>,
    /// The routing tables, by project.
    pub routing: BTreeMap<String, RoutingTable>,
    /// The runners that enforce workflow policy.
    pub enforcing_runners: BTreeSet<String>,
    /// The fix queue; `None` while self-healing is off.
    pub fix_queue: Option<String>,
    /// What filing a stop gives back; `None` refuses it as self-healing off.
    pub filed: Option<Filed>,
    /// What the triggers push for a stop.
    pub fired: Vec<StopFired>,
    /// The flaky queue; `None` while there is none.
    pub flaky_queue: Option<String>,
    /// Healing is on for every run; while false it is off.
    pub healing_on: bool,
    /// The heal budget of every project; `None` while it cannot be reached.
    pub budget: Option<SharedHealBudget>,
    /// Self-healing is off: no heal begins through the budget, whose claims still end.
    pub budget_off: bool,
}

/// Answers the effective bounds of a workflow, when a test wants them live rather than from
/// [`ProjectAnswers::effective`].
type BoundsHook = Arc<dyn Fn(&str, &str) -> EffectiveHeal + Send + Sync>;

/// What a test makes a [`FakeProject`]'s working copies do in place of its table answers: each
/// hook, when set, is called with the port method's arguments but the project.
#[derive(Default, Clone)]
#[cfg_attr(not(test), allow(dead_code, reason = "used by the crate's tests"))]
pub(crate) struct ProjectHooks {
    /// `create_copy(name, author)`.
    pub create_copy: Option<Arc<dyn Fn(&str, &Author) -> Result<PathBuf, HealError> + Send + Sync>>,
    /// `abandon_copy(name)`.
    pub abandon_copy: Option<Arc<dyn Fn(&str) -> Result<(), HealError> + Send + Sync>>,
    /// `put_run_file(name, file, text)`.
    pub put_run_file: Option<Arc<dyn Fn(&str, &str, &str) -> Result<(), HealError> + Send + Sync>>,
    /// `master_notes(path)`.
    pub master_notes: Option<Arc<dyn Fn(&str) -> Result<Option<String>, HealError> + Send + Sync>>,
    /// `attach_to_failure(run, text)`.
    pub attach_to_failure: Option<Arc<dyn Fn(&str, &str) -> Result<(), HealError> + Send + Sync>>,
    /// `write_hand_off(project)`; without it nothing writes hand-offs.
    pub write_hand_off: Option<Arc<dyn Fn(&str) -> Result<PathBuf, HealError> + Send + Sync>>,
    /// `open_healer_copies()`.
    pub open_healer_copies:
        Option<Arc<dyn Fn() -> Result<Vec<HealerCopy>, HealError> + Send + Sync>>,
    /// `healer_copy(change_id)`.
    pub healer_copy:
        Option<Arc<dyn Fn(&str) -> Result<Option<HealerCopy>, HealError> + Send + Sync>>,
    /// `change_copy(change_id)`.
    pub change_copy:
        Option<Arc<dyn Fn(&str) -> Result<Option<HealerCopy>, HealError> + Send + Sync>>,
    /// `abandon_change(change_id)`.
    pub abandon_change: Option<Arc<dyn Fn(&str) -> Result<(), HealError> + Send + Sync>>,
    /// `heal_run(heal_run)`.
    pub heal_run: Option<Arc<dyn Fn(&str) -> Result<HealRunRecord, HealError> + Send + Sync>>,
    /// `heal_change(heal_id)`.
    pub heal_change: Option<Arc<dyn Fn(&str) -> Result<HealChange, HealError> + Send + Sync>>,
    /// `land(change_id, meta)`.
    pub land: Option<Arc<dyn Fn(&str, ChangeMeta) -> Result<(), HealError> + Send + Sync>>,
    /// `change_now(change_id)`.
    pub change_now: Option<Arc<dyn Fn(&str) -> Option<ChangeNow> + Send + Sync>>,
    /// `landing_stopped(change_id)`.
    pub landing_stopped: Option<Arc<dyn Fn(&str) -> bool + Send + Sync>>,
    /// `review_again(heal, change_id)`.
    pub review_again: Option<Arc<dyn Fn(&ActiveHeal, &str) -> Result<(), HealError> + Send + Sync>>,
    /// `heal_run_alive(heal_id)`.
    pub heal_run_alive: Option<Arc<dyn Fn(&str) -> bool + Send + Sync>>,
    /// `heal_run_of(heal_id)`.
    pub heal_run_of: Option<Arc<dyn Fn(&str) -> Option<String> + Send + Sync>>,
}

/// The shared fake of [`ProjectPort`]: records every call in order and answers from its
/// [`ProjectAnswers`]. A method a test refuses ([`Self::refuse`], [`Self::refuse_roll`]) fails
/// with the error it gives.
#[derive(Default)]
#[cfg_attr(not(test), allow(dead_code, reason = "used by the crate's tests"))]
pub(crate) struct FakeProject {
    calls: CallLog,
    answers: Mutex<ProjectAnswers>,
    refusals: Refusals<HealError>,
    roll_refusals: Refusals<RollError>,
    /// The authors the working copies were made for, in order.
    authors: Mutex<Vec<Author>>,
    /// The run files written, as `(copy name, file, text)`, in order.
    run_files: Mutex<Vec<(String, String, String)>>,
    /// The key of each alert handed to the healer, in order.
    healer_alerts: Mutex<Vec<String>>,
    /// The key of each alert about the environment, in order.
    environment_alerts: Mutex<Vec<String>>,
    /// The roll's alerts for the healer, as `(run, key, text)`, in order.
    roll_alerts: Mutex<Vec<(String, String, String)>>,
    /// The asks the roll told a person of, in order.
    roll_asks: Mutex<Vec<StopRow>>,
    /// The waits of agreed asks the roll told a person of, in order.
    roll_waits: Mutex<Vec<StopRow>>,
    /// The rerun notes of the rollout, as `(run, note)`, in order.
    roll_notes: Mutex<Vec<(String, String)>>,
    /// Files, names the queue of and fires the triggers for stops in place of the table, when set.
    filer: Mutex<Option<Arc<dyn FixQueueFiler>>>,
    /// Answers `effective_heal` in place of the table, when set.
    bounds: Mutex<Option<BoundsHook>>,
    hooks: Mutex<ProjectHooks>,
}

#[cfg_attr(not(test), allow(dead_code, reason = "used by the crate's tests"))]
impl FakeProject {
    /// Every call so far, in order, as `method(arg, ..)`.
    pub fn calls(&self) -> Vec<String> {
        self.calls.all()
    }

    /// The authors `create_copy` was asked for, in order.
    pub fn authors(&self) -> Vec<Author> {
        lock(&self.authors).clone()
    }

    /// The run files `put_run_file` took, as `(copy name, file, text)`, in order.
    pub fn run_files(&self) -> Vec<(String, String, String)> {
        lock(&self.run_files).clone()
    }

    /// The key of each alert handed to the healer so far, in order.
    pub fn healer_alerts(&self) -> Vec<String> {
        lock(&self.healer_alerts).clone()
    }

    /// The key of each alert about the environment so far, in order.
    pub fn environment_alerts(&self) -> Vec<String> {
        lock(&self.environment_alerts).clone()
    }

    /// The roll's alerts for the healer so far, as `(run, key, text)`, in order.
    pub fn roll_alerts(&self) -> Vec<(String, String, String)> {
        lock(&self.roll_alerts).clone()
    }

    /// The asks the roll told a person of so far, in order.
    pub fn roll_asks(&self) -> Vec<StopRow> {
        lock(&self.roll_asks).clone()
    }

    /// The waits of agreed asks the roll told a person of so far, in order.
    pub fn roll_waits(&self) -> Vec<StopRow> {
        lock(&self.roll_waits).clone()
    }

    /// The rerun notes of the rollout so far, as `(run, note)`, in order.
    pub fn roll_notes(&self) -> Vec<(String, String)> {
        lock(&self.roll_notes).clone()
    }

    /// Hands the fix queue, filing and triggers to `filer` in place of the answers table.
    pub fn file_through(&self, filer: Arc<dyn FixQueueFiler>) {
        *lock(&self.filer) = Some(filer);
    }

    fn filer(&self) -> Option<Arc<dyn FixQueueFiler>> {
        lock(&self.filer).clone()
    }

    /// Changes the answers.
    pub fn set(&self, edit: impl FnOnce(&mut ProjectAnswers)) {
        edit(&mut lock(&self.answers));
    }

    /// Answers `effective_heal` (project, workflow) from `bounds` instead of the table.
    pub fn answer_bounds_with(
        &self,
        bounds: impl Fn(&str, &str) -> EffectiveHeal + Send + Sync + 'static,
    ) {
        *lock(&self.bounds) = Some(Arc::new(bounds));
    }

    /// Sets the hooks that replace the working copies' table answers.
    pub fn hook(&self, edit: impl FnOnce(&mut ProjectHooks)) {
        edit(&mut lock(&self.hooks));
    }

    fn hooks(&self) -> ProjectHooks {
        lock(&self.hooks).clone()
    }

    /// Refuses the method `method` (as the trait names it) with `error`.
    pub fn refuse(
        &self,
        method: &'static str,
        error: impl Fn() -> HealError + Send + Sync + 'static,
    ) {
        self.refusals.set(method, error);
    }

    /// Refuses the roll method `method` with `error`.
    pub fn refuse_roll(
        &self,
        method: &'static str,
        error: impl Fn() -> RollError + Send + Sync + 'static,
    ) {
        self.roll_refusals.set(method, error);
    }

    fn answers(&self) -> MutexGuard<'_, ProjectAnswers> {
        lock(&self.answers)
    }
}

impl ProjectPort for FakeProject {
    fn master(&self, project: &str) -> Option<String> {
        self.calls.push("master", &[project]);
        self.answers().master.get(project).cloned()
    }

    fn landings(&self, project: &str) -> Result<Vec<Landing>, RollError> {
        self.calls.push("landings", &[project]);
        self.roll_refusals.check("landings")?;
        Ok(self
            .answers()
            .landings
            .iter()
            .map(|(landing, _)| landing.clone())
            .collect())
    }

    fn details(&self, project: &str, landing: &Landing) -> Result<LandingDetails, RollError> {
        self.calls
            .push("details", &[project, &landing.seq.to_string()]);
        self.roll_refusals.check("details")?;
        self.answers()
            .landings
            .iter()
            .find(|(known, _)| known.seq == landing.seq)
            .map(|(_, details)| details.clone())
            .ok_or_else(|| RollError::NotClassified { seq: landing.seq })
    }

    fn create_copy(
        &self,
        project: &str,
        name: &str,
        author: &Author,
    ) -> Result<PathBuf, HealError> {
        self.calls
            .push("create_copy", &[project, name, &author.name]);
        self.refusals.check("create_copy")?;
        lock(&self.authors).push(author.clone());
        if let Some(create) = self.hooks().create_copy {
            return create(name, author);
        }
        self.answers()
            .copies
            .get(name)
            .cloned()
            .ok_or_else(|| HealError::NoWorkingCopy(name.to_string()))
    }

    fn abandon_copy(&self, project: &str, name: &str) -> Result<(), HealError> {
        self.calls.push("abandon_copy", &[project, name]);
        if let Some(abandon) = self.hooks().abandon_copy {
            return abandon(name);
        }
        self.refusals.check("abandon_copy")
    }

    fn put_run_file(
        &self,
        project: &str,
        name: &str,
        file: &str,
        text: &str,
    ) -> Result<(), HealError> {
        self.calls
            .push("put_run_file", &[project, name, file, text]);
        self.refusals.check("put_run_file")?;
        if let Some(put) = self.hooks().put_run_file {
            return put(name, file, text);
        }
        lock(&self.run_files).push((name.into(), file.into(), text.into()));
        Ok(())
    }

    fn open_healer_copies(&self, project: &str) -> Result<Vec<HealerCopy>, HealError> {
        self.calls.push("open_healer_copies", &[project]);
        self.refusals.check("open_healer_copies")?;
        if let Some(open) = self.hooks().open_healer_copies {
            return open();
        }
        Ok(self.answers().healer_copies.clone())
    }

    fn healer_copy(&self, project: &str, change_id: &str) -> Result<Option<HealerCopy>, HealError> {
        self.calls.push("healer_copy", &[project, change_id]);
        self.refusals.check("healer_copy")?;
        if let Some(read) = self.hooks().healer_copy {
            return read(change_id);
        }
        Ok(self.copy_of(change_id))
    }

    fn change_copy(&self, project: &str, change_id: &str) -> Result<Option<HealerCopy>, HealError> {
        self.calls.push("change_copy", &[project, change_id]);
        self.refusals.check("change_copy")?;
        if let Some(read) = self.hooks().change_copy {
            return read(change_id);
        }
        Ok(self.copy_of(change_id))
    }

    fn abandon_change(&self, project: &str, change_id: &str) -> Result<(), HealError> {
        self.calls.push("abandon_change", &[project, change_id]);
        if let Some(abandon) = self.hooks().abandon_change {
            return abandon(change_id);
        }
        self.refusals.check("abandon_change")
    }

    fn heal_run(&self, project: &str, heal_run: &str) -> Result<HealRunRecord, HealError> {
        self.calls.push("heal_run", &[project, heal_run]);
        self.refusals.check("heal_run")?;
        if let Some(read) = self.hooks().heal_run {
            return read(heal_run);
        }
        self.answers()
            .heal_runs
            .get(heal_run)
            .cloned()
            .ok_or_else(|| HealError::RunStateUnreadable {
                run: heal_run.to_string(),
            })
    }

    fn heal_change(&self, project: &str, heal_id: &str) -> Result<HealChange, HealError> {
        self.calls.push("heal_change", &[project, heal_id]);
        self.refusals.check("heal_change")?;
        if let Some(read) = self.hooks().heal_change {
            return read(heal_id);
        }
        self.answers()
            .heal_changes
            .get(heal_id)
            .cloned()
            .ok_or_else(|| HealError::ChangeUnreadable {
                heal: heal_id.to_string(),
            })
    }

    fn land(&self, project: &str, change_id: &str, meta: ChangeMeta) -> Result<(), HealError> {
        self.calls
            .push("land", &[project, change_id, &meta.subject]);
        if let Some(land) = self.hooks().land {
            return land(change_id, meta);
        }
        self.refusals.check("land")
    }

    fn change_now(&self, project: &str, change_id: &str) -> Option<ChangeNow> {
        self.calls.push("change_now", &[project, change_id]);
        if let Some(now) = self.hooks().change_now {
            return now(change_id);
        }
        self.answers().change_now.get(change_id).cloned()
    }

    fn landing_stopped(&self, project: &str, change_id: &str) -> bool {
        self.calls.push("landing_stopped", &[project, change_id]);
        if let Some(stopped) = self.hooks().landing_stopped {
            return stopped(change_id);
        }
        self.answers().landing_stopped.contains(change_id)
    }

    fn review_again(
        &self,
        project: &str,
        heal: &ActiveHeal,
        change_id: &str,
    ) -> Result<(), HealError> {
        self.calls
            .push("review_again", &[project, &heal.heal_id, change_id]);
        if let Some(review) = self.hooks().review_again {
            return review(heal, change_id);
        }
        self.refusals.check("review_again")
    }

    fn heal_run_alive(&self, project: &str, heal_id: &str) -> bool {
        self.calls.push("heal_run_alive", &[project, heal_id]);
        if let Some(alive) = self.hooks().heal_run_alive {
            return alive(heal_id);
        }
        self.answers().heal_run_of.contains_key(heal_id)
    }

    fn heal_run_of(&self, project: &str, heal_id: &str) -> Option<String> {
        self.calls.push("heal_run_of", &[project, heal_id]);
        if let Some(run) = self.hooks().heal_run_of {
            return run(heal_id);
        }
        self.answers().heal_run_of.get(heal_id).cloned()
    }

    fn effective_heal(&self, project: &str, workflow: &str) -> EffectiveHeal {
        self.calls.push("effective_heal", &[project, workflow]);
        let hook = lock(&self.bounds).clone();
        if let Some(bounds) = hook {
            return bounds(project, workflow);
        }
        self.answers()
            .effective
            .get(workflow)
            .cloned()
            .unwrap_or_else(|| {
                effective(None, workflow, &ProjectHeal::default(), &AppHeal::default())
            })
    }

    fn toggle_heal(&self, project: &str, workflow: &str) -> Result<bool, HealError> {
        self.calls.push("toggle_heal", &[project, workflow]);
        self.refusals.check("toggle_heal")?;
        let mut answers = self.answers();
        let enabled = answers
            .heal_enabled
            .get_mut(workflow)
            .ok_or(HealError::DefinitionEditUnavailable)?;
        *enabled = !*enabled;
        Ok(*enabled)
    }

    fn failure(&self, project: &str, heal: &ActiveHeal) -> HealFailure {
        self.calls.push("failure", &[project, &heal.heal_id]);
        self.answers()
            .failures
            .get(&heal.heal_id)
            .cloned()
            .unwrap_or(HealFailure {
                text: String::new(),
                program_node: false,
                override_from: None,
            })
    }

    fn unattended(&self, project: &str) -> UnattendedChoice {
        self.calls.push("unattended", &[project]);
        self.answers().unattended.unwrap_or(UnattendedChoice {
            value: false,
            source: UnattendedSource::Project,
        })
    }

    fn max_fix_rounds(&self, project: &str) -> Option<u32> {
        self.calls.push("max_fix_rounds", &[project]);
        self.answers().max_fix_rounds
    }

    fn master_notes(&self, project: &str, path: &str) -> Result<Option<String>, HealError> {
        self.calls.push("master_notes", &[project, path]);
        self.refusals.check("master_notes")?;
        if let Some(notes) = self.hooks().master_notes {
            return notes(path);
        }
        Ok(self.answers().notes.get(path).cloned())
    }

    fn attach_to_failure(&self, project: &str, run: &str, text: &str) -> Result<(), HealError> {
        self.calls.push("attach_to_failure", &[project, run, text]);
        self.refusals.check("attach_to_failure")?;
        match self.hooks().attach_to_failure {
            Some(attach) => attach(run, text),
            None => Ok(()),
        }
    }

    fn write_hand_off(&self, project: &str) -> Result<PathBuf, HealError> {
        self.calls.push("write_hand_off", &[project]);
        match self.hooks().write_hand_off {
            Some(write) => write(project),
            None => Err(HealError::NoHandOffWriter),
        }
    }

    fn brief_input(&self, project: &str, heal: &ActiveHeal) -> BriefInput {
        self.calls.push("brief_input", &[project, &heal.heal_id]);
        self.answers()
            .briefs
            .get(&heal.heal_id)
            .cloned()
            .unwrap_or_default()
    }

    fn routing_table(&self, project: &str) -> Option<RoutingTable> {
        self.calls.push("routing_table", &[project]);
        self.answers().routing.get(project).cloned()
    }

    fn runner_enforces_policy(&self, project: &str, runner: &str) -> bool {
        self.calls
            .push("runner_enforces_policy", &[project, runner]);
        self.answers().enforcing_runners.contains(runner)
    }

    fn fix_queue(&self, project: &str) -> Option<String> {
        self.calls.push("fix_queue", &[project]);
        if let Some(filer) = self.filer() {
            return filer.fix_queue(project);
        }
        self.answers().fix_queue.clone()
    }

    fn heal_budget(&self, project: &str) -> Option<SharedHealBudget> {
        self.calls.push("heal_budget", &[project]);
        let answers = self.answers();
        if answers.budget_off {
            return None;
        }
        answers.budget.clone()
    }

    fn heal_claims(&self, project: &str) -> Option<SharedHealBudget> {
        self.calls.push("heal_claims", &[project]);
        self.answers().budget.clone()
    }

    fn file_stop(&self, project: &str, stop: &StopFacts) -> Result<Filed, HealError> {
        self.calls.push("file_stop", &[project, &stop.reason]);
        self.refusals.check("file_stop")?;
        if let Some(filer) = self.filer() {
            return filer.file(project, stop);
        }
        self.answers()
            .filed
            .clone()
            .ok_or_else(|| HealError::SelfHealingOffFor {
                project: project.to_string(),
            })
    }

    fn fire_triggers(&self, project: &str, stop: &StopFacts) -> Result<Vec<StopFired>, HealError> {
        self.calls.push("fire_triggers", &[project, &stop.reason]);
        self.refusals.check("fire_triggers")?;
        if let Some(filer) = self.filer() {
            return filer.fire_triggers(project, stop);
        }
        Ok(self.answers().fired.clone())
    }

    fn flaky_queue(&self, project: &str) -> Option<String> {
        self.calls.push("flaky_queue", &[project]);
        self.answers().flaky_queue.clone()
    }

    fn healing_on(&self, project: &str, run_id: &str) -> bool {
        self.calls.push("healing_on", &[project, run_id]);
        self.answers().healing_on
    }

    fn alert_healer(&self, project: &str, row: &AlertRow) {
        self.calls.push("alert_healer", &[project, &row.line.key]);
        lock(&self.healer_alerts).push(row.line.key.clone());
    }

    fn alert_environment(&self, project: &str, row: &AlertRow) {
        self.calls
            .push("alert_environment", &[project, &row.line.key]);
        lock(&self.environment_alerts).push(row.line.key.clone());
    }

    fn roll_alert(&self, project: &str, run: &str, key: &str, text: &str) {
        self.calls.push("roll_alert", &[project, run, key]);
        lock(&self.roll_alerts).push((run.to_string(), key.to_string(), text.to_string()));
    }

    fn roll_ask(&self, project: &str, row: &StopRow) {
        self.calls
            .push("roll_ask", &[project, &row.seq.to_string()]);
        lock(&self.roll_asks).push(row.clone());
    }

    fn roll_rerun_note(&self, project: &str, row: &RerunRow, note: &str) {
        self.calls.push("roll_rerun_note", &[project, &row.run]);
        lock(&self.roll_notes).push((row.run.clone(), note.to_string()));
    }

    fn roll_waiting(&self, project: &str, row: &StopRow) {
        self.calls
            .push("roll_waiting", &[project, &row.seq.to_string()]);
        lock(&self.roll_waits).push(row.clone());
    }
}

impl FakeProject {
    fn copy_of(&self, change_id: &str) -> Option<HealerCopy> {
        self.answers()
            .healer_copies
            .iter()
            .find(|copy| copy.change_id == change_id)
            .cloned()
    }
}

/// What a [`FakeEngine`] answers; a test sets the tables it needs. Tables keyed by a run, job or
/// lane id answer for every project.
#[derive(Default)]
#[cfg_attr(not(test), allow(dead_code, reason = "used by the crate's tests"))]
pub(crate) struct EngineAnswers {
    /// The cost of each run, by run id; a missing one cost nothing.
    pub costs: BTreeMap<String, f64>,
    /// Overrun stops are taken; while false each is refused as `NoTryStops`, as in a process
    /// with no engine that stops tries.
    pub stops_overruns: bool,
    /// The overrun lines that still fire, as `(run id, key)`.
    pub firing: BTreeSet<(String, String)>,
    /// What is known of each run, by run id.
    pub facts: BTreeMap<String, RunFacts>,
    /// The reruns the engine refuses, by run id.
    pub retry_refusals: BTreeMap<String, RetryRefusal>,
    /// The commit a rerun may take, by lane (`None` for a hand-started run); a missing one
    /// waits.
    pub rerun_commits: BTreeMap<Option<String>, RerunCommit>,
    /// The `(commit, landed)` pairs where `commit` includes `landed`, besides each commit itself.
    pub includes: BTreeSet<(String, String)>,
    /// The live hand-started runs, by project; none by default.
    pub hand_started: BTreeMap<String, Vec<String>>,
    /// The runs whose success-end checks ran.
    pub verified: BTreeSet<String>,
    pub lane_count: usize,
    pub table_commit: Option<String>,
    /// The lanes that hold a job.
    pub busy_lanes: BTreeSet<String>,
    pub dispatcher: Option<DispatcherRecord>,
    /// Some lane is still running; while false every lane is at rest.
    pub lanes_moving: bool,
    /// The ledger's job rows.
    pub jobs: Vec<JobRow>,
}

/// What a test makes a [`FakeEngine`] do in place of its table answers: each hook, when set, is
/// called with the same arguments as the port method.
#[derive(Default, Clone)]
#[cfg_attr(not(test), allow(dead_code, reason = "used by the crate's tests"))]
pub(crate) struct EngineHooks {
    /// `stop_stalled(run, node_key)`.
    pub stop_stalled: Option<Arc<dyn Fn(&str, &str) -> Result<(), HealError> + Send + Sync>>,
    /// `stop_overrun(run, node_key, stop)`.
    pub stop_overrun:
        Option<Arc<dyn Fn(&str, &str, StopOptions) -> Result<(), HealError> + Send + Sync>>,
    /// `overrun_fires(run, key)`.
    pub overrun_fires: Option<Arc<dyn Fn(&str, &str) -> bool + Send + Sync>>,
    /// `start_heal(project, heal)`.
    pub start_heal: Option<Arc<dyn Fn(&str, &ActiveHeal) -> Result<(), HealError> + Send + Sync>>,
    /// `run_facts(run)`.
    pub run_facts: Option<Arc<dyn Fn(&str) -> Option<RunFacts> + Send + Sync>>,
    /// `cancel(run, reason)`.
    pub cancel: Option<Arc<dyn Fn(&str, &str) -> Result<(), HealError> + Send + Sync>>,
    /// `retry(run, key, fresh_session)`.
    pub retry: Option<Arc<dyn Fn(&str, &str, bool) -> Result<(), HealError> + Send + Sync>>,
    /// `revise(run, key, comment)`.
    pub revise: Option<Arc<dyn Fn(&str, &str, &str) -> Result<(), HealError> + Send + Sync>>,
    /// `cost_usd(run)`.
    pub cost_usd: Option<Arc<dyn Fn(&str) -> f64 + Send + Sync>>,
    /// `set_heals(job, heals)`.
    pub set_heals: Option<Arc<dyn Fn(&str, u32) -> Result<(), HealError> + Send + Sync>>,
    /// `check_copy(run)`; without it no run has one.
    pub check_copy: Option<Arc<dyn Fn(&str) -> Option<PathBuf> + Send + Sync>>,
    /// `check_context(run, copy)`; without it the context cannot be read.
    pub check_context:
        Option<Arc<dyn Fn(&str, &Path) -> Result<CheckContext, HealError> + Send + Sync>>,
    /// `commit_check(run, copy)`; without it the copy cannot be committed.
    pub commit_check:
        Option<Arc<dyn Fn(&str, &Path) -> Result<CheckTrees, HealError> + Send + Sync>>,
    /// `validate_copy(copy, dir)`; without it the definition on disk is checked, with no rule
    /// for `needs`.
    pub validate_copy: Option<Arc<dyn Fn(&Path, &str) -> Vec<String> + Send + Sync>>,
    /// `repair_claim(run)`; without it no run claims an item.
    pub repair_claim: Option<Arc<dyn Fn(&str) -> RepairClaim + Send + Sync>>,
    /// `check_tests(run, copy, commit, dir)`; without it every workflow is untested.
    pub check_tests: Option<Arc<dyn Fn(&str, &Path, &str, &str) -> TestsReport + Send + Sync>>,
    /// `retry_fresh_at(run, failure_key, commit)`.
    pub retry_fresh_at:
        Option<Arc<dyn Fn(&str, &str, &str) -> Result<(), RetryRefusal> + Send + Sync>>,
    /// `commit_for_rerun(lane)`.
    pub commit_for_rerun: Option<Arc<dyn Fn(Option<&str>) -> RerunCommit + Send + Sync>>,
    /// `includes(commit, landed)`.
    pub includes: Option<Arc<dyn Fn(&str, &str) -> bool + Send + Sync>>,
}

/// The shared fake of [`EnginePort`]: records every call in order and answers from its
/// [`EngineAnswers`]. A start answers `run-<n>`, counting the starts from 1. A method a test
/// refuses ([`Self::refuse`], [`Self::refuse_roll`]) fails with the error it gives.
#[derive(Default)]
#[cfg_attr(not(test), allow(dead_code, reason = "used by the crate's tests"))]
pub(crate) struct FakeEngine {
    calls: CallLog,
    answers: Mutex<EngineAnswers>,
    starts: Mutex<u32>,
    /// The requests the starts were asked for (refused or not), until [`Self::take_started`] drains them.
    started: Mutex<Vec<StartRequest>>,
    refusals: Refusals<HealError>,
    roll_refusals: Refusals<RollError>,
    hooks: Mutex<EngineHooks>,
    /// The heals whose start was taken, as `(project, heal)`, in order.
    heal_starts: Mutex<Vec<(String, ActiveHeal)>>,
    /// The state writer the lane reads go to instead of the answers, when the fake is made over
    /// one ([`Self::over_writer`]).
    writer: Option<Arc<StateWriter>>,
}

#[cfg_attr(not(test), allow(dead_code, reason = "used by the crate's tests"))]
impl FakeEngine {
    /// Every heal the engine was told to start and took, as `(project, heal)`, in order.
    pub fn entries(&self) -> Vec<(String, ActiveHeal)> {
        lock(&self.heal_starts).clone()
    }

    /// Sets the hooks that replace table answers.
    pub fn hook(&self, edit: impl FnOnce(&mut EngineHooks)) {
        edit(&mut lock(&self.hooks));
    }

    fn hooks(&self) -> EngineHooks {
        lock(&self.hooks).clone()
    }

    /// A fake whose lane reads (`lane_count`, `table_commit`, `has_job`, `dispatcher` and
    /// `lanes_at_rest`) read the lanes `writer` records, as production does; every other method
    /// answers from the answers.
    pub fn over_writer(writer: Arc<StateWriter>) -> Self {
        Self {
            writer: Some(writer),
            ..Self::default()
        }
    }

    /// Every call so far, in order, as `method(arg, ..)`.
    pub fn calls(&self) -> Vec<String> {
        self.calls.all()
    }

    /// The requests `start` and `start_on_main` were asked for since the last call, in order.
    pub fn take_started(&self) -> Vec<StartRequest> {
        std::mem::take(&mut *lock(&self.started))
    }

    /// Changes the answers.
    pub fn set(&self, edit: impl FnOnce(&mut EngineAnswers)) {
        edit(&mut lock(&self.answers));
    }

    /// Refuses the method `method` (as the trait names it) with `error`.
    pub fn refuse(
        &self,
        method: &'static str,
        error: impl Fn() -> HealError + Send + Sync + 'static,
    ) {
        self.refusals.set(method, error);
    }

    /// Refuses the roll method `method` with `error`.
    pub fn refuse_roll(
        &self,
        method: &'static str,
        error: impl Fn() -> RollError + Send + Sync + 'static,
    ) {
        self.roll_refusals.set(method, error);
    }

    fn answers(&self) -> MutexGuard<'_, EngineAnswers> {
        lock(&self.answers)
    }

    fn next_run(&self) -> String {
        let mut starts = lock(&self.starts);
        *starts += 1;
        format!("run-{starts}")
    }
}

/// The workflow a start request names, for the call log.
fn workflow_of(request: &StartRequest) -> &str {
    request.workflow.as_deref().unwrap_or_default()
}

impl EnginePort for FakeEngine {
    fn start_heal(&self, project: &str, heal: &ActiveHeal) -> Result<(), HealError> {
        self.calls
            .push("start_heal", &[project, &heal.heal_id, &heal.workflow]);
        match self.hooks().start_heal {
            Some(start) => start(project, heal)?,
            None => self.refusals.check("start_heal")?,
        }
        lock(&self.heal_starts).push((project.to_string(), heal.clone()));
        Ok(())
    }

    fn start(&self, project: &str, request: StartRequest) -> Result<String, HealError> {
        self.calls.push("start", &[project, workflow_of(&request)]);
        lock(&self.started).push(request);
        self.refusals.check("start")?;
        Ok(self.next_run())
    }

    fn start_on_main(&self, request: StartRequest, _cx: &mut App) -> Result<String, HealError> {
        self.calls.push("start_on_main", &[workflow_of(&request)]);
        lock(&self.started).push(request);
        self.refusals.check("start_on_main")?;
        Ok(self.next_run())
    }

    fn cancel(&self, project: &str, run: &str, reason: &str) -> Result<(), HealError> {
        self.calls.push("cancel", &[project, run, reason]);
        if let Some(cancel) = self.hooks().cancel {
            return cancel(run, reason);
        }
        self.refusals.check("cancel")
    }

    fn retry(
        &self,
        project: &str,
        run: &str,
        key: &str,
        fresh_session: bool,
    ) -> Result<(), HealError> {
        self.calls
            .push("retry", &[project, run, key, &fresh_session.to_string()]);
        if let Some(retry) = self.hooks().retry {
            return retry(run, key, fresh_session);
        }
        self.refusals.check("retry")
    }

    fn revise(&self, project: &str, run: &str, key: &str, comment: &str) -> Result<(), HealError> {
        self.calls.push("revise", &[project, run, key, comment]);
        if let Some(revise) = self.hooks().revise {
            return revise(run, key, comment);
        }
        self.refusals.check("revise")
    }

    fn cost_usd(&self, project: &str, run: &str) -> f64 {
        self.calls.push("cost_usd", &[project, run]);
        if let Some(cost) = self.hooks().cost_usd {
            return cost(run);
        }
        self.answers().costs.get(run).copied().unwrap_or_default()
    }

    fn set_heals(&self, project: &str, job: &str, heals: u32) -> Result<(), HealError> {
        self.calls
            .push("set_heals", &[project, job, &heals.to_string()]);
        if let Some(set) = self.hooks().set_heals {
            return set(job, heals);
        }
        self.refusals.check("set_heals")
    }

    fn check_copy(&self, run: &str) -> Option<PathBuf> {
        self.calls.push("check_copy", &[run]);
        self.hooks().check_copy.and_then(|copy| copy(run))
    }

    fn check_context(&self, run: &str, copy: &Path) -> Result<CheckContext, HealError> {
        self.calls
            .push("check_context", &[run, &copy.to_string_lossy()]);
        match self.hooks().check_context {
            Some(context) => context(run, copy),
            None => Err(HealError::NoEngine),
        }
    }

    fn commit_check(&self, run: &str, copy: &Path) -> Result<CheckTrees, HealError> {
        self.calls
            .push("commit_check", &[run, &copy.to_string_lossy()]);
        match self.hooks().commit_check {
            Some(commit) => commit(run, copy),
            None => Err(HealError::NoEngine),
        }
    }

    fn validate_copy(&self, copy: &Path, dir: &str) -> Vec<String> {
        self.calls
            .push("validate_copy", &[&copy.to_string_lossy(), dir]);
        match self.hooks().validate_copy {
            Some(validate) => validate(copy, dir),
            None => crate::heal::heal_check::validate_in_copy(copy, dir, None),
        }
    }

    fn check_tests(&self, run: &str, copy: &Path, commit: &str, dir: &str) -> TestsReport {
        self.calls
            .push("check_tests", &[run, &copy.to_string_lossy(), commit, dir]);
        match self.hooks().check_tests {
            Some(tests) => tests(run, copy, commit, dir),
            None => TestsReport::Untested,
        }
    }

    fn repair_claim(&self, run_id: &str, _cx: &App) -> RepairClaim {
        self.calls.push("repair_claim", &[run_id]);
        self.hooks()
            .repair_claim
            .map_or(RepairClaim::NoClaim, |claim| claim(run_id))
    }

    fn job_history(&self, project: &str) -> Result<Vec<JobRow>, HealError> {
        self.calls.push("job_history", &[project]);
        self.refusals.check("job_history")?;
        Ok(self.answers().jobs.clone())
    }

    fn stop_stalled(&self, project: &str, run_id: &str, node_key: &str) -> Result<(), HealError> {
        self.calls
            .push("stop_stalled", &[project, run_id, node_key]);
        if let Some(stop) = self.hooks().stop_stalled {
            return stop(run_id, node_key);
        }
        self.refusals.check("stop_stalled")
    }

    fn stop_overrun(
        &self,
        project: &str,
        run_id: &str,
        node_key: &str,
        stop: StopOptions,
    ) -> Result<(), HealError> {
        self.calls
            .push("stop_overrun", &[project, run_id, node_key]);
        if let Some(stop_with) = self.hooks().stop_overrun {
            return stop_with(run_id, node_key, stop);
        }
        self.refusals.check("stop_overrun")?;
        if self.answers().stops_overruns {
            Ok(())
        } else {
            Err(HealError::NoTryStops)
        }
    }

    fn overrun_fires(&self, project: &str, run_id: &str, key: &str) -> bool {
        self.calls.push("overrun_fires", &[project, run_id, key]);
        if let Some(fires) = self.hooks().overrun_fires {
            return fires(run_id, key);
        }
        self.answers()
            .firing
            .contains(&(run_id.to_string(), key.to_string()))
    }

    fn run_facts(&self, project: &str, run_id: &str) -> Option<RunFacts> {
        self.calls.push("run_facts", &[project, run_id]);
        if let Some(facts) = self.hooks().run_facts {
            return facts(run_id);
        }
        self.answers().facts.get(run_id).cloned()
    }

    fn retry_fresh_at(
        &self,
        project: &str,
        run: &str,
        failure_key: &str,
        commit: &str,
    ) -> Result<(), RetryRefusal> {
        self.calls
            .push("retry_fresh_at", &[project, run, failure_key, commit]);
        if let Some(retry) = self.hooks().retry_fresh_at {
            return retry(run, failure_key, commit);
        }
        match self.answers().retry_refusals.get(run) {
            Some(refusal) => Err(refusal.clone()),
            None => Ok(()),
        }
    }

    fn commit_for_rerun(&self, project: &str, lane: Option<&str>) -> RerunCommit {
        self.calls
            .push("commit_for_rerun", &[project, lane.unwrap_or_default()]);
        if let Some(rerun) = self.hooks().commit_for_rerun {
            return rerun(lane);
        }
        self.answers()
            .rerun_commits
            .get(&lane.map(str::to_string))
            .cloned()
            .unwrap_or_else(|| RerunCommit::Wait("no rerun commit is set".to_string()))
    }

    fn includes(&self, project: &str, commit: &str, landed: &str) -> bool {
        self.calls.push("includes", &[project, commit, landed]);
        if let Some(includes) = self.hooks().includes {
            return includes(commit, landed);
        }
        commit == landed
            || self
                .answers()
                .includes
                .contains(&(commit.to_string(), landed.to_string()))
    }

    fn live_hand_started(&self, project: &str) -> Vec<String> {
        self.calls.push("live_hand_started", &[project]);
        self.answers()
            .hand_started
            .get(project)
            .cloned()
            .unwrap_or_default()
    }

    fn verification_ran(&self, project: &str, run: &str) -> bool {
        self.calls.push("verification_ran", &[project, run]);
        self.answers().verified.contains(run)
    }

    fn lane_count(&self, project: &str) -> Result<usize, RollError> {
        self.calls.push("lane_count", &[project]);
        self.roll_refusals.check("lane_count")?;
        if let Some(writer) = &self.writer {
            return project_reads::lane_count(writer);
        }
        Ok(self.answers().lane_count)
    }

    fn table_commit(&self, project: &str) -> Option<String> {
        self.calls.push("table_commit", &[project]);
        if let Some(writer) = &self.writer {
            return project_reads::table_commit(writer);
        }
        self.answers().table_commit.clone()
    }

    fn has_job(&self, project: &str, lane: &str) -> bool {
        self.calls.push("has_job", &[project, lane]);
        if let Some(writer) = &self.writer {
            return project_reads::has_job(writer, lane);
        }
        self.answers().busy_lanes.contains(lane)
    }

    fn dispatcher(&self, project: &str) -> Result<Option<DispatcherRecord>, RollError> {
        self.calls.push("dispatcher", &[project]);
        self.roll_refusals.check("dispatcher")?;
        if let Some(writer) = &self.writer {
            return project_reads::dispatcher(writer);
        }
        Ok(self.answers().dispatcher.clone())
    }

    fn lanes_at_rest(&self, project: &str) -> Result<bool, RollError> {
        self.calls.push("lanes_at_rest", &[project]);
        self.roll_refusals.check("lanes_at_rest")?;
        if let Some(writer) = &self.writer {
            return project_reads::lanes_at_rest(writer);
        }
        Ok(!self.answers().lanes_moving)
    }
}

/// Answers a script run for [`HostAnswers::script_responder`].
pub type ScriptResponder = Box<
    dyn FnMut(&crate::watch::watcher_scripts::ScriptJob) -> Result<serde_json::Value, HostError>
        + Send,
>;

/// What [`FakeHostPort`] answers. A missing entry answers the empty or false answer.
#[derive(Default)]
pub struct HostAnswers {
    /// `watcher_files()`.
    pub watcher_files: BTreeMap<String, String>,
    /// Fails `watcher_files()` with this when set.
    pub watcher_files_error: Option<String>,
    /// `writer_alive(writer)` by the writer's pid.
    pub writer_alive: BTreeMap<u32, bool>,
    /// `writer_alive(writer)` for a pid `writer_alive` has no entry for.
    pub writer_alive_default: bool,
    /// `probe_inputs(snapshot)`.
    pub inputs: bongos_supervision_model::pass::Inputs,
    /// `run_script(job)` by `(watcher, program)`; a script with no entry fails.
    pub scripts: BTreeMap<(String, String), Result<serde_json::Value, HostError>>,
    /// When set, answers every `run_script(job)` instead of `scripts`.
    pub script_responder: Option<ScriptResponder>,
    /// Fails `spawn_host(project)` with this when set.
    pub spawn_error: Option<String>,
    /// `process_alive(pid, ..)` by pid.
    pub alive: BTreeMap<u32, bool>,
    /// The `(pid, start time)` pairs `process_alive` says run, besides the pids of `alive`.
    pub alive_exact: std::collections::BTreeSet<(u32, Option<u64>)>,
    /// `state_dir(project, ..)` by project.
    pub state_dirs: BTreeMap<String, PathBuf>,
    /// `observe(project, ..)` by project.
    pub observed: BTreeMap<String, crate::watch::snapshot_writer::Observed>,
}

/// The shared fake of [`HostPort`](crate::watch::host_port::HostPort): records every call in
/// order and answers from its [`HostAnswers`].
#[derive(Default)]
#[cfg_attr(not(test), allow(dead_code, reason = "used by the crate's tests"))]
pub(crate) struct FakeHostPort {
    calls: CallLog,
    answers: Mutex<HostAnswers>,
}

#[cfg_attr(not(test), allow(dead_code, reason = "used by the crate's tests"))]
impl FakeHostPort {
    /// Every call so far, in order, as `method(arg, ..)`.
    pub fn calls(&self) -> Vec<String> {
        self.calls.all()
    }

    /// Changes the answers.
    pub fn set(&self, edit: impl FnOnce(&mut HostAnswers)) {
        edit(&mut lock(&self.answers));
    }

    fn answers(&self) -> MutexGuard<'_, HostAnswers> {
        lock(&self.answers)
    }
}

impl crate::watch::host_port::HostPort for FakeHostPort {
    fn watcher_files(&self) -> Result<BTreeMap<String, String>, HostError> {
        self.calls.push("watcher_files", &[]);
        let answers = self.answers();
        match &answers.watcher_files_error {
            Some(error) => Err(HostError(error.clone())),
            None => Ok(answers.watcher_files.clone()),
        }
    }

    fn writer_alive(&self, writer: &bongos_supervision_model::snapshot::Writer) -> bool {
        self.calls.push("writer_alive", &[&writer.pid.to_string()]);
        let answers = self.answers();
        answers
            .writer_alive
            .get(&writer.pid)
            .copied()
            .unwrap_or(answers.writer_alive_default)
    }

    fn probe_inputs(
        &self,
        snapshot: &bongos_supervision_model::snapshot::Snapshot,
    ) -> bongos_supervision_model::pass::Inputs {
        self.calls
            .push("probe_inputs", &[&snapshot.writer.pid.to_string()]);
        self.answers().inputs.clone()
    }

    fn run_script(
        &self,
        job: &crate::watch::watcher_scripts::ScriptJob,
    ) -> Result<serde_json::Value, HostError> {
        self.calls.push("run_script", &[&job.watcher, &job.program]);
        let mut answers = self.answers();
        if let Some(responder) = answers.script_responder.as_mut() {
            return responder(job);
        }
        answers
            .scripts
            .get(&(job.watcher.clone(), job.program.clone()))
            .map_or_else(
                || Err(HostError(format!("no script answer for {}", job.watcher))),
                |answer| answer.clone(),
            )
    }

    fn spawn_host(&self, project_id: &str) -> Result<(), HostError> {
        self.calls.push("spawn_host", &[project_id]);
        match &self.answers().spawn_error {
            Some(error) => Err(HostError(error.clone())),
            None => Ok(()),
        }
    }

    fn process_alive(&self, pid: u32, start_time: Option<u64>) -> bool {
        let start = start_time.map_or_else(|| "none".to_string(), |time| time.to_string());
        self.calls
            .push("process_alive", &[&pid.to_string(), &start]);
        let answers = self.answers();
        answers.alive_exact.contains(&(pid, start_time))
            || answers.alive.get(&pid).copied().unwrap_or(false)
    }

    fn state_dir(&self, project: &str, _cx: &App) -> Option<PathBuf> {
        self.calls.push("state_dir", &[project]);
        self.answers().state_dirs.get(project).cloned()
    }

    fn observe(&self, project: &str, _cx: &App) -> crate::watch::snapshot_writer::Observed {
        self.calls.push("observe", &[project]);
        self.answers()
            .observed
            .get(project)
            .cloned()
            .unwrap_or_default()
    }
}
